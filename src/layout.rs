use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, AtomicU64};

use crate::Error;

pub const PAGE: usize = 16384;
pub const VIDEO: (usize, usize) = (32, 8 * 1024 * 1024);
pub const AUDIO: (usize, usize) = (128, 64 * 1024);
pub const MAGIC: [u8; 8] = *b"FSHM0001";

#[repr(C, align(128))]
pub struct Worker {
    pub pid: AtomicU32,
    pub alive: AtomicU32,
    pub heartbeat_ms: AtomicU64,
}

#[repr(C, align(16384))]
pub struct Header {
    pub magic: [u8; 8],
    pub version: u32,
    pub slots: u32,
    pub stride: u64,
    pub arena: u64,
    pub cursor: AtomicU64,
    pub epoch: AtomicU64,
    pub workers: [Worker; 32],
}

#[repr(C, align(128))]
pub struct Slot {
    pub control: AtomicU64,
    pub epoch: AtomicU64,
    pub len: AtomicU32,
    pub expiry: AtomicU64,
    pub checksum: AtomicU32,
    pub digest: UnsafeCell<[u8; 32]>,
    // Low bits protect actual byte borrows; bit 32 excludes them during a write.
    pub pins: AtomicU64,
}

const _: () = assert!(size_of::<Slot>() == 128 && size_of::<Header>() == PAGE);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub slots: usize,
    pub stride: usize,
    pub arena: usize,
    pub total: usize,
}

impl Layout {
    pub fn new(slots: usize, stride: usize) -> Result<Self, Error> {
        if !(1..=128).contains(&slots)
            || !(PAGE..=VIDEO.1).contains(&stride)
            || !stride.is_multiple_of(PAGE)
        {
            return Err(Error::Invalid);
        }
        let arena = (PAGE + slots * size_of::<Slot>()).next_multiple_of(PAGE);
        Ok(Self {
            slots,
            stride,
            arena,
            total: arena + slots * stride,
        })
    }
}
