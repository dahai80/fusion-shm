// Package shm binds the fusion-shm C ABI for cgo consumers.
package shm

// #cgo CFLAGS: -I${SRCDIR}/../../include
// #cgo LDFLAGS: -L${SRCDIR}/../../target/release -lfusion_shm
// #include <stdint.h>
// #include <stdlib.h>
// #include "fusion_shm.h"
import "C"

import (
	"math"
	"unsafe"
)

// Ring is an attached FSHM0001 shared-memory ring.
type Ring struct {
	ptr unsafe.Pointer
}

// Result codes mirrored from fusion_shm.h.
const (
	Ok       = C.FSHM_OK
	Invalid  = C.FSHM_INVALID
	Busy     = C.FSHM_BUSY
	Expired  = C.FSHM_EXPIRED
	IoError  = C.FSHM_IO
	pageSize = 16384
)

// Create makes a new anonymous ring with the given slot count and stride.
func Create(slots, stride int) (*Ring, error) {
	if stride > pageSize*512 {
		return nil, errCode(Invalid)
	}
	ptr := C.fshm_ring_create(C.uint32_t(slots), C.uint32_t(stride))
	if ptr == nil {
		return nil, errCode(IoError)
	}
	return &Ring{ptr: ptr}, nil
}

// Attach binds to an fd received over a Unix socket (SCM_RIGHTS).
func Attach(fd int) (*Ring, error) {
	ptr := C.fshm_ring_attach(C.int(fd))
	if ptr == nil {
		return nil, errCode(IoError)
	}
	return &Ring{ptr: ptr}, nil
}

// Free unmaps the ring. The kernel reclaims the object when the last fd closes.
func (r *Ring) Free() {
	if r.ptr != nil {
		C.fshm_ring_free(r.ptr)
		r.ptr = nil
	}
}

// Fd exposes the underlying descriptor for further distribution.
func (r *Ring) Fd() (int, error) {
	if r == nil || r.ptr == nil {
		return -1, Code(Invalid)
	}
	return int(C.fshm_ring_fd(r.ptr)), nil
}

// Publish copies data into a free slot and returns its (slot, generation) key.
func (r *Ring) Publish(data []byte, epoch, nowMs, ttlMs uint64) (uint32, uint64, error) {
	if r == nil || r.ptr == nil {
		return 0, 0, Code(Invalid)
	}
	if uint64(len(data)) > math.MaxUint32 {
		return 0, 0, Code(Invalid)
	}
	var slot C.uint32_t
	var generation C.uint64_t
	var src unsafe.Pointer
	if len(data) > 0 {
		src = unsafe.Pointer(&data[0])
	}
	rc := C.fshm_publish(r.ptr, (*C.uint8_t)(src), C.uint32_t(len(data)),
		C.uint64_t(epoch), C.uint64_t(nowMs), C.uint64_t(ttlMs), &slot, &generation)
	if rc != Ok {
		return 0, 0, errCode(rc)
	}
	return uint32(slot), uint64(generation), nil
}

// Acquire sets this worker's lease bit on the slot.
func (r *Ring) Acquire(slot uint32, generation uint64, worker uint32) error {
	if r == nil || r.ptr == nil {
		return Code(Invalid)
	}
	return errCode(C.fshm_acquire(r.ptr, C.uint32_t(slot), C.uint64_t(generation), C.uint32_t(worker)))
}

// Read copies the slot payload into buf under a pin. Lease bits are untouched.
func (r *Ring) Read(slot uint32, generation uint64, buf []byte) (int, error) {
	if r == nil || r.ptr == nil {
		return 0, Code(Invalid)
	}
	var n C.uint32_t
	var dst unsafe.Pointer
	if len(buf) > 0 {
		dst = unsafe.Pointer(&buf[0])
	}
	rc := C.fshm_read(r.ptr, C.uint32_t(slot), C.uint64_t(generation),
		(*C.uint8_t)(dst), C.uint32_t(len(buf)), &n)
	if rc != Ok {
		return 0, errCode(rc)
	}
	return int(n), nil
}

// Release clears this worker's lease bit. False means the generation moved on.
func (r *Ring) Release(slot uint32, generation uint64, worker uint32) bool {
	if r == nil || r.ptr == nil {
		return false
	}
	return C.fshm_release(r.ptr, C.uint32_t(slot), C.uint64_t(generation), C.uint32_t(worker)) == 1
}

// AdvanceEpoch moves the active epoch forward (monotonic).
func (r *Ring) AdvanceEpoch(epoch uint64) {
	if r == nil || r.ptr == nil {
		return
	}
	C.fshm_advance_epoch(r.ptr, C.uint64_t(epoch))
}

// ReclaimDeadWorker clears every lease bit held by a dead worker.
func (r *Ring) ReclaimDeadWorker(worker uint32) {
	if r == nil || r.ptr == nil {
		return
	}
	C.fshm_reclaim_dead_worker(r.ptr, C.uint32_t(worker))
}

type Code int

func (c Code) Error() string {
	switch c {
	case Ok:
		return "ok"
	case Invalid:
		return "invalid argument or layout"
	case Busy:
		return "no free slot or lease already held"
	case Expired:
		return "lease or epoch expired"
	default:
		return "shared memory syscall failed"
	}
}

func errCode(rc C.int) error {
	if rc == Ok {
		return nil
	}
	return Code(rc)
}
