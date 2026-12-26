# Fusion SHM Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver the shared media library and exercise G1 across real process boundaries.

**Architecture:** One FSHM0001 layout and lease engine. Python binds the core; Go links a static C ABI and owns descriptor distribution, not a second media implementation.

**Tech Stack:** Rust, libc, SHA-256, PyO3 abi3-py311, cgo, pytest.

**Spec:** `../architecture/osagent-optim-1226.md` §§4, 10.1, with the approved Go gateway adaptation.

## Global Constraints

Apple Silicon, 16 KiB pages, 128-byte descriptors, 32 worker bits, gateway worker 31. No production daemon. No changes to sibling services or Git publication.

## Review Focus

- Reject invalid sizes, worker IDs and foreign layouts before pointer arithmetic.
- Reject duplicate worker leases and stale releases after generation changes.
- Never overwrite an active memory borrow, even on TTL expiry.
- After confirmed process death clear both pins and reader bits before worker reuse.
- Test descriptor handoff on macOS rather than assuming POSIX descriptors are transferable.

### Task 1: Rust core

- [ ] Add `tests/ring.rs` covering bounds, epoch preference, duplicate reads, TTL, live borrows and late release. Verify red with `cargo test --test ring`.
- [ ] Implement `src/lib.rs`, `src/mapping.rs` and layout in `src/layout.rs`: `Ring::create`, `Ring::attach`, `publish`, `acquire`, `Lease::with_bytes`, `release`, `reclaim_dead_worker`. Verify green with `cargo test`.

### Task 2: Bindings and transfer

- [ ] Exercise the missing Python module and C ABI with `tests/test_shm_concurrency.py` and `tests/go/main.go`.
- [ ] Implement `src/python.rs`, `src/ffi.rs`, `include/fusion_shm.h`. Verify mapping lifetime, SHA-256 and cross-runtime attachment with release builds.

### Task 3: G1 and distribution

- [ ] Verify four concurrent readers see all 2,000 frames. Check SIGKILL/EOF and deterministic expiry separately with pytest.
- [ ] Run formatting, Clippy, release build, extension and cgo checks, then document actual API and limitations in README files and CLAUDE.md.
