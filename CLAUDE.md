# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Scope and status

`fusion-shm` is the macOS media data plane for Fusion: fixed-slot anonymous POSIX shared-memory rings for video frames and PCM audio, per `../architecture/osagent-optim-1226.md` §4. Implemented in Rust with three link targets: `rlib`, `staticlib` (Go gateway via cgo), and a PyO3 `cdylib` (`fusion_shm_py`, abi3-py311). Library only — no daemon.

## Build and verification

Activate the shared environment first: `source ../.venv/bin/activate`.

```sh
cargo test --offline                        # core protocol tests (src + tests/ring.rs)
cargo clippy --offline --all-targets -- -D warnings
cargo fmt --all --check
cargo build --release                       # staticlib for cgo
maturin develop --release --features python # install extension into the venv
python -m pytest tests/                     # unit + G1 cross-process gate (macOS only)
(cd tests/go && go vet ./... && go test ./...)   # cgo binding vs target/release/libfusion_shm.a
```

G1 (`tests/test_g1_gate.py`): 1 writer, 4 readers, 2,000 SHA-256-verified frames over real SCM_RIGHTS fd passing, plus SIGKILL orphan recovery via `reclaim_dead_worker`. Tests use fork start method only so pre-created socketpairs reach children; the ring fd itself still travels over sockets.

## Layout and lease invariants

- Video pool 32 × 8 MiB, audio pool 128 × 64 KiB; 16 KiB header with 32 worker entries; 128-byte descriptors from `0x4000`; arena and strides 16 KiB aligned.
- One `AtomicU64` per slot: generation 30 bits | state 2 bits | reader mask 32 bits. Writer publishes `READY` with `Release`; readers CAS bits with generation checks; stale releases never clear a new generation.
- Writer slot order: stale-epoch slot, cursor slot, hard-TTL force reclaim. Pinned borrows are never overwritten — publish returns `Busy` while `pins` (bit 63 is the writer exclusion flag) is held. `pin`/`unpin` back Python `lease.view()`.
- `Mapping::create` does `shm_open` (mode 0600, name `/fshm_<pid>_<seq>`) then immediately `shm_unlink`; fds travel over `SCM_RIGHTS` and the kernel reclaims the object when the last fd closes. macOS shm fds reject `pread` — attach validates via a header-page map.

## Binding notes (learned the hard way)

- `Ring::acquire` returns a guard whose `Drop` releases the reader bit; bindings use `acquire_bit` + `borrow_bytes` + `clear_bit` for explicit-release semantics. Do not construct temporary `Lease` values in bindings.
- pyo3 0.29: `Python::detach` (not `allow_threads`); no user-facing buffer protocol, so zero-copy views mmap the ring from Python (`lease.view()` returns a memoryview over a read-only `mmap`, sliced via `payload_offset`/`total_size`) instead of exporting a Rust buffer. Go cgo cannot live in `_test.go` files — the binding is `tests/go/shm.go`.
- mmap access must be passed as a keyword (`access=mmap.ACCESS_READ`); positionally it lands on `flags` (ACCESS_READ == MAP_SHARED == 1) and silently yields a writable mapping.
- The writer's PINS_BUSY flag is cleared by a `PinsGuard` Drop plus an explicit `fetch_and`; disarm the guard before the manual clear or the flag stays set and every reader bails with Expired.
- Errors map 1:1 across layers: `Invalid/Busy/Expired/Io` ↔ Python `ShmInvalid/SlotBusy/LeaseExpired/ShmIoError` ↔ C codes 1..4.

## Integration boundaries

- The Go gateway owns ring creation, worker identity and epoch changes; it consumes the C ABI (`include/fusion_shm.h`) via purego (`fusion-gateway/internal/media`, `FUSION_MEDIA_SHM=1` + `FUSION_SHM_DYLIB`), keeping CGO_ENABLED=0. `cargo build --release` produces both `libfusion_shm.a` (cgo/static) and `libfusion_shm.dylib` (purego).
- Do not extend the 128-byte file-backed routing snapshot (`../fusion-mlx/fusion_mlx/routes_internal/route_snapshot.py`, `../fusion-gateway/internal/hardware/route_shm.go`) — that is telemetry, not a media ring.
- Python publishes from a caller-owned buffer: the source is copied under the GIL with the buffer export held, then the publish runs under `Python::detach`.
