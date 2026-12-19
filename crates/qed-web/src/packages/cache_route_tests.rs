use super::*;

fn manifest_url(f: &Fixture) -> String {
    format!("{}/objects/manifest", f.base)
}
fn archive_url(f: &Fixture) -> String {
    format!(
        "{}/objects/archive?input_hash=fedcba9876543210&lake_hash={LAKE}",
        f.base
    )
}
async fn wait_resolves(f: &Fixture, n: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while f.resolves.load(Ordering::SeqCst) < n {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
fn spawn_get(
    f: &Fixture,
    path: String,
) -> tokio::task::JoinHandle<(StatusCode, axum::http::HeaderMap, Vec<u8>)> {
    let router = f.router.clone();
    tokio::spawn(async move { get(&router, &path).await })
}

#[tokio::test]
async fn repeated_immutable_reads_use_one_provider_read_and_reauthorize_each_request() {
    let f = fixture();
    f.port.delay_ms.store(10, Ordering::SeqCst);
    let path = manifest_url(&f);
    let began = std::time::Instant::now();
    for _ in 0..12 {
        let (status, headers, raw) = get(&f.router, &path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["x-qed-sha256"], qed_core::sha256_hex(&f.manifest));
        assert_eq!(raw, f.manifest);
    }
    eprintln!(
        "12 exact fixture reads with 10ms simulated provider delay: {} provider reads, {:?}",
        f.port.reads.load(Ordering::SeqCst),
        began.elapsed()
    );
    assert_eq!(f.resolves.load(Ordering::SeqCst), 24);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
    let mut metrics = String::new();
    f.state
        .registry_packages
        .as_ref()
        .unwrap()
        .render_cache_metrics(&mut metrics);
    assert!(metrics.contains("qed_registry_byte_reads_total{treatment=\"hit\"} 11\n"));
    assert!(metrics.contains("qed_registry_byte_reads_total{treatment=\"load\"} 1\n"));
    assert!(metrics.contains("qed_registry_byte_reads_total{treatment=\"bypass\"} 0\n"));
    assert!(metrics.contains("qed_registry_byte_cache_entries 1\n"));
    assert!(metrics.contains(&format!(
        "qed_registry_byte_cache_resident_bytes {}\n",
        f.manifest.len()
    )));
    assert!(metrics.contains("qed_registry_byte_cache_flight_keys 0\n"));
    assert!(!metrics.contains(&qed_core::sha256_hex(&f.manifest)));
}

#[tokio::test]
async fn warm_read_cannot_bypass_before_or_after_authorization() {
    let f = fixture();
    let path = manifest_url(&f);
    assert_eq!(get(&f.router, &path).await.0, StatusCode::OK);
    f.port.enabled.store(false, Ordering::SeqCst);
    assert_eq!(get(&f.router, &path).await.0, StatusCode::NOT_FOUND);
    f.port.enabled.store(true, Ordering::SeqCst);
    // The first authorization of this request succeeds; its last one revokes.
    f.deny_at
        .store(f.resolves.load(Ordering::SeqCst) + 2, Ordering::SeqCst);
    let (status, _, raw) = get(&f.router, &path).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(raw, f.manifest);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn different_exact_versions_or_allocations_are_read_again() {
    let f = fixture();
    let path = manifest_url(&f);
    assert_eq!(get(&f.router, &path).await.0, StatusCode::OK);
    let first = f.selections.lock().unwrap()["manifest"].clone();
    let changed_version = Version::new(
        first.store_id().clone(),
        first.key().clone(),
        "new-version".into(),
    )
    .unwrap();
    f.selections
        .lock()
        .unwrap()
        .insert("manifest".into(), changed_version.clone());
    assert_eq!(get(&f.router, &path).await.2, f.manifest);
    let changed_allocation = Version::new(
        first.store_id().clone(),
        AllocationKey::new(
            Scope::Public,
            Uuid::new_v4(),
            first.key().artifact().clone(),
        )
        .unwrap(),
        changed_version.version_id().into(),
    )
    .unwrap();
    f.selections
        .lock()
        .unwrap()
        .insert("manifest".into(), changed_allocation);
    assert_eq!(get(&f.router, &path).await.2, f.manifest);
    assert_eq!(get(&f.router, &path).await.2, f.manifest);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn same_key_requests_share_one_read_and_both_obey_revocation() {
    for revoked in [false, true] {
        let f = fixture();
        let gate = ReadGate::new();
        *f.port.gate.lock().unwrap() = Some(gate.clone());
        let first = spawn_get(&f, manifest_url(&f));
        gate.wait_started().await;
        let second = spawn_get(&f, manifest_url(&f));
        wait_resolves(&f, 2).await;
        if revoked {
            f.port.enabled.store(false, Ordering::SeqCst);
        }
        // Two permits keep this test from hanging if coalescing regresses.
        gate.release.add_permits(2);
        let (first, second) = tokio::time::timeout(Duration::from_secs(2), async {
            (first.await.unwrap(), second.await.unwrap())
        })
        .await
        .unwrap();
        let expected = if revoked {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::OK
        };
        assert_eq!(first.0, expected);
        assert_eq!(second.0, expected);
        if revoked {
            assert_ne!(first.2, f.manifest);
            assert_ne!(second.2, f.manifest);
        } else {
            assert_eq!(first.2, f.manifest);
            assert_eq!(second.2, f.manifest);
        }
        assert_eq!(f.resolves.load(Ordering::SeqCst), 4);
        assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn cancelled_read_leader_releases_flight_and_waiter_can_finish() {
    let f = fixture();
    let gate = ReadGate::new();
    *f.port.gate.lock().unwrap() = Some(gate.clone());
    let first = spawn_get(&f, manifest_url(&f));
    gate.wait_started().await;
    let second = spawn_get(&f, manifest_url(&f));
    wait_resolves(&f, 2).await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    gate.wait_started().await;
    gate.release.add_permits(1);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), second)
            .await
            .unwrap()
            .unwrap()
            .2,
        f.manifest
    );
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 2);
    *f.port.gate.lock().unwrap() = None;
    assert_eq!(get(&f.router, &manifest_url(&f)).await.2, f.manifest);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn oversized_valid_object_bypasses_cache_and_retains_exact_bytes() {
    let f = fixture_with_archive(vec![0x7b; (1 << 20) + 1]);
    for _ in 0..2 {
        let (status, headers, raw) = get(&f.router, &archive_url(&f)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(raw, f.archive);
    }
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cancelled_waiter_does_not_cancel_leader_or_retain_request_slot() {
    let f = fixture();
    let gate = ReadGate::new();
    *f.port.gate.lock().unwrap() = Some(gate.clone());
    let first = spawn_get(&f, manifest_url(&f));
    gate.wait_started().await;
    let second = spawn_get(&f, manifest_url(&f));
    wait_resolves(&f, 2).await;
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    gate.release.add_permits(1);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .unwrap()
            .unwrap()
            .2,
        f.manifest
    );
    *f.port.gate.lock().unwrap() = None;
    assert_eq!(get(&f.router, &manifest_url(&f)).await.2, f.manifest);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.state
            .registry_packages
            .as_ref()
            .unwrap()
            .slots
            .available_permits(),
        2
    );
}

#[tokio::test]
async fn changed_exact_selection_during_flight_refuses_both_old_reads() {
    let f = fixture();
    let gate = ReadGate::new();
    *f.port.gate.lock().unwrap() = Some(gate.clone());
    let first = spawn_get(&f, manifest_url(&f));
    gate.wait_started().await;
    let second = spawn_get(&f, manifest_url(&f));
    wait_resolves(&f, 2).await;
    let old = f.selections.lock().unwrap()["manifest"].clone();
    let new = Version::new(
        old.store_id().clone(),
        old.key().clone(),
        "new-version".into(),
    )
    .unwrap();
    f.selections.lock().unwrap().insert("manifest".into(), new);
    gate.release.add_permits(2);
    for job in [first, second] {
        let (status, _, raw) = tokio::time::timeout(Duration::from_secs(2), job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_ne!(raw, f.manifest);
    }
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
    *f.port.gate.lock().unwrap() = None;
    assert_eq!(get(&f.router, &manifest_url(&f)).await.2, f.manifest);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn warm_bodies_hold_download_slots_until_dropped() {
    let f = fixture();
    let path = manifest_url(&f);
    assert_eq!(get(&f.router, &path).await.0, StatusCode::OK);
    let request = || {
        Request::builder()
            .uri(&path)
            .header("host", "qedsquare.com")
            .body(Body::empty())
            .unwrap()
    };
    let held_one = f.router.clone().oneshot(request()).await.unwrap();
    let held_two = f.router.clone().oneshot(request()).await.unwrap();
    assert_eq!(held_one.status(), StatusCode::OK);
    assert_eq!(held_two.status(), StatusCode::OK);
    assert_eq!(
        get(&f.router, &path).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(held_one);
    assert_eq!(get(&f.router, &path).await.2, f.manifest);
    drop(held_two);
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stock_lake_revisions_and_archives_reuse_checked_bytes() {
    let f = fixture();
    let revision = format!("{}/lake/revisions/base/{REV}.jsonl", f.base);
    let archive = format!("{}/lake/artifacts/base/{LAKE}.art", f.base);
    for _ in 0..5 {
        let (status, headers, body) = get(&f.router, &revision).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, f.map);
        let (status, headers, body) = get(&f.router, &archive).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, f.archive);
    }
    // One manifest identity, one mapping and one archive from the provider.
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 3);
    assert_eq!(f.resolves.load(Ordering::SeqCst), 22);
    f.port.enabled.store(false, Ordering::SeqCst);
    for path in [&revision, &archive] {
        assert_eq!(get(&f.router, path).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 3);
}
