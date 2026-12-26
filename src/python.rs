use std::os::fd::AsRawFd;
use std::sync::Mutex;

use pyo3::buffer::PyBuffer;
use pyo3::create_exception;
use pyo3::exceptions::{PyBufferError, PyException};
use pyo3::prelude::*;
use pyo3::types::PySlice;

use crate::{Error, Key, PAGE, Ring, VIDEO};

create_exception!(
    fusion_shm_py,
    ShmInvalid,
    PyException,
    "Invalid argument or foreign layout"
);
create_exception!(
    fusion_shm_py,
    SlotBusy,
    PyException,
    "No free slot or lease already held"
);
create_exception!(
    fusion_shm_py,
    LeaseExpired,
    PyException,
    "Lease or epoch expired"
);
create_exception!(
    fusion_shm_py,
    ShmIoError,
    PyException,
    "Shared memory syscall failed"
);

fn raise(err: Error) -> PyErr {
    match err {
        Error::Invalid => ShmInvalid::new_err(err.to_string()),
        Error::Busy => SlotBusy::new_err(err.to_string()),
        Error::Expired => LeaseExpired::new_err(err.to_string()),
        Error::Io => ShmIoError::new_err(err.to_string()),
    }
}

/// A lease over one shared slot. Call `read()` promptly and `release()` when
/// done; an expired lease raises `LeaseExpired` instead of returning torn data.
///
/// Holding the lease keeps the owning ring alive via a strong reference.
#[pyclass]
struct ShmLease {
    ring: Py<ShmRing>,
    slot: usize,
    generation: u64,
    worker: u32,
}

#[pymethods]
impl ShmLease {
    fn read(&self, py: Python<'_>) -> PyResult<Vec<u8>> {
        let ring = self.ring.bind(py).borrow();
        ring.ring
            .borrow_bytes(self.slot, self.generation, |data| data.to_vec())
            .map_err(raise)
    }

    fn release(&self, py: Python<'_>) -> bool {
        let ring = self.ring.bind(py).borrow();
        ring.ring.clear_bit(self.slot, self.generation, self.worker)
    }

    /// Context manager support so `with ring.acquire(...) as lease:` always
    /// releases the reader bit, even on exception paths.
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (*_exc))]
    fn __exit__(&self, py: Python<'_>, _exc: &Bound<'_, PyAny>) -> bool {
        self.release(py);
        false
    }

    /// Context manager exposing the payload as a read-only memoryview.
    /// The pin held for the view's lifetime blocks any writer overwrite.
    fn view(&self, py: Python<'_>) -> PyResult<ShmView> {
        Ok(ShmView {
            ring: self.ring.clone_ref(py),
            slot: self.slot,
            generation: self.generation,
            mapping: Mutex::new(None),
            view: Mutex::new(None),
        })
    }
}

/// A pinned, zero-copy read-only view over one slot payload, backed by a
/// read-only mmap of the ring. Use as a context manager; the pin is
/// released and the mapping closed on exit.
#[pyclass]
struct ShmView {
    ring: Py<ShmRing>,
    slot: usize,
    generation: u64,
    mapping: Mutex<Option<Py<PyAny>>>,
    view: Mutex<Option<Py<PyAny>>>,
}

#[pymethods]
impl ShmView {
    fn __enter__<'py>(slf: PyRef<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        if slf.view.lock().unwrap().is_some() {
            return Err(ShmInvalid::new_err("view already active"));
        }
        let ring = slf.ring.bind(py).borrow();
        let len = ring.ring.pin(slf.slot, slf.generation).map_err(raise)?;
        match Self::build(&slf, py, len) {
            Ok(view) => Ok(view.into_bound(py)),
            Err(err) => {
                ring.ring.unpin(slf.slot);
                Err(err)
            }
        }
    }

    #[pyo3(signature = (*_exc))]
    fn __exit__(&self, py: Python<'_>, _exc: &Bound<'_, PyAny>) -> bool {
        if let Some(view) = self.view.lock().unwrap().take() {
            if let Err(err) = view.bind(py).call_method0("release") {
                log::error!("ShmView.__exit__: releasing memoryview failed: {err}");
            }
        }
        if let Some(mapping) = self.mapping.lock().unwrap().take() {
            if let Err(err) = mapping.bind(py).call_method0("close") {
                log::error!("ShmView.__exit__: closing mmap failed: {err}");
            }
        }
        let ring = self.ring.bind(py).borrow();
        ring.ring.unpin(self.slot);
        false
    }
}

impl ShmView {
    /// mmap the ring read-only and return a zero-copy memoryview of the
    /// slot payload. The payload stays pinned for the view's lifetime, so
    /// the writer cannot overwrite the bytes underneath.
    fn build(slf: &Self, py: Python<'_>, len: usize) -> PyResult<Py<PyAny>> {
        let (offset, total, fd) = {
            let ring = slf.ring.bind(py).borrow();
            (
                ring.ring.payload_offset(slf.slot).map_err(raise)?,
                ring.ring.total_size(),
                ring.fileno(),
            )
        };
        let mmap_mod = py.import("mmap")?;
        let kwargs = pyo3::types::PyDict::new(py);
        kwargs.set_item("access", mmap_mod.getattr("ACCESS_READ")?)?;
        let mapping = mmap_mod.getattr("mmap")?.call((fd, total), Some(&kwargs))?;
        let full = py
            .import("builtins")?
            .getattr("memoryview")?
            .call1((mapping.clone(),))?;
        let view = full.call_method1(
            "__getitem__",
            (PySlice::new(
                py,
                offset as isize,
                (offset + len) as isize,
                1,
            ),),
        )?;
        *slf.mapping.lock().unwrap() = Some(mapping.unbind());
        Ok(view.unbind())
    }
}

#[pyclass]
struct ShmRing {
    ring: Ring,
}

impl ShmRing {
    fn parse_key(key: (usize, u64)) -> Key {
        Key {
            slot: key.0,
            generation: key.1,
        }
    }
}

#[pymethods]
impl ShmRing {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyAny>, _kwargs: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Err(PyException::new_err(
            "use ShmRing.create or ShmRing.attach_fd",
        ))
    }

    #[staticmethod]
    fn create(slots: usize, stride: usize) -> PyResult<Self> {
        if stride > VIDEO.1 {
            return Err(ShmInvalid::new_err(format!(
                "stride {} exceeds maximum {}",
                stride, VIDEO.1
            )));
        }
        Ok(Self {
            ring: Ring::create(slots, stride).map_err(raise)?,
        })
    }

    #[staticmethod]
    fn attach_fd(fd: i32) -> PyResult<Self> {
        // Safety: the fd must be a valid FSHM0001 descriptor; validity is
        // checked inside attach via the header magic and layout.
        let ring = unsafe { Ring::attach(fd) }.map_err(raise)?;
        Ok(Self { ring })
    }

    fn fileno(&self) -> i32 {
        self.ring.as_raw_fd()
    }

    fn publish<'py>(
        &self,
        py: Python<'py>,
        data: &Bound<'py, PyAny>,
        epoch: u64,
        now_ms: u64,
        ttl_ms: u64,
    ) -> PyResult<(usize, u64)> {
        let buffer = PyBuffer::<u8>::get(data).map_err(|e| {
            PyBufferError::new_err(format!("publish expects a contiguous byte buffer: {e}"))
        })?;
        let len = buffer.item_count();
        if len > PAGE * 512 {
            return Err(ShmInvalid::new_err("buffer larger than maximum stride"));
        }
        // Copy the source under the GIL: the buffer export stays pinned for
        // the whole copy, so a concurrent resize cannot race the read.
        let mut staged = vec![0u8; len];
        buffer.copy_to_slice(py, &mut staged)?;
        // Publishing is atomic bookkeeping plus a memcpy; drop the GIL for it.
        let key = py
            .detach(move || self.ring.publish(&staged, epoch, now_ms, ttl_ms))
            .map_err(raise)?;
        Ok((key.slot, key.generation))
    }

    fn acquire(self_: PyRef<'_, Self>, key: (usize, u64), worker: u32) -> PyResult<ShmLease> {
        let key = Self::parse_key(key);
        self_.ring.acquire_bit(key, worker).map_err(raise)?;
        Ok(ShmLease {
            ring: Py::from(self_),
            slot: key.slot,
            generation: key.generation,
            worker,
        })
    }

    fn advance_epoch(&self, epoch: u64) {
        self.ring.advance_epoch(epoch);
    }

    fn epoch(&self) -> u64 {
        self.ring.epoch()
    }

    fn reclaim_dead_worker(&self, worker: u32) {
        self.ring.reclaim_dead_worker(worker);
    }
}

#[pymodule]
fn fusion_shm_py(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<ShmRing>()?;
    m.add_class::<ShmLease>()?;
    m.add_class::<ShmView>()?;
    m.add("ShmInvalid", m.py().get_type::<ShmInvalid>())?;
    m.add("SlotBusy", m.py().get_type::<SlotBusy>())?;
    m.add("LeaseExpired", m.py().get_type::<LeaseExpired>())?;
    m.add("ShmIoError", m.py().get_type::<ShmIoError>())?;
    m.add("PAGE", PAGE)?;
    Ok(())
}
