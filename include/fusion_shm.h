/* FSHM0001 C ABI for cgo consumers (fusion-gateway).
 *
 * Error codes: 0 = ok, 1 = invalid, 2 = busy, 3 = expired, 4 = io.
 * A handle is an opaque ring; every call is thread-safe.
 */
#ifndef FUSION_SHM_H
#define FUSION_SHM_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define FSHM_OK 0
#define FSHM_INVALID 1
#define FSHM_BUSY 2
#define FSHM_EXPIRED 3
#define FSHM_IO 4

uint32_t fshm_version(void);

/* Creates an anonymous ring (shm_open + unlink). Returns NULL on failure. */
void *fshm_ring_create(uint32_t slots, uint32_t stride);
/* Attaches to an fd received over a Unix socket. Returns NULL on failure. */
void *fshm_ring_attach(int fd);
void fshm_ring_free(void *ring);
int fshm_ring_fd(void *ring);

/* Publishes len bytes; stores the (slot, generation) key on success. */
int fshm_publish(void *ring, const uint8_t *data, uint32_t len,
                 uint64_t epoch, uint64_t now_ms, uint64_t ttl_ms,
                 uint32_t *out_slot, uint64_t *out_generation);

/* Lease protocol: acquire sets the worker bit, read copies the payload
 * out, release clears the bit. Expired leases fail with FSHM_EXPIRED. */
int fshm_acquire(void *ring, uint32_t slot, uint64_t generation, uint32_t worker);
int fshm_read(void *ring, uint32_t slot, uint64_t generation,
              uint8_t *buf, uint32_t cap, uint32_t *out_len);
int fshm_release(void *ring, uint32_t slot, uint64_t generation, uint32_t worker);

void fshm_advance_epoch(void *ring, uint64_t epoch);
void fshm_reclaim_dead_worker(void *ring, uint32_t worker);

#ifdef __cplusplus
}
#endif

#endif /* FUSION_SHM_H */
