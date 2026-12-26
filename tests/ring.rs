use fusion_shm::{Error, Key, PAGE, Ring};
use std::os::fd::AsRawFd;

fn init_log() {
    let _ = env_logger::builder().is_test(true).try_init();
}

#[test]
fn bounds_and_shared_attachment() {
    init_log();
    assert!(Ring::create(0, PAGE).is_err());
    assert!(Ring::create(2, PAGE - 1).is_err());
    let ring = Ring::create(2, PAGE).unwrap();
    let peer = unsafe { Ring::attach(ring.fd()) }.unwrap();
    assert!(ring.publish(&vec![0; PAGE + 1], 1, 0, 5).is_err());
    let key = ring.publish(b"frame", 1, 0, 5).unwrap();
    assert!(peer.acquire(key, 32).is_err());
    let lease = peer.acquire(key, 31).unwrap();
    assert!(peer.acquire(key, 31).is_err());
    assert_eq!(lease.with_bytes(|b| b.to_vec()).unwrap(), b"frame");
    assert!(lease.release());
}

#[test]
fn ttl_never_overwrites_live_borrow_or_clears_next_generation() {
    let ring = Ring::create(1, PAGE).unwrap();
    let key = ring.publish(b"old", 1, 0, 5).unwrap();
    let lease = ring.acquire(key, 0).unwrap();
    assert!(matches!(ring.publish(b"early", 1, 4, 5), Err(Error::Busy)));
    lease
        .with_bytes(|b| {
            assert!(matches!(ring.publish(b"in use", 1, 6, 5), Err(Error::Busy)));
            assert_eq!(b, b"old");
        })
        .unwrap();
    let next = ring.publish(b"new", 1, 6, 5).unwrap();
    let current = ring.acquire(next, 0).unwrap();
    assert!(matches!(lease.with_bytes(|_| ()), Err(Error::Expired)));
    assert!(!lease.release());
    assert!(ring.acquire(key, 1).is_err());
    assert!(matches!(ring.publish(b"early", 1, 7, 5), Err(Error::Busy)));
    drop(current);
    ring.publish(b"released", 1, 7, 5).unwrap();
}

#[test]
fn prefer_stale_epoch_over_current_cursor() {
    let ring = Ring::create(2, PAGE).unwrap();
    let current = ring.publish(b"current", 3, 0, 5).unwrap();
    let stale = ring.publish(b"old", 2, 0, 5).unwrap();
    ring.advance_epoch(3);
    ring.advance_epoch(1);
    assert_eq!(ring.publish(b"next", 3, 1, 5).unwrap().slot, stale.slot);
    assert!(ring.acquire(current, 4).is_ok());
    assert!(matches!(
        ring.publish(b"late", 2, 1, 5),
        Err(Error::Expired)
    ));
}

#[test]
fn rejects_out_of_range_slot_indices() {
    let ring = Ring::create(2, PAGE).unwrap();
    let key = ring.publish(b"frame", 1, 0, 5).unwrap();
    assert!(
        ring.acquire(
            Key {
                slot: 2,
                generation: key.generation
            },
            0
        )
        .is_err()
    );
    assert!(
        ring.acquire(
            Key {
                slot: usize::MAX,
                generation: key.generation
            },
            0
        )
        .is_err()
    );
    assert!(
        ring.borrow_bytes(usize::MAX, key.generation, |_| ())
            .is_err()
    );
    assert!(ring.pin(usize::MAX, key.generation).is_err());
}

#[test]
fn attach_rejects_small_regular_file() {
    init_log();
    let path = std::env::temp_dir().join(format!("fshm_attach_test_{}", std::process::id()));
    std::fs::write(&path, b"tiny").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let ring = unsafe { Ring::attach(file.as_raw_fd()) };
    assert!(matches!(ring, Err(Error::Invalid)));
    drop(file);
    std::fs::remove_file(&path).unwrap();
}
