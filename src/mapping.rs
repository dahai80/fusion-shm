use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Error;
use crate::layout::*;

const FREE: u64 = 0;
const WRITING: u64 = 1;
const READY: u64 = 2;
const STATE_SHIFT: u32 = 32;
const GEN_SHIFT: u32 = 34;
const PINS_BUSY: u64 = 1 << 63;
const MAX_GENERATION: u64 = (1 << 30) - 1;

fn pack(generation: u64, state: u64, mask: u64) -> u64 {
    debug_assert!(generation <= MAX_GENERATION);
    (generation << GEN_SHIFT) | (state << STATE_SHIFT) | mask
}

fn gen_of(control: u64) -> u64 {
    control >> GEN_SHIFT
}

fn state_of(control: u64) -> u64 {
    (control >> STATE_SHIFT) & 3
}

fn mask_of(control: u64) -> u64 {
    control & 0xFFFF_FFFF
}

/// Clears PINS_BUSY on drop unless disarmed, so a panic between the flag CAS
/// and the manual release cannot wedge the slot for every future writer.
struct PinsGuard<'a> {
    pins: &'a AtomicU64,
    armed: bool,
}

impl Drop for PinsGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            log::error!("PINS_BUSY guard dropped while armed: clearing flag after panic");
            self.pins.fetch_and(!PINS_BUSY, Ordering::Release);
        }
    }
}

pub struct Mapping {
    fd: OwnedFd,
    base: *mut u8,
    layout: Layout,
}

// Fixed-size mapping; all mutable shared state is atomic or guarded by slot pins.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn shm_name() -> CString {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        CString::new(format!("/fshm_{}_{}", std::process::id(), n)).expect("name fits")
    }

    pub fn create(slots: usize, stride: usize) -> Result<Self, Error> {
        let layout = Layout::new(slots, stride)?;
        let name = Self::shm_name();
        let fd = unsafe {
            libc::shm_open(
                name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            log::error!(
                "shm_open {} failed: {}",
                name.to_string_lossy(),
                io::Error::last_os_error()
            );
            return Err(Error::Io);
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // The name is unlinked immediately: the kernel reclaims the object when the
        // last fd across all processes closes, so a crash leaves nothing behind.
        if unsafe { libc::shm_unlink(name.as_ptr()) } != 0 {
            log::error!("shm_unlink failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        if unsafe { libc::ftruncate(fd.as_raw_fd(), layout.total as libc::off_t) } != 0 {
            log::error!("ftruncate failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        let base = Self::mmap(fd.as_raw_fd(), layout.total)?;
        let mapping = Self { fd, base, layout };
        unsafe {
            let header = &mut *mapping.header();
            header.magic = MAGIC;
            header.version = 1;
            header.slots = layout.slots as u32;
            header.stride = layout.stride as u64;
            header.arena = layout.arena as u64;
        }
        Ok(mapping)
    }

    pub fn attach(fd: RawFd) -> Result<Self, Error> {
        let dup = unsafe { libc::dup(fd) };
        if dup < 0 {
            log::error!("dup failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        let fd = unsafe { OwnedFd::from_raw_fd(dup) };
        // A foreign or undersized object must fail before any mmap: reading a
        // header page past EOF on a small regular file would SIGBUS.
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            log::error!("fstat failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        let size = unsafe { stat.assume_init() }.st_size as usize;
        if size < PAGE {
            log::error!("attach: object of {} bytes is not an FSHM0001 ring", size);
            return Err(Error::Invalid);
        }
        // shm fds on macOS reject pread (ESPIPE); validate via a header-page map first.
        let header_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if header_ptr == libc::MAP_FAILED {
            log::error!("header mmap failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        let (slots, stride, arena) = unsafe {
            let header = &*(header_ptr.cast::<Header>());
            let fields = (
                header.magic,
                header.version,
                header.slots,
                header.stride,
                header.arena,
            );
            libc::munmap(header_ptr, PAGE);
            match fields {
                (MAGIC, 1, slots, stride, arena) => (slots as usize, stride as usize, arena),
                _ => {
                    log::error!("attach: foreign layout magic/version");
                    return Err(Error::Invalid);
                }
            }
        };
        let layout = Layout::new(slots, stride)?;
        if layout.arena as u64 != arena {
            log::error!("attach: arena mismatch {} != {}", layout.arena, arena);
            return Err(Error::Invalid);
        }
        if size < layout.total {
            log::error!(
                "attach: object of {} bytes smaller than ring of {}",
                size,
                layout.total
            );
            return Err(Error::Invalid);
        }
        let base = Self::mmap(fd.as_raw_fd(), layout.total)?;
        Ok(Self { fd, base, layout })
    }

    fn mmap(fd: RawFd, total: usize) -> Result<*mut u8, Error> {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            log::error!("mmap failed: {}", io::Error::last_os_error());
            return Err(Error::Io);
        }
        Ok(ptr.cast())
    }

    fn header(&self) -> *mut Header {
        self.base.cast()
    }

    fn slot(&self, i: usize) -> *mut Slot {
        unsafe { self.base.add(PAGE + i * size_of::<Slot>()).cast() }
    }

    fn payload(&self, i: usize) -> *mut u8 {
        unsafe { self.base.add(self.layout.arena + i * self.layout.stride) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        if unsafe { libc::munmap(self.base.cast(), self.layout.total) } != 0 {
            log::error!("munmap failed: {}", io::Error::last_os_error());
        }
    }
}

pub struct Ring {
    map: Mapping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub slot: usize,
    pub generation: u64,
}

pub struct Lease<'r> {
    pub(crate) ring: &'r Ring,
    pub(crate) slot: usize,
    pub(crate) generation: u64,
    pub(crate) worker: u32,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.ring.clear_bit(self.slot, self.generation, self.worker);
    }
}

impl Ring {
    pub fn create(slots: usize, stride: usize) -> Result<Self, Error> {
        Ok(Self {
            map: Mapping::create(slots, stride)?,
        })
    }

    /// Attach to a ring received over a Unix socket. The fd is duplicated.
    ///
    /// # Safety
    /// `fd` must be a valid FSHM0001 shared-memory descriptor.
    pub unsafe fn attach(fd: RawFd) -> Result<Self, Error> {
        Ok(Self {
            map: Mapping::attach(fd)?,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.map.fd.as_raw_fd()
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.map.fd.as_fd()
    }

    fn header(&self) -> &Header {
        unsafe { &*self.map.header() }
    }

    fn slot(&self, i: usize) -> &Slot {
        unsafe { &*self.map.slot(i) }
    }

    fn payload(&self, i: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.map.payload(i), self.map.layout.stride) }
    }

    pub fn advance_epoch(&self, epoch: u64) {
        self.header().epoch.fetch_max(epoch, Ordering::AcqRel);
    }

    pub fn epoch(&self) -> u64 {
        self.header().epoch.load(Ordering::Acquire)
    }

    /// Clear every lease bit held by a dead worker and mark its table entry dead.
    pub fn reclaim_dead_worker(&self, worker: u32) {
        if worker as usize >= 32 {
            return;
        }
        for i in 0..self.map.layout.slots {
            let slot = self.slot(i);
            let mut control = slot.control.load(Ordering::Acquire);
            loop {
                if mask_of(control) & (1 << worker) == 0 {
                    break;
                }
                let next = control & !(1 << worker);
                match slot.control.compare_exchange_weak(
                    control,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(cur) => control = cur,
                }
            }
        }
        let w = &self.header().workers[worker as usize];
        w.alive.store(0, Ordering::Release);
        log::info!("reclaim_dead_worker: worker {} reclaimed", worker);
    }

    pub fn publish(&self, data: &[u8], epoch: u64, now_ms: u64, ttl_ms: u64) -> Result<Key, Error> {
        let stride = self.map.layout.stride;
        if data.len() > stride {
            log::error!("publish: {} bytes exceeds stride {}", data.len(), stride);
            return Err(Error::Invalid);
        }
        let active = self.header().epoch.load(Ordering::Acquire);
        if epoch < active {
            log::error!("publish: epoch {} behind active {}", epoch, active);
            return Err(Error::Expired);
        }
        let slots = self.map.layout.slots;
        // Pass 0: prefer slots from an older epoch (no readers, no live borrows).
        for i in 0..slots {
            if let Some(key) = self.claim_slot(i, |slot, control| {
                state_of(control) == READY
                    && mask_of(control) == 0
                    && slot.epoch.load(Ordering::Acquire) < active
            }) {
                return Ok(self.write(i, data, epoch, now_ms, ttl_ms, key.generation));
            }
        }
        let cursor = (self.header().cursor.load(Ordering::Relaxed) as usize) % slots;
        // Pass 1-2: never-used slot at the cursor, then any idle slot there.
        for attempt in 0..2 {
            let check = move |_slot: &Slot, control: u64| match attempt {
                0 => state_of(control) == FREE,
                _ => mask_of(control) == 0 && state_of(control) == READY,
            };
            if let Some(key) = self.claim_slot(cursor, check) {
                return Ok(self.write(cursor, data, epoch, now_ms, ttl_ms, key.generation));
            }
        }
        // Pass 3: hard-TTL force reclaim. Slots with live borrows are never overwritten.
        for i in 0..slots {
            if let Some(key) = self.claim_slot(i, |slot, control| {
                if state_of(control) != READY {
                    return false;
                }
                let expiry = slot.expiry.load(Ordering::Acquire);
                expiry != 0 && now_ms > expiry
            }) {
                return Ok(self.write(i, data, epoch, now_ms, ttl_ms, key.generation));
            }
        }
        log::error!("publish: all {} slots busy", slots);
        Err(Error::Busy)
    }

    // Every claim path runs under PINS_BUSY: live pinned borrows make the
    // slot unclaimable, and borrows that race the flag bail out on it, so a
    // writer can never memcpy over an active reader.
    fn claim_slot(&self, i: usize, check: impl Fn(&Slot, u64) -> bool) -> Option<Key> {
        let slot = self.slot(i);
        let pins = slot.pins();
        loop {
            let p = pins.load(Ordering::Acquire);
            if p & !PINS_BUSY != 0 {
                return None;
            }
            if pins
                .compare_exchange(p, p | PINS_BUSY, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue;
            }
            // Flag held: new borrows see it and bail; existing ones drain here.
            // The guard clears the flag even if a check closure panics.
            let mut guard = PinsGuard { pins, armed: true };
            let drained = self.drain_pins(pins);
            let control = slot.control.load(Ordering::Acquire);
            let generation = if gen_of(control) == MAX_GENERATION {
                // Generation counter wrapped: roll to 0 instead of corrupting
                // the state bits. Leases from the previous cycle expire.
                log::warn!("claim_slot: slot {} generation rolled over", i);
                0
            } else {
                gen_of(control) + 1
            };
            let claimed = drained
                && check(slot, control)
                && slot
                    .control
                    .compare_exchange(
                        control,
                        pack(generation, WRITING, 0),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok();
            guard.armed = false;
            pins.fetch_and(!PINS_BUSY, Ordering::Release);
            return claimed.then_some(Key {
                slot: i,
                generation,
            });
        }
    }

    fn drain_pins(&self, pins: &AtomicU64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(10);
        let mut spins = 0u32;
        while pins.load(Ordering::Acquire) & !PINS_BUSY != 0 {
            if std::time::Instant::now() > deadline {
                return false;
            }
            // Brief spin, then back off so a preempted reader is not starved.
            if spins < 64 {
                std::thread::yield_now();
                spins += 1;
            } else {
                std::thread::sleep(std::time::Duration::from_micros(100));
            }
        }
        true
    }

    fn write(
        &self,
        i: usize,
        data: &[u8],
        epoch: u64,
        now_ms: u64,
        ttl_ms: u64,
        generation: u64,
    ) -> Key {
        let slot = self.slot(i);
        let dst = unsafe { std::slice::from_raw_parts_mut(self.map.payload(i), data.len()) };
        dst.copy_from_slice(data);
        slot.len.store(data.len() as u32, Ordering::Relaxed);
        slot.epoch.store(epoch, Ordering::Relaxed);
        slot.expiry
            .store(now_ms.saturating_add(ttl_ms), Ordering::Relaxed);
        // Release: the payload is visible to every reader that observes READY.
        slot.control
            .store(pack(generation, READY, 0), Ordering::Release);
        self.header()
            .cursor
            .store(((i + 1) % self.map.layout.slots) as u64, Ordering::Relaxed);
        Key {
            slot: i,
            generation,
        }
    }

    pub fn acquire(&self, key: Key, worker: u32) -> Result<Lease<'_>, Error> {
        self.acquire_bit(key, worker)?;
        Ok(Lease {
            ring: self,
            slot: key.slot,
            generation: key.generation,
            worker,
        })
    }

    /// Set the worker's lease bit without constructing a guard. Language
    /// bindings keep the bit and release it explicitly via `clear_bit`.
    pub fn acquire_bit(&self, key: Key, worker: u32) -> Result<(), Error> {
        if worker as usize >= 32 {
            log::error!("acquire: worker {} out of range", worker);
            return Err(Error::Invalid);
        }
        if key.generation > MAX_GENERATION {
            log::error!("acquire: generation {} out of 30-bit range", key.generation);
            return Err(Error::Invalid);
        }
        let slot = self.slot_checked(key.slot)?;
        let mut control = slot.control.load(Ordering::Acquire);
        loop {
            if state_of(control) != READY || gen_of(control) != key.generation {
                log::error!("acquire: slot {} g {} stale", key.slot, key.generation);
                return Err(Error::Expired);
            }
            let bit = 1u64 << worker;
            if mask_of(control) & bit != 0 {
                log::error!("acquire: worker {} already holds slot {}", worker, key.slot);
                return Err(Error::Busy);
            }
            match slot.control.compare_exchange_weak(
                control,
                control | bit,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(cur) => control = cur,
            }
        }
    }

    pub(crate) fn clear_bit(&self, slot_idx: usize, generation: u64, worker: u32) -> bool {
        let Ok(slot) = self.slot_checked(slot_idx) else {
            log::error!("clear_bit: slot {} out of range", slot_idx);
            return false;
        };
        let bit = 1u64 << worker;
        let mut control = slot.control.load(Ordering::Acquire);
        loop {
            if gen_of(control) != generation || mask_of(control) & bit == 0 {
                return false;
            }
            match slot.control.compare_exchange_weak(
                control,
                control & !bit,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(cur) => control = cur,
            }
        }
    }
}

impl Ring {
    /// Borrow a slot payload under a pin without touching lease bits.
    /// Binding layers call this for explicit-release lease models.
    pub fn borrow_bytes<R>(
        &self,
        slot_idx: usize,
        generation: u64,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, Error> {
        let slot = self.slot_checked(slot_idx)?;
        let pins = slot.pins();
        // Pin first: a pinned borrow blocks every writer claim, and the
        // generation re-check under the pin makes the read tear-free.
        pins.fetch_add(1, Ordering::AcqRel);
        // A writer holding PINS_BUSY is between drain and claim: bail instead
        // of reading a payload about to be overwritten.
        if pins.load(Ordering::Acquire) & PINS_BUSY != 0 {
            pins.fetch_sub(1, Ordering::Release);
            return Err(Error::Expired);
        }
        let control = slot.control.load(Ordering::Acquire);
        if gen_of(control) != generation || state_of(control) != READY {
            pins.fetch_sub(1, Ordering::Release);
            log::error!("borrow_bytes: lease on slot {} expired", slot_idx);
            return Err(Error::Expired);
        }
        let len = slot.len.load(Ordering::Acquire) as usize;
        let data = &self.payload(slot_idx)[..len];
        let result = f(data);
        pins.fetch_sub(1, Ordering::Release);
        Ok(result)
    }

    /// Pin a slot for a long-lived borrow (e.g. an exported Python view).
    /// The pin blocks every writer claim until `unpin`.
    pub fn pin(&self, slot_idx: usize, generation: u64) -> Result<usize, Error> {
        let slot = self.slot_checked(slot_idx)?;
        let pins = slot.pins();
        pins.fetch_add(1, Ordering::AcqRel);
        if pins.load(Ordering::Acquire) & PINS_BUSY != 0 {
            pins.fetch_sub(1, Ordering::Release);
            return Err(Error::Expired);
        }
        let control = slot.control.load(Ordering::Acquire);
        if gen_of(control) != generation || state_of(control) != READY {
            pins.fetch_sub(1, Ordering::Release);
            log::error!("pin: slot {} generation {} expired", slot_idx, generation);
            return Err(Error::Expired);
        }
        Ok(slot.len.load(Ordering::Acquire) as usize)
    }

    pub fn unpin(&self, slot_idx: usize) {
        if self.slot_checked(slot_idx).is_err() {
            log::error!("unpin: slot {} out of range", slot_idx);
            return;
        }
        let pins = self.slot(slot_idx).pins();
        loop {
            let p = pins.load(Ordering::Acquire);
            if p & !PINS_BUSY == 0 {
                log::error!("unpin: slot {} pin count underflow ignored", slot_idx);
                return;
            }
            if pins
                .compare_exchange_weak(p, p - 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Total mapped size in bytes (for binding-layer mmap exports).
    pub fn total_size(&self) -> usize {
        self.map.layout.total
    }

    /// Byte offset of a slot payload inside the mapping (for mmap views).
    pub fn payload_offset(&self, slot_idx: usize) -> Result<usize, Error> {
        self.slot_checked(slot_idx)?;
        Ok(self.map.layout.arena + slot_idx * self.map.layout.stride)
    }

    fn slot_checked(&self, i: usize) -> Result<&Slot, Error> {
        if i >= self.map.layout.slots {
            log::error!("slot {} out of range ({} slots)", i, self.map.layout.slots);
            return Err(Error::Invalid);
        }
        Ok(self.slot(i))
    }
}

impl Lease<'_> {
    /// Borrow the payload zero-copy. Fails once the slot has been reused.
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Result<R, Error> {
        self.ring.borrow_bytes(self.slot, self.generation, f)
    }

    /// Release the lease. False means the generation moved on and the bit
    /// was already cleared by the writer.
    pub fn release(&self) -> bool {
        self.ring.clear_bit(self.slot, self.generation, self.worker)
    }

    pub fn digest(&self) -> [u8; 32] {
        self.ring.slot(self.slot).digest()
    }
}

impl Slot {
    fn pins(&self) -> &AtomicU64 {
        &self.pins
    }

    fn digest(&self) -> [u8; 32] {
        unsafe { *self.digest.get() }
    }
}

impl AsRawFd for Ring {
    fn as_raw_fd(&self) -> RawFd {
        self.map.fd.as_raw_fd()
    }
}
