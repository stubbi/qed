use super::*;
use qed_core::package::artifacts::{ArtifactDigest, StoreId, Version, allocated::AllocationKey};
use uuid::Uuid;

fn key(bytes: &[u8]) -> AllocationVersion {
    Version::new(
        StoreId::new("e".repeat(64)).unwrap(),
        AllocationKey::new(
            Scope::Public,
            Uuid::new_v4(),
            ArtifactDigest::new(qed_core::sha256_hex(bytes), bytes.len() as u64).unwrap(),
        )
        .unwrap(),
        "exact".into(),
    )
    .unwrap()
}

#[test]
fn ttl_is_monotonic_and_access_does_not_renew_it() {
    let cache = ByteCache::default();
    let bytes = Bytes::from_static(b"immutable");
    let key = key(&bytes);
    let start = Instant::now();
    cache.insert(&key, bytes.clone(), start).unwrap();
    assert_eq!(
        cache.hit(&key, start + Duration::from_secs(59)).unwrap(),
        Some(bytes)
    );
    assert!(
        cache
            .hit(&key, start + Duration::from_secs(60))
            .unwrap()
            .is_none()
    );
    assert_eq!(cache.resident(), (0, 0));
}

#[test]
fn resident_payload_and_count_bounds_evict_lru_even_with_held_bytes() {
    let cache = ByteCache::default();
    let bytes = Bytes::from(vec![7; 1 << 20]);
    let now = Instant::now();
    let keys: Vec<_> = (0..9).map(|_| key(&bytes)).collect();
    for k in &keys[..8] {
        cache.insert(k, bytes.clone(), now).unwrap();
    }
    let held = cache.hit(&keys[0], now).unwrap().unwrap();
    for k in &keys[1..8] {
        cache.hit(k, now).unwrap().unwrap();
    }
    cache.insert(&keys[8], bytes.clone(), now).unwrap();
    assert_eq!(cache.resident(), (8, 8 << 20));
    assert!(cache.hit(&keys[0], now).unwrap().is_none());
    assert_eq!(held.len(), 1 << 20);
    assert_eq!(held, bytes);
    assert_eq!(cache.hit(&keys[1], now).unwrap(), Some(bytes));

    // Zero-length verified artifacts cannot defeat the entry count bound.
    let cache = ByteCache::default();
    let empty = Bytes::new();
    let keys: Vec<_> = (0..129).map(|_| key(&empty)).collect();
    for k in &keys[..128] {
        cache.insert(k, empty.clone(), now).unwrap();
    }
    cache.hit(&keys[0], now).unwrap().unwrap();
    cache.insert(&keys[128], empty.clone(), now).unwrap();
    assert_eq!(cache.resident(), (128, 0));
    assert!(cache.hit(&keys[1], now).unwrap().is_none());
    assert_eq!(cache.hit(&keys[0], now).unwrap(), Some(empty));
}

#[test]
fn corrupt_scope_wrong_length_and_oversized_bytes_are_not_retained() {
    let cache = ByteCache::default();
    let now = Instant::now();
    let bytes = Bytes::from_static(b"abc");
    let k = key(&bytes);
    assert_eq!(
        cache.insert(&k, Bytes::from_static(b"xyz"), now),
        Err(ArtifactError::DigestMismatch)
    );
    assert_eq!(
        cache.insert(&k, Bytes::from_static(b"ab"), now),
        Err(ArtifactError::LengthMismatch)
    );
    let owner = Version::new(
        k.store_id().clone(),
        AllocationKey::new(
            Scope::Owner {
                owner_id: Uuid::new_v4(),
            },
            Uuid::new_v4(),
            k.key().artifact().clone(),
        )
        .unwrap(),
        "exact".into(),
    )
    .unwrap();
    assert_eq!(
        cache.insert(&owner, bytes, now),
        Err(ArtifactError::RecordMismatch)
    );
    let oversized = Bytes::from(vec![0; (1 << 20) + 1]);
    assert_eq!(
        cache.insert(&key(&oversized), oversized, now),
        Err(ArtifactError::TransportLimit)
    );
    assert_eq!(cache.resident(), (0, 0));
}

#[test]
fn flights_are_bounded_and_dead_keys_are_reclaimed() {
    let cache = ByteCache::default();
    let keys: Vec<_> = (0..9).map(|_| key(b"a")).collect();
    let mut held = Vec::new();
    for k in &keys[..8] {
        held.push(cache.flight(k).unwrap());
    }
    assert!(Arc::ptr_eq(&held[0], &cache.flight(&keys[0]).unwrap()));
    assert!(cache.flight(&keys[8]).is_err());
    held.pop();
    assert!(cache.flight(&keys[8]).is_ok());
}

#[test]
fn hit_rechecks_digest_and_discards_invalid_resident_bytes() {
    let cache = ByteCache::default();
    let now = Instant::now();
    let bytes = Bytes::from_static(b"abc");
    let k = key(&bytes);
    cache.insert(&k, bytes, now).unwrap();
    // Simulate a faulty cache implementation returning a different immutable
    // byte buffer. Production has no mutable access to these payloads.
    cache.state().unwrap().entries[0].bytes = Bytes::from_static(b"xyz");
    assert_eq!(cache.hit(&k, now), Err(ArtifactError::DigestMismatch));
    assert!(cache.hit(&k, now).unwrap().is_none());
    assert_eq!(cache.resident(), (0, 0));
}
