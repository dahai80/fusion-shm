# fusion-shm

[Simplified Chinese](README_CN.md)

Shared-memory media transport for local Fusion processes on Apple Silicon: fixed-slot anonymous POSIX rings for video frames and PCM audio, with Unix sockets carrying control messages and file descriptors (`SCM_RIGHTS`). Implements `FSHM0001` from `../architecture/osagent-optim-1226.md` §4.

One Rust crate, three link targets: `rlib` (Rust consumers), `staticlib` (Go gateway via cgo), `cdylib` (`fusion_shm_py`, PyO3 abi3-py311).

## Layout

- Video pool: 32 x 8 MiB; audio pool: 128 x 64 KiB (limits enforced by `Layout`).
- 16 KiB header with 32 worker entries; 128-byte slot descriptors from `0x4000`; 16 KiB-aligned arena and slot strides.
- One `AtomicU64` per slot packs generation (30 bits), state (2 bits) and a 32-bit reader mask; writers publish `READY` with release ordering, readers CAS their bit in and out with generation checks.
- Writers prefer stale-epoch slots, then the cursor slot, then hard-TTL force reclaim; a live pinned borrow is never overwritten (publish returns busy instead).
- `reclaim_dead_worker` clears every lease bit of a dead process; the kernel reclaims the object when the last fd closes (name unlinked at creation).

## Build and test

```sh
cargo test                      # core lease/TTL/epoch protocol tests
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
cargo build --release           # staticlib for cgo

maturin develop --release --features python   # into the activated venv
python -m pytest tests/         # includes the G1 cross-process gate

cd tests/go && go test ./...    # cgo binding against libfusion_shm.a
```

G1 (`tests/test_g1_gate.py`): one writer, four readers, 2,000 frames verified by SHA-256 with zero tearing, plus SIGKILL orphan recovery. Requires macOS (POSIX shm + SCM_RIGHTS).

## API sketch

Python:

```python
ring = shm.ShmRing.create(slots, stride)
key = ring.publish(data, epoch, now_ms, ttl_ms)   # -> (slot, generation)
lease = ring.acquire(key, worker)
data = lease.read()          # copied under a pin; raises LeaseExpired if reused
with lease.view() as view:   # pinned window; writers get SlotBusy while held
    ...
lease.release()
ring.reclaim_dead_worker(worker)
```

Go (`tests/go` wraps the C ABI in `include/fusion_shm.h`): `Create/Attach`, `Publish`, `Acquire`, `Read`, `Release`, `AdvanceEpoch`, `ReclaimDeadWorker`; error codes 0..4.

## Known limits

- Python `lease.read()` and `view()` copy the payload; a zero-copy Python memoryview needs a buffer-protocol binding pyo3 0.29 no longer exposes.
- The Go gateway link is validated by tests only; nothing in fusion-gateway consumes it yet.
