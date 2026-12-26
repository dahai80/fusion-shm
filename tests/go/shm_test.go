package shm

import (
	"bytes"
	"testing"
)

func mustRing(t *testing.T, slots int) *Ring {
	t.Helper()
	ring, err := Create(slots, pageSize)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	t.Cleanup(ring.Free)
	return ring
}

func TestPublishReadRoundtrip(t *testing.T) {
	ring := mustRing(t, 1)
	payload := bytes.Repeat([]byte{0xA5}, 4096)
	slot, gen, err := ring.Publish(payload, 1, 0, 10000)
	if err != nil {
		t.Fatalf("publish: %v", err)
	}
	if err := ring.Acquire(slot, gen, 3); err != nil {
		t.Fatalf("acquire: %v", err)
	}
	buf := make([]byte, len(payload))
	n, err := ring.Read(slot, gen, buf)
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	if !bytes.Equal(buf[:n], payload) {
		t.Fatal("read payload mismatch")
	}
	if !ring.Release(slot, gen, 3) {
		t.Fatal("release returned false")
	}
	if ring.Release(slot, gen, 3) {
		t.Fatal("double release returned true")
	}
}

func TestDuplicateLeaseRejected(t *testing.T) {
	ring := mustRing(t, 1)
	slot, gen, err := ring.Publish([]byte("frame"), 1, 0, 10000)
	if err != nil {
		t.Fatalf("publish: %v", err)
	}
	if err := ring.Acquire(slot, gen, 2); err != nil {
		t.Fatalf("first acquire: %v", err)
	}
	if err := ring.Acquire(slot, gen, 2); err != Code(Busy) {
		t.Fatalf("duplicate acquire: %v", err)
	}
}

func TestTtlForceReclaimExposesStaleLease(t *testing.T) {
	ring := mustRing(t, 1)
	slot, gen, err := ring.Publish([]byte("old"), 1, 0, 5)
	if err != nil {
		t.Fatalf("publish old: %v", err)
	}
	if err := ring.Acquire(slot, gen, 1); err != nil {
		t.Fatalf("acquire old: %v", err)
	}
	newSlot, newGen, err := ring.Publish([]byte("new"), 1, 10, 5)
	if err != nil {
		t.Fatalf("publish new: %v", err)
	}
	if err := ring.Acquire(slot, gen, 1); err != Code(Expired) {
		t.Fatalf("stale acquire: %v", err)
	}
	buf := make([]byte, 8)
	n, err := ring.Read(newSlot, newGen, buf)
	if err != nil || string(buf[:n]) != "new" {
		t.Fatalf("read new: n=%d err=%v", n, err)
	}
}

func TestEpochStalePublishRejected(t *testing.T) {
	ring := mustRing(t, 1)
	ring.AdvanceEpoch(3)
	_, _, err := ring.Publish([]byte("late"), 2, 0, 10000)
	if err != Code(Expired) {
		t.Fatalf("stale publish: %v", err)
	}
}

func TestReclaimClearsLease(t *testing.T) {
	ring := mustRing(t, 1)
	slot, gen, err := ring.Publish([]byte("frame"), 1, 0, 10000)
	if err != nil {
		t.Fatalf("publish: %v", err)
	}
	if err := ring.Acquire(slot, gen, 6); err != nil {
		t.Fatalf("acquire: %v", err)
	}
	ring.ReclaimDeadWorker(6)
	if err := ring.Acquire(slot, gen, 7); err != nil {
		t.Fatalf("acquire after reclaim: %v", err)
	}
}
