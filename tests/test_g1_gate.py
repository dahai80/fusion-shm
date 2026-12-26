"""G1 gate: cross-process SHM concurrency and self-healing (macOS ARM64).

Topology: one writer, four readers, 2,000 frames, SHA-256 verified zero
tearing; SIGKILL'd worker recovered via reclaim_dead_worker. Fork start
method is used so pre-created socketpairs reach the children; the ring fd
itself still travels over SCM_RIGHTS and every child attaches from it.
"""

import hashlib
import multiprocessing
import os
import signal
import socket
import struct

import pytest

import fusion_shm_py as shm

PAGE = 16384
SLOTS = 4
READERS = 4
FRAMES = 2000
WORKER_BASE = 1

ctx = multiprocessing.get_context("fork")

SOCKET_TIMEOUT_S = 120


def set_timeout(*socks):
    for sock in socks:
        sock.settimeout(SOCKET_TIMEOUT_S)


def writer_process(pair_to_parent, reader_pairs):
    ring = shm.ShmRing.create(1, PAGE)
    socket.send_fds(pair_to_parent, [b"fd"], [ring.fileno()])
    epoch = 1
    for i in range(FRAMES):
        body = struct.pack("<I", i) + bytes((i + j) % 256 for j in range(480))
        payload = hashlib.sha256(body).digest() + body
        epoch += 1
        key = ring.publish(payload, epoch=epoch, now_ms=i, ttl_ms=10**9)
        blob = struct.pack("<IIQ", key[0], key[1], 0)
        for wsock in reader_pairs:
            wsock.sendall(blob)
        for wsock in reader_pairs:
            ack = wsock.recv(1)
            assert ack == b"\x01"
    for wsock in reader_pairs:
        wsock.sendall(bytes(16))
    pair_to_parent.send(b"done")


def recv_exact(sock, count):
    chunks = []
    while sum(len(c) for c in chunks) < count:
        chunk = sock.recv(count - sum(len(c) for c in chunks))
        if not chunk:
            raise ConnectionError("peer closed")
        chunks.append(chunk)
    return b"".join(chunks)


def reader_process(fd_sock, key_sock, reader_id):
    (fd,) = socket.recv_fds(fd_sock, 1, 1)[1]
    ring = shm.ShmRing.attach_fd(fd)
    while True:
        header = recv_exact(key_sock, 16)
        if header == bytes(16):
            break
        slot, generation, _ = struct.unpack("<IIQ", header)
        lease = ring.acquire((slot, generation), worker=reader_id)
        try:
            data = lease.read()
        finally:
            lease.release()
        digest, body = data[:32], data[32:]
        (index,) = struct.unpack("<I", body[:4])
        assert hashlib.sha256(body).digest() == digest, "frame torn"
        assert index < FRAMES
        key_sock.sendall(b"\x01")


def test_writer_four_readers_2000_frames_zero_tearing():
    to_writer, writer_end = socket.socketpair()
    reader_socks = [socket.socketpair() for _ in range(READERS)]
    fd_socks = [socket.socketpair() for _ in range(READERS)]
    set_timeout(to_writer, writer_end, *[s for pair in reader_socks + fd_socks for s in pair])
    writer = ctx.Process(
        target=writer_process,
        args=(writer_end, [w for w, _ in reader_socks]),
    )
    readers = [
        ctx.Process(target=reader_process, args=(fd_socks[i][1], reader_end, WORKER_BASE + i))
        for i, (_, reader_end) in enumerate(reader_socks)
    ]
    procs = [writer, *readers]
    try:
        for proc in procs:
            proc.start()
        (fd,) = socket.recv_fds(to_writer, 1, 1)[1]
        assert fd > 0
        for parent_end, _ in fd_socks:
            socket.send_fds(parent_end, [b"fd"], [fd])
        writer.join(timeout=120)
        for proc in readers:
            proc.join(timeout=60)
        hung = [p.name for p in procs if p.is_alive()]
        assert not hung, f"processes hung: {hung}"
        assert writer.exitcode == 0, "writer failed"
        for i, proc in enumerate(readers):
            assert proc.exitcode == 0, f"reader {i} failed"
    finally:
        for proc in procs:
            if proc.is_alive():
                proc.terminate()
        for proc in procs:
            proc.join(timeout=10)


def killed_holder_process(fd_int, key):
    ring = shm.ShmRing.attach_fd(fd_int)
    lease = ring.acquire(key, worker=9)
    assert lease.read() is not None
    os.kill(os.getpid(), signal.SIGKILL)


def test_sigkill_worker_recovery():
    ring = shm.ShmRing.create(1, PAGE)
    key = ring.publish(b"victim-frame", epoch=1, now_ms=0, ttl_ms=10**9)
    child = ctx.Process(target=killed_holder_process, args=(ring.fileno(), key))
    try:
        child.start()
        child.join(timeout=30)
        assert child.exitcode == -signal.SIGKILL, f"child exitcode {child.exitcode}"
        # Before reclaim the orphan bit blocks every free path (slot not expired).
        with pytest.raises(shm.SlotBusy):
            ring.publish(b"blocked", epoch=1, now_ms=1, ttl_ms=10**9)
        ring.reclaim_dead_worker(9)
        # Orphan lease bit cleared: the writer can reclaim the slot immediately.
        next_key = ring.publish(b"after-kill", epoch=1, now_ms=1, ttl_ms=10**9)
        # Old generation reads fail instead of returning torn data.
        with pytest.raises(shm.LeaseExpired):
            ring.acquire(key, worker=3)
        lease = ring.acquire(next_key, worker=3)
        assert lease.read() == b"after-kill"
    finally:
        if child.is_alive():
            child.terminate()
        child.join(timeout=10)
