use async_trait::async_trait;
use futures::{StreamExt, stream};
use qed_core::package::Scope;
use qed_core::package::artifacts::allocated::{
    AllocationKey, AllocationPort, AllocationRecords, AllocationReservation, AllocationVersion,
    Allocations, SelectionKey, UploadReceipt, VerifiedCandidate, WritePermit, WriterFence,
    read_verified_bytes,
};

#[tokio::test]
async fn exact_read_delivery_never_returns_unverified_bytes() {
    let fake = Fake::default();
    let coordinator = fake.coordinator();
    let raw = b"public package artifact";
    let expected = digest(raw);
    let receipt = coordinator
        .begin_upload(Scope::Public, writer(1), expected.clone(), input(raw))
        .await
        .unwrap();
    let selected = coordinator.verify_and_select(&receipt).await.unwrap();
    let version = selected.version();
    let timeout = Duration::from_secs(5);
    assert_eq!(
        read_verified_bytes(&fake, version, 1024, timeout)
            .await
            .unwrap(),
        raw
    );
    assert_eq!(
        read_verified_bytes(&fake, version, 1, timeout)
            .await
            .unwrap_err(),
        ArtifactError::TransportLimit
    );
    fake.inner.lock().unwrap().corrupt_read = true;
    assert_eq!(
        read_verified_bytes(&fake, version, 1024, timeout)
            .await
            .unwrap_err(),
        ArtifactError::DigestMismatch
    );
    fake.inner.lock().unwrap().corrupt_read = false;
    fake.inner.lock().unwrap().wrong_read_version = true;
    assert_eq!(
        read_verified_bytes(&fake, version, 1024, timeout)
            .await
            .unwrap_err(),
        ArtifactError::VersionMismatch
    );
}
use qed_core::package::artifacts::{
    ArtifactDigest, ArtifactError, ArtifactResult, ArtifactStream, ExactRead, StoreId, Version,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Barrier;
use uuid::Uuid;

fn digest(bytes: &[u8]) -> ArtifactDigest {
    ArtifactDigest::new(qed_core::sha256_hex(bytes), bytes.len() as u64).unwrap()
}
fn input(bytes: &[u8]) -> ArtifactStream {
    Box::pin(stream::iter(
        bytes.chunks(3).map(|c| Ok(c.to_vec())).collect::<Vec<_>>(),
    ))
}
fn writer(id: u128) -> WriterFence {
    WriterFence::new(Uuid::from_u128(id), 1).unwrap()
}

struct Fake {
    store: StoreId,
    inner: Mutex<State>,
}
#[derive(Default)]
struct State {
    allocations: HashMap<Uuid, AllocationReservation>,
    receipts: HashMap<Uuid, AllocationVersion>,
    objects: HashMap<String, Vec<(AllocationVersion, Vec<u8>)>>,
    selected: HashMap<(Scope, String), AllocationVersion>,
    fences: HashMap<Uuid, u64>,
    writes: usize,
    readbacks: Vec<AllocationVersion>,
    ambiguous_write: bool,
    unversioned_write: bool,
    fail_write: bool,
    skip_input: bool,
    wrong_reservation: bool,
    wrong_write_key: bool,
    wrong_read_version: bool,
    corrupt_read: bool,
    truncate_read: bool,
    pending_read: bool,
    fail_receipt: bool,
    fail_selection: bool,
    ambiguous_selection: bool,
    wrong_selection: Option<AllocationVersion>,
    selection_barrier: Option<Arc<Barrier>>,
}
impl Default for Fake {
    fn default() -> Self {
        let mut state = State::default();
        for id in [1, 2, 3] {
            state.fences.insert(Uuid::from_u128(id), 1);
        }
        Self {
            store: StoreId::new("a".repeat(64)).unwrap(),
            inner: Mutex::new(state),
        }
    }
}
impl Fake {
    fn coordinator(&self) -> Allocations<'_> {
        Allocations::new(self, self, Duration::from_secs(5)).unwrap()
    }
}
impl State {
    fn current(&self, writer: WriterFence) -> ArtifactResult<()> {
        if self.fences.get(&writer.run_id()) == Some(&writer.fence()) {
            Ok(())
        } else {
            Err(ArtifactError::FenceRejected)
        }
    }
    fn selector(key: &SelectionKey) -> (Scope, String) {
        (key.scope(), key.artifact().sha256().into())
    }
}

#[async_trait]
impl AllocationRecords for Fake {
    async fn reserve_dispatch(
        &self,
        request: &AllocationReservation,
    ) -> ArtifactResult<AllocationReservation> {
        let mut state = self.inner.lock().unwrap();
        state.current(request.writer())?;
        let id = request.key().generation();
        if state.allocations.contains_key(&id) {
            return Err(ArtifactError::ReusedAllocation);
        }
        state.allocations.insert(id, request.clone());
        if state.wrong_reservation {
            let wrong = AllocationKey::new(
                request.key().scope(),
                Uuid::new_v4(),
                request.key().artifact().clone(),
            )
            .unwrap();
            return Ok(AllocationReservation::new(
                request.store_id().clone(),
                wrong,
                request.writer(),
            ));
        }
        Ok(request.clone())
    }
    async fn retain_receipt(&self, receipt: &UploadReceipt) -> ArtifactResult<AllocationVersion> {
        let mut state = self.inner.lock().unwrap();
        state.current(receipt.reservation().writer())?;
        if state.fail_receipt {
            state.fail_receipt = false;
            return Err(ArtifactError::StoreFailure);
        }
        let id = receipt.reservation().key().generation();
        assert_eq!(state.allocations.get(&id), Some(receipt.reservation()));
        Ok(state
            .receipts
            .entry(id)
            .or_insert_with(|| receipt.version().clone())
            .clone())
    }
    async fn select(&self, checked: &VerifiedCandidate) -> ArtifactResult<AllocationVersion> {
        let barrier = self.inner.lock().unwrap().selection_barrier.clone();
        if let Some(b) = barrier {
            b.wait().await;
        }
        let mut state = self.inner.lock().unwrap();
        state.current(checked.reservation().writer())?;
        let id = checked.reservation().key().generation();
        assert_eq!(state.receipts.get(&id), Some(checked.version()));
        if state.fail_selection {
            state.fail_selection = false;
            return Err(ArtifactError::StoreFailure);
        }
        if let Some(v) = &state.wrong_selection {
            return Ok(v.clone());
        }
        let key = SelectionKey::new(
            checked.version().key().scope(),
            checked.version().key().artifact().clone(),
        )
        .unwrap();
        let v = state
            .selected
            .entry(State::selector(&key))
            .or_insert_with(|| checked.version().clone())
            .clone();
        if state.ambiguous_selection {
            state.ambiguous_selection = false;
            return Err(ArtifactError::StoreFailure);
        }
        Ok(v)
    }
    async fn selected(&self, key: &SelectionKey) -> ArtifactResult<Option<AllocationVersion>> {
        let state = self.inner.lock().unwrap();
        Ok(state
            .wrong_selection
            .clone()
            .or_else(|| state.selected.get(&State::selector(key)).cloned()))
    }
}

#[async_trait]
impl AllocationPort for Fake {
    fn store_id(&self) -> &StoreId {
        &self.store
    }
    async fn write_once(
        &self,
        permit: WritePermit,
        mut source: ArtifactStream,
    ) -> ArtifactResult<AllocationVersion> {
        let reservation = permit.reservation();
        let skip = {
            let mut state = self.inner.lock().unwrap();
            assert_eq!(
                state.allocations.get(&reservation.key().generation()),
                Some(reservation)
            );
            if state.fail_write {
                state.fail_write = false;
                return Err(ArtifactError::StoreFailure);
            }
            state.skip_input
        };
        let mut data = vec![];
        if !skip {
            while let Some(chunk) = source.next().await {
                data.extend(chunk?);
            }
        }
        let mut state = self.inner.lock().unwrap();
        let key = reservation.key();
        assert!(
            !state.objects.contains_key(&key.storage_path()),
            "allocation was used twice"
        );
        state.writes += 1;
        let version = Version::new(self.store.clone(), key.clone(), "immutable-v1".into()).unwrap();
        state
            .objects
            .insert(key.storage_path(), vec![(version.clone(), data)]);
        if state.ambiguous_write {
            state.ambiguous_write = false;
            return Err(ArtifactError::StoreFailure);
        }
        if state.unversioned_write {
            state.unversioned_write = false;
            return Version::new(self.store.clone(), key.clone(), "null".into());
        }
        if state.wrong_write_key {
            let key =
                AllocationKey::new(key.scope(), Uuid::new_v4(), key.artifact().clone()).unwrap();
            return Version::new(self.store.clone(), key, "other-v1".into());
        }
        Ok(version)
    }
    async fn read_exact(
        &self,
        version: &AllocationVersion,
    ) -> ArtifactResult<ExactRead<AllocationVersion>> {
        let mut state = self.inner.lock().unwrap();
        state.readbacks.push(version.clone());
        if state.pending_read {
            return Ok(ExactRead {
                version: version.clone(),
                chunks: Box::pin(stream::pending()),
            });
        }
        let (_, bytes) = state
            .objects
            .get(&version.key().storage_path())
            .and_then(|versions| versions.iter().find(|(v, _)| v == version))
            .ok_or(ArtifactError::StoreFailure)?;
        let mut bytes = bytes.clone();
        if state.corrupt_read {
            bytes[0] ^= 1;
        }
        if state.truncate_read {
            bytes.pop();
        }
        let returned = if state.wrong_read_version {
            Version::new(
                self.store.clone(),
                version.key().clone(),
                "different-version".into(),
            )
            .unwrap()
        } else {
            version.clone()
        };
        Ok(ExactRead {
            version: returned,
            chunks: input(&bytes),
        })
    }
}

#[test]
fn generation_scope_provider_and_writer_are_explicit_identities() {
    let a = digest(b"module");
    let generation = Uuid::from_u128(1);
    let p = AllocationKey::new(Scope::Public, generation, a.clone()).unwrap();
    let one = AllocationKey::new(
        Scope::Owner {
            owner_id: Uuid::from_u128(1),
        },
        generation,
        a.clone(),
    )
    .unwrap();
    let two = AllocationKey::new(
        Scope::Owner {
            owner_id: Uuid::from_u128(2),
        },
        generation,
        a.clone(),
    )
    .unwrap();
    assert_ne!(p.storage_path(), one.storage_path());
    assert_ne!(one.storage_path(), two.storage_path());
    assert!(p.storage_path().contains(&generation.to_string()));
    assert!(AllocationKey::new(Scope::Public, Uuid::nil(), a.clone()).is_err());
    assert!(
        SelectionKey::new(
            Scope::Owner {
                owner_id: Uuid::nil()
            },
            a
        )
        .is_err()
    );
    assert!(WriterFence::new(Uuid::nil(), 1).is_err());
    assert!(WriterFence::new(Uuid::from_u128(1), 0).is_err());
    assert!(StoreId::new("A".repeat(64)).is_err());
    assert!(ArtifactDigest::new("A".repeat(64), 1).is_err());
    assert!(ArtifactDigest::new("a".repeat(64), (1 << 30) + 1).is_err());
    let store = StoreId::new("a".repeat(64)).unwrap();
    for invalid in [
        "".into(),
        "null".into(),
        "bad\nversion".into(),
        "a".repeat(1025),
    ] {
        assert!(Version::new(store.clone(), p.clone(), invalid).is_err());
    }
    assert_eq!(
        p.storage_path(),
        format!("allocations/{generation}/{}", p.artifact().sha256())
    );
}

#[tokio::test]
async fn concurrent_duplicate_content_allocates_once_per_generation_and_selects_one_version() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    let (one, two) = tokio::join!(
        c.begin_upload(Scope::Public, writer(1), a.clone(), input(bytes)),
        c.begin_upload(Scope::Public, writer(2), a.clone(), input(bytes))
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(
        one.version().key().generation(),
        two.version().key().generation()
    );
    assert_ne!(
        one.version().key().storage_path(),
        two.version().key().storage_path()
    );
    fake.inner.lock().unwrap().selection_barrier = Some(Arc::new(Barrier::new(2)));
    let (left, right) = tokio::join!(c.verify_and_select(&one), c.verify_and_select(&two));
    fake.inner.lock().unwrap().selection_barrier = None;
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_eq!(left.version(), right.version());
    assert_eq!(
        c.lookup(Scope::Public, a).await.unwrap().unwrap().version(),
        left.version()
    );
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.writes, 2);
    assert_eq!(state.selected.len(), 1);
    assert_eq!(state.receipts.len(), 2);
    assert!(state.readbacks.iter().any(|v| v == one.version()));
    assert!(state.readbacks.iter().any(|v| v == two.version()));
}

#[tokio::test]
async fn ambiguous_or_unversioned_uploads_consume_keys_without_creating_a_selection() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    fake.inner.lock().unwrap().ambiguous_write = true;
    assert!(
        c.begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
            .await
            .is_err()
    );
    fake.inner.lock().unwrap().unversioned_write = true;
    assert!(
        c.begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
            .await
            .is_err()
    );
    assert_eq!(c.lookup(Scope::Public, a.clone()).await.unwrap(), None);
    let good = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    assert_eq!(
        c.verify_and_select(&good).await.unwrap().version(),
        good.version()
    );
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.allocations.len(), 3);
    assert_eq!(state.objects.len(), 3);
    assert_eq!(state.writes, 3);
    assert_eq!(state.receipts.len(), 1);
    assert_eq!(state.selected.len(), 1);
    assert!(state.readbacks.iter().all(|v| v == good.version()));
}

#[tokio::test]
async fn interrupted_receipt_readback_or_selection_resumes_only_the_exact_written_version() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    let written = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    fake.inner.lock().unwrap().fail_receipt = true;
    assert_eq!(
        c.verify_and_select(&written).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    fake.inner.lock().unwrap().wrong_read_version = true;
    assert_eq!(
        c.verify_and_select(&written).await.unwrap_err(),
        ArtifactError::VersionMismatch
    );
    fake.inner.lock().unwrap().wrong_read_version = false;
    fake.inner.lock().unwrap().fail_selection = true;
    assert_eq!(
        c.verify_and_select(&written).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(c.lookup(Scope::Public, a.clone()).await.unwrap(), None);
    fake.inner.lock().unwrap().ambiguous_selection = true;
    assert_eq!(
        c.verify_and_select(&written).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(
        c.verify_and_select(&written).await.unwrap().version(),
        written.version()
    );
    assert_eq!(
        c.lookup(Scope::Public, a).await.unwrap().unwrap().version(),
        written.version()
    );
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.writes, 1);
    assert_eq!(state.selected.len(), 1);
    assert!(state.readbacks.iter().all(|v| v == written.version()));
}

#[tokio::test]
async fn selection_is_scoped_and_other_owner_or_store_cannot_reuse_a_receipt() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    let one = Scope::Owner {
        owner_id: Uuid::from_u128(1),
    };
    let two = Scope::Owner {
        owner_id: Uuid::from_u128(2),
    };
    let r = c
        .begin_upload(one, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    c.verify_and_select(&r).await.unwrap();
    assert_eq!(c.lookup(two, a.clone()).await.unwrap(), None);
    assert_eq!(c.lookup(Scope::Public, a.clone()).await.unwrap(), None);
    let s = c
        .begin_upload(two, writer(2), a.clone(), input(bytes))
        .await
        .unwrap();
    c.verify_and_select(&s).await.unwrap();
    assert_ne!(
        r.version().key().generation(),
        s.version().key().generation()
    );
    assert_ne!(
        r.version().key().storage_path(),
        s.version().key().storage_path()
    );
    fake.inner.lock().unwrap().wrong_selection = Some(r.version().clone());
    assert_eq!(
        c.lookup(two, a).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    let other = Fake {
        store: StoreId::new("b".repeat(64)).unwrap(),
        ..Fake::default()
    };
    assert_eq!(
        other.coordinator().verify_and_select(&r).await.unwrap_err(),
        ArtifactError::VersionMismatch
    );
}

#[tokio::test]
async fn stale_writer_and_reused_allocation_are_never_permitted_to_write_or_select() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    let r = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    assert_eq!(
        fake.reserve_dispatch(r.reservation()).await.unwrap_err(),
        ArtifactError::ReusedAllocation
    );
    fake.inner
        .lock()
        .unwrap()
        .fences
        .insert(Uuid::from_u128(1), 2);
    assert_eq!(
        c.verify_and_select(&r).await.unwrap_err(),
        ArtifactError::FenceRejected
    );
    assert_eq!(
        c.begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
            .await
            .unwrap_err(),
        ArtifactError::FenceRejected
    );
    let next = WriterFence::new(Uuid::from_u128(1), 2).unwrap();
    let s = c
        .begin_upload(Scope::Public, next, a, input(bytes))
        .await
        .unwrap();
    assert_ne!(
        r.version().key().generation(),
        s.version().key().generation()
    );
    assert!(c.verify_and_select(&s).await.is_ok());
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.writes, 2);
    assert_eq!(state.selected.len(), 1);
}

#[tokio::test]
async fn readback_rejects_wrong_scope_length_hash_version_and_never_follows_latest() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"pure Lean module";
    let a = digest(bytes);
    let receipt = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    for edit in [
        |s: &mut State| s.corrupt_read = true,
        |s: &mut State| s.truncate_read = true,
        |s: &mut State| s.wrong_read_version = true,
    ] {
        edit(&mut fake.inner.lock().unwrap());
        assert!(c.verify_and_select(&receipt).await.is_err());
        let mut state = fake.inner.lock().unwrap();
        assert!(state.selected.is_empty());
        state.corrupt_read = false;
        state.truncate_read = false;
        state.wrong_read_version = false;
    }
    c.verify_and_select(&receipt).await.unwrap();
    // A later unrelated object-version sample in the fake provider must not replace the
    // previously selected exact reference.
    let later = Version::new(
        fake.store.clone(),
        receipt.version().key().clone(),
        "later-v2".into(),
    )
    .unwrap();
    fake.inner
        .lock()
        .unwrap()
        .objects
        .get_mut(&receipt.version().key().storage_path())
        .unwrap()
        .push((later, b"different".to_vec()));
    assert_eq!(
        c.lookup(Scope::Public, a.clone())
            .await
            .unwrap()
            .unwrap()
            .version(),
        receipt.version()
    );
    let wrong_length = ArtifactDigest::new(a.sha256().into(), a.bytes() + 1).unwrap();
    assert_eq!(
        c.lookup(Scope::Public, wrong_length).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    assert!(
        fake.inner
            .lock()
            .unwrap()
            .readbacks
            .iter()
            .all(|v| v == receipt.version())
    );
}

#[tokio::test]
async fn malformed_reservation_write_or_input_never_produces_eligible_selection() {
    let bytes = b"module";
    for edit in [
        |s: &mut State| s.wrong_reservation = true,
        |s: &mut State| s.wrong_write_key = true,
        |s: &mut State| s.skip_input = true,
        |s: &mut State| s.fail_write = true,
    ] {
        let fake = Fake::default();
        edit(&mut fake.inner.lock().unwrap());
        assert!(
            fake.coordinator()
                .begin_upload(Scope::Public, writer(1), digest(bytes), input(bytes))
                .await
                .is_err()
        );
        assert!(fake.inner.lock().unwrap().selected.is_empty());
    }
    let fake = Fake::default();
    let c = fake.coordinator();
    assert!(
        c.begin_upload(Scope::Public, writer(1), digest(bytes), input(b"wrong"))
            .await
            .is_err()
    );
    assert_eq!(fake.inner.lock().unwrap().allocations.len(), 1);
    assert!(fake.inner.lock().unwrap().selected.is_empty());
}

#[tokio::test]
async fn a_missing_selected_version_cannot_be_replaced_by_another_checked_allocation() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"ordinary module";
    let a = digest(bytes);
    let selected = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(bytes))
        .await
        .unwrap();
    c.verify_and_select(&selected).await.unwrap();
    let other = c
        .begin_upload(Scope::Public, writer(2), a.clone(), input(bytes))
        .await
        .unwrap();
    fake.inner
        .lock()
        .unwrap()
        .objects
        .remove(&selected.version().key().storage_path());
    assert_eq!(
        c.verify_and_select(&other).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(
        c.lookup(Scope::Public, a.clone()).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    let state = fake.inner.lock().unwrap();
    let key = SelectionKey::new(Scope::Public, a).unwrap();
    assert_eq!(
        state.selected.get(&State::selector(&key)),
        Some(selected.version())
    );
    assert_eq!(state.writes, 2);
}

#[tokio::test]
async fn a_timed_out_dispatched_write_never_reuses_its_generation() {
    let fake = Fake::default();
    let c = Allocations::new(&fake, &fake, Duration::from_millis(20)).unwrap();
    let a = digest(b"module");
    let source: ArtifactStream = Box::pin(stream::pending());
    assert!(matches!(
        c.begin_upload(Scope::Public, writer(1), a.clone(), source)
            .await,
        Err(ArtifactError::Timeout(_))
    ));
    let r = c
        .begin_upload(Scope::Public, writer(1), a, input(b"module"))
        .await
        .unwrap();
    c.verify_and_select(&r).await.unwrap();
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.allocations.len(), 2);
    assert_eq!(state.writes, 1);
    assert_eq!(state.receipts.len(), 1);
}

#[tokio::test]
async fn a_timed_out_exact_readback_retains_only_its_receipt_and_never_selects() {
    let fake = Fake::default();
    let c = Allocations::new(&fake, &fake, Duration::from_millis(20)).unwrap();
    let a = digest(b"module");
    let r = c
        .begin_upload(Scope::Public, writer(1), a.clone(), input(b"module"))
        .await
        .unwrap();
    fake.inner.lock().unwrap().pending_read = true;
    assert_eq!(
        c.verify_and_select(&r).await.unwrap_err(),
        ArtifactError::Timeout("verify exact allocation version")
    );
    {
        let state = fake.inner.lock().unwrap();
        assert!(state.selected.is_empty());
        assert_eq!(state.receipts.len(), 1);
        assert_eq!(state.writes, 1);
    }
    fake.inner.lock().unwrap().pending_read = false;
    assert_eq!(
        c.verify_and_select(&r).await.unwrap().version(),
        r.version()
    );
    fake.inner.lock().unwrap().pending_read = true;
    assert_eq!(
        c.lookup(Scope::Public, a).await.unwrap_err(),
        ArtifactError::Timeout("verify exact allocation version")
    );
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.selected.len(), 1);
    assert_eq!(state.writes, 1);
}
