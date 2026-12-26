//! C ABI for cgo consumers (fusion-gateway). See include/fusion_shm.h.

use std::os::fd::{AsRawFd, RawFd};
use std::slice;

use crate::{Error, Key, Ring};

const FSHM_OK: i32 = 0;
const FSHM_INVALID: i32 = 1;
const FSHM_BUSY: i32 = 2;
const FSHM_EXPIRED: i32 = 3;
const FSHM_IO: i32 = 4;

fn code(err: Error) -> i32 {
    match err {
        Error::Invalid => FSHM_INVALID,
        Error::Busy => FSHM_BUSY,
        Error::Expired => FSHM_EXPIRED,
        Error::Io => FSHM_IO,
    }
}

/// # Safety
/// `ring` must be a handle returned by `fshm_ring_create`/`fshm_ring_attach`
/// that has not been freed.
unsafe fn deref_ring<'a>(ring: *mut Ring) -> &'a Ring {
    unsafe { &*ring }
}

#[unsafe(no_mangle)]
pub extern "C" fn fshm_version() -> u32 {
    1
}

/// # Safety
/// `stride` must be a 16 KiB multiple within the video pool limit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_ring_create(slots: u32, stride: u32) -> *mut Ring {
    match Ring::create(slots as usize, stride as usize) {
        Ok(ring) => Box::into_raw(Box::new(ring)),
        Err(err) => {
            log::error!("fshm_ring_create: {err}");
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `fd` must be a valid FSHM0001 descriptor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_ring_attach(fd: RawFd) -> *mut Ring {
    match unsafe { Ring::attach(fd) } {
        Ok(ring) => Box::into_raw(Box::new(ring)),
        Err(err) => {
            log::error!("fshm_ring_attach: {err}");
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `ring` must be a valid handle, freed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_ring_free(ring: *mut Ring) {
    if !ring.is_null() {
        drop(unsafe { Box::from_raw(ring) });
    }
}

/// # Safety
/// `ring` must be a valid handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_ring_fd(ring: *mut Ring) -> RawFd {
    if ring.is_null() {
        log::error!("fshm_ring_fd: null ring handle");
        return -1;
    }
    unsafe { deref_ring(ring) }.as_raw_fd()
}

/// # Safety
/// `ring` valid; `data`/`out_slot`/`out_generation` valid for their lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_publish(
    ring: *mut Ring,
    data: *const u8,
    len: u32,
    epoch: u64,
    now_ms: u64,
    ttl_ms: u64,
    out_slot: *mut u32,
    out_generation: *mut u64,
) -> i32 {
    if ring.is_null() {
        log::error!("fshm_publish: null ring handle");
        return FSHM_INVALID;
    }
    if data.is_null() && len > 0 {
        log::error!("fshm_publish: null data with len {len}");
        return FSHM_INVALID;
    }
    let payload = if len == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, len as usize) }
    };
    match unsafe { deref_ring(ring) }.publish(payload, epoch, now_ms, ttl_ms) {
        Ok(Key { slot, generation }) => {
            if !out_slot.is_null() {
                unsafe { *out_slot = slot as u32 };
            }
            if !out_generation.is_null() {
                unsafe { *out_generation = generation };
            }
            FSHM_OK
        }
        Err(err) => code(err),
    }
}

/// # Safety
/// `ring` must be a valid handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_acquire(
    ring: *mut Ring,
    slot: u32,
    generation: u64,
    worker: u32,
) -> i32 {
    if ring.is_null() {
        log::error!("fshm_acquire: null ring handle");
        return FSHM_INVALID;
    }
    let key = Key {
        slot: slot as usize,
        generation,
    };
    match unsafe { deref_ring(ring) }.acquire_bit(key, worker) {
        Ok(()) => FSHM_OK,
        Err(err) => code(err),
    }
}

/// # Safety
/// `ring` valid; `buf` writable for `cap` bytes; `out_len` writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_read(
    ring: *mut Ring,
    slot: u32,
    generation: u64,
    buf: *mut u8,
    cap: u32,
    out_len: *mut u32,
) -> i32 {
    if ring.is_null() {
        log::error!("fshm_read: null ring handle");
        return FSHM_INVALID;
    }
    let mut payload_len = 0u32;
    let dst = if cap == 0 {
        &mut [][..]
    } else if buf.is_null() {
        log::error!("fshm_read: null buffer with cap {cap}");
        return FSHM_INVALID;
    } else {
        unsafe { slice::from_raw_parts_mut(buf, cap as usize) }
    };
    let result = unsafe { deref_ring(ring) }.borrow_bytes(slot as usize, generation, |data| {
        payload_len = data.len() as u32;
        if dst.len() < data.len() {
            return Err(Error::Invalid);
        }
        dst[..data.len()].copy_from_slice(data);
        Ok(data.len())
    });
    if !out_len.is_null() {
        unsafe { *out_len = payload_len };
    }
    match result {
        Ok(Ok(_)) => FSHM_OK,
        Ok(Err(Error::Invalid)) => {
            log::error!("fshm_read: buffer cap {cap} below payload length {payload_len}");
            FSHM_INVALID
        }
        Ok(Err(err)) => code(err),
        Err(err) => code(err),
    }
}

/// # Safety
/// `ring` must be a valid handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_release(
    ring: *mut Ring,
    slot: u32,
    generation: u64,
    worker: u32,
) -> i32 {
    if ring.is_null() {
        log::error!("fshm_release: null ring handle");
        return FSHM_INVALID;
    }
    let cleared = unsafe { deref_ring(ring) }.clear_bit(slot as usize, generation, worker);
    i32::from(cleared)
}

/// # Safety
/// `ring` must be a valid handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_advance_epoch(ring: *mut Ring, epoch: u64) {
    if ring.is_null() {
        log::error!("fshm_advance_epoch: null ring handle");
        return;
    }
    unsafe { deref_ring(ring) }.advance_epoch(epoch);
}

/// # Safety
/// `ring` must be a valid handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fshm_reclaim_dead_worker(ring: *mut Ring, worker: u32) {
    if ring.is_null() {
        log::error!("fshm_reclaim_dead_worker: null ring handle");
        return;
    }
    unsafe { deref_ring(ring) }.reclaim_dead_worker(worker);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn null_ring_and_null_buffers_are_rejected() {
        unsafe {
            let mut slot = 0u32;
            let mut generation = 0u64;
            assert_eq!(
                fshm_publish(
                    ptr::null_mut(),
                    ptr::null(),
                    0,
                    1,
                    0,
                    5,
                    &mut slot,
                    &mut generation
                ),
                FSHM_INVALID
            );
            assert_eq!(fshm_acquire(ptr::null_mut(), 0, 1, 0), FSHM_INVALID);
            assert_eq!(
                fshm_read(ptr::null_mut(), 0, 1, ptr::null_mut(), 0, ptr::null_mut()),
                FSHM_INVALID
            );
            let ring = fshm_ring_create(1, 16384);
            assert!(!ring.is_null());
            assert_eq!(
                fshm_publish(ring, ptr::null(), 5, 1, 0, 5, &mut slot, &mut generation),
                FSHM_INVALID
            );
            assert_eq!(
                fshm_publish(ring, ptr::null(), 0, 1, 0, 5, &mut slot, &mut generation),
                FSHM_OK
            );
            let payload = [7u8; 5];
            assert_eq!(
                fshm_publish(
                    ring,
                    payload.as_ptr(),
                    5,
                    1,
                    0,
                    5,
                    &mut slot,
                    &mut generation
                ),
                FSHM_OK
            );
            let mut len = 0u32;
            assert_eq!(
                fshm_read(ring, slot, generation, ptr::null_mut(), 0, &mut len),
                FSHM_INVALID
            );
            assert!(len > 0);
            assert_eq!(
                fshm_read(ring, slot, generation, ptr::null_mut(), len - 1, &mut len),
                FSHM_INVALID
            );
            fshm_ring_free(ring);
        }
    }
}
