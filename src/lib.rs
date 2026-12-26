mod ffi;
mod layout;
mod mapping;
#[cfg(feature = "python")]
mod python;

use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Busy,
    Expired,
    Io,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid => write!(f, "invalid argument or layout"),
            Error::Busy => write!(f, "no free slot or lease already held"),
            Error::Expired => write!(f, "lease or epoch expired"),
            Error::Io => write!(f, "shared memory syscall failed"),
        }
    }
}

impl std::error::Error for Error {}

pub use layout::{AUDIO, PAGE, VIDEO};
pub use mapping::{Key, Lease, Ring};
