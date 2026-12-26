"""G1 acceptance suite for fusion_shm_py (macOS ARM64).

Task 2 scope: import, single-process roundtrip with SHA-256, TTL expiry,
duplicate-lease rejection. Task 3 adds cross-process workers and SIGKILL
recovery.
"""

import hashlib
import socket

import pytest

import fusion_shm_py as shm

PAGE = 16384


def test_module_exposes_api():
    for name in ("ShmRing", "ShmLease", "SlotBusy", "LeaseExpired", "ShmInvalid", "ShmIoError"):
        assert hasattr(shm, name), name


def test_roundtrip_sha256():
    ring = shm.ShmRing.create(4, PAGE)
    payload = bytes(range(256)) * 64
    key = ring.publish(payload, epoch=1, now_ms=0, ttl_ms=10_000)
    lease = ring.acquire(key, worker=1)
    data = lease.read()
    assert hashlib.sha256(data).hexdigest() == hashlib.sha256(payload).hexdigest()
    assert lease.release() is True


def test_duplicate_lease_rejected():
    ring = shm.ShmRing.create(2, PAGE)
    key = ring.publish(b"frame", epoch=1, now_ms=0, ttl_ms=10_000)
    ring.acquire(key, worker=2)
    with pytest.raises(shm.SlotBusy):
        ring.acquire(key, worker=2)


def test_ttl_force_reclaim_expires_old_lease():
    ring = shm.ShmRing.create(1, PAGE)
    key = ring.publish(b"old", epoch=1, now_ms=0, ttl_ms=5)
    lease = ring.acquire(key, worker=0)
    next_key = ring.publish(b"new", epoch=1, now_ms=10, ttl_ms=5)
    with pytest.raises(shm.LeaseExpired):
        lease.read()
    assert lease.release() is False
    lease2 = ring.acquire(next_key, worker=0)
    assert lease2.read() == b"new"


def test_epoch_stale_publish_rejected():
    ring = shm.ShmRing.create(2, PAGE)
    ring.advance_epoch(3)
    with pytest.raises(shm.LeaseExpired):
        ring.publish(b"late", epoch=2, now_ms=0, ttl_ms=10)


def test_attach_from_duped_fd():
    ring = shm.ShmRing.create(2, PAGE)
    a, b = socket.socketpair()
    socket.send_fds(a, [b"fd"], [ring.fileno()])
    (fd,) = socket.recv_fds(b, 1, 1)[1]
    peer = shm.ShmRing.attach_fd(fd)
    key = ring.publish(b"shared", epoch=1, now_ms=0, ttl_ms=10_000)
    lease = peer.acquire(key, worker=5)
    assert lease.read() == b"shared"


def test_live_view_blocks_overwrite_then_allows():
    ring = shm.ShmRing.create(1, PAGE)
    key = ring.publish(b"first", epoch=1, now_ms=0, ttl_ms=5)
    lease = ring.acquire(key, worker=0)
    with lease.view() as view:
        assert bytes(view) == b"first"
        # A live borrow is never overwritten, even past TTL.
        with pytest.raises(shm.SlotBusy):
            ring.publish(b"second", epoch=1, now_ms=10, ttl_ms=5)
    ring.publish(b"second", epoch=1, now_ms=10, ttl_ms=5)


def test_mmap_close_rejected_while_exported():
    import mmap
    import os

    ring = shm.ShmRing.create(1, PAGE)
    ring.publish(b"frame", epoch=1, now_ms=0, ttl_ms=10_000)
    mapping = mmap.mmap(os.dup(ring.fileno()), PAGE)
    exported = memoryview(mapping)
    with pytest.raises(BufferError):
        mapping.close()
    exported.release()
    mapping.close()


def test_view_is_zero_copy_mmap_backed():
    import mmap

    ring = shm.ShmRing.create(1, PAGE)
    payload = bytes(range(256)) * 64
    key = ring.publish(payload, epoch=1, now_ms=0, ttl_ms=10_000)
    lease = ring.acquire(key, worker=0)
    with lease.view() as view:
        assert isinstance(view, memoryview)
        assert view.readonly
        assert bytes(view) == payload
        assert len(view) == len(payload)
        # Zero copy: the view's backing object is the ring's own mmap,
        # not a Python-side buffer copy.
        assert isinstance(view.obj, mmap.mmap)


def test_lease_context_manager_releases_bit():
    ring = shm.ShmRing.create(1, PAGE)
    key = ring.publish(b"frame", epoch=1, now_ms=0, ttl_ms=10_000)
    with ring.acquire(key, worker=1) as lease:
        assert lease.read() == b"frame"
    # The reader bit is gone: worker 1 can acquire again immediately.
    lease = ring.acquire(key, worker=1)
    assert lease.read() == b"frame"
    lease.release()


def test_lease_context_manager_releases_on_exception():
    ring = shm.ShmRing.create(1, PAGE)
    key = ring.publish(b"frame", epoch=1, now_ms=0, ttl_ms=10_000)
    with pytest.raises(RuntimeError):
        with ring.acquire(key, worker=2) as lease:
            raise RuntimeError("boom")
    lease = ring.acquire(key, worker=2)
    assert lease.read() == b"frame"
    lease.release()
