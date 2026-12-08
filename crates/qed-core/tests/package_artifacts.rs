use async_trait::async_trait;
use futures::{StreamExt, stream};
use qed_core::package::Scope;
use qed_core::package::artifacts::{
    ArtifactDigest, ArtifactError, ArtifactPort, ArtifactRecords, ArtifactResult, ArtifactStream,
    Artifacts, CheckedStage, Create, ExactRead, FinalKey, FinalVersion, Publication, StageKey,
    StageVersion, StoreId, VerifiedArtifact, Version,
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

struct Fake {
    store: StoreId,
    inner: Mutex<State>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            store: StoreId::new("a".repeat(64)).unwrap(),
            inner: Mutex::new(State::default()),
        }
    }
}

// Disposable test shortcuts. Production callers must retain the exact receipts between
// begin and finish operations; the held coordinator provides no receipt-losing shortcut.
#[async_trait]
trait FixtureOps {
    async fn stage(
        &self,
        scope: Scope,
        generation: Uuid,
        expected: ArtifactDigest,
        input: ArtifactStream,
    ) -> ArtifactResult<CheckedStage>;
    async fn publish(&self, staged: &CheckedStage) -> ArtifactResult<VerifiedArtifact>;
}
#[async_trait]
impl FixtureOps for Artifacts<'_> {
    async fn stage(
        &self,
        scope: Scope,
        generation: Uuid,
        expected: ArtifactDigest,
        input: ArtifactStream,
    ) -> ArtifactResult<CheckedStage> {
        let receipt = self.begin_stage(scope, generation, expected, input).await?;
        self.finish_stage(&receipt).await
    }
    async fn publish(&self, staged: &CheckedStage) -> ArtifactResult<VerifiedArtifact> {
        match self.begin_publication(staged).await? {
            Publication::Created(receipt) => self.finish_publication(&receipt).await,
            Publication::Existing(artifact) => Ok(artifact),
        }
    }
}

#[derive(Default)]
struct State {
    stages: HashMap<String, (StageVersion, Vec<u8>)>,
    finals: HashMap<String, (FinalVersion, Vec<u8>)>,
    records: HashMap<String, FinalVersion>,
    fail_stage: bool,
    ambiguous_stage: bool,
    skip_input: bool,
    wrong_stage_key: bool,
    wrong_stage_read: bool,
    corrupt_stage: bool,
    truncate_stage: bool,
    wrong_final_key: bool,
    wrong_final_read: bool,
    corrupt_final: bool,
    truncate_final: bool,
    ambiguous_final: bool,
    fail_record: bool,
    wrong_record: Option<FinalVersion>,
    wrong_append: bool,
    creates: usize,
    create_barrier: Option<Arc<Barrier>>,
    final_reads: Vec<FinalVersion>,
}

impl Fake {
    fn coordinator(&self) -> Artifacts<'_> {
        Artifacts::new(self, self, Duration::from_secs(5)).unwrap()
    }
}

#[async_trait]
impl ArtifactPort for Fake {
    fn store_id(&self) -> &StoreId {
        &self.store
    }

    async fn create_stage_if_absent(
        &self,
        key: &StageKey,
        mut source: ArtifactStream,
    ) -> ArtifactResult<Create<StageVersion>> {
        let skip = {
            let mut state = self.inner.lock().unwrap();
            if state.fail_stage {
                state.fail_stage = false;
                return Err(ArtifactError::StoreFailure);
            }
            if state.stages.contains_key(&key.storage_path()) {
                return Ok(Create::AlreadyExists);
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
        if state.stages.contains_key(&key.storage_path()) {
            return Ok(Create::AlreadyExists);
        }
        let returned = if state.wrong_stage_key {
            StageKey::new(key.scope(), Uuid::from_u128(999), key.artifact().clone()).unwrap()
        } else {
            key.clone()
        };
        let version = Version::new(self.store.clone(), returned, "stage-exact-v1".into()).unwrap();
        state
            .stages
            .insert(key.storage_path(), (version.clone(), data));
        if state.ambiguous_stage {
            state.ambiguous_stage = false;
            return Err(ArtifactError::StoreFailure);
        }
        Ok(Create::Created(version))
    }

    async fn read_stage(&self, version: &StageVersion) -> ArtifactResult<ExactRead<StageVersion>> {
        let state = self.inner.lock().unwrap();
        let (actual, bytes) = state
            .stages
            .get(&version.key().storage_path())
            .ok_or(ArtifactError::StoreFailure)?;
        if actual != version {
            return Err(ArtifactError::StoreFailure);
        }
        let mut bytes = bytes.clone();
        if state.corrupt_stage {
            bytes[0] ^= 1;
        }
        if state.truncate_stage {
            bytes.pop();
        }
        let returned = if state.wrong_stage_read {
            Version::new(
                self.store.clone(),
                version.key().clone(),
                "other-stage-version".into(),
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

    async fn create_final_if_absent(
        &self,
        key: &FinalKey,
        from: &StageVersion,
    ) -> ArtifactResult<Create<FinalVersion>> {
        let barrier = self.inner.lock().unwrap().create_barrier.clone();
        if let Some(barrier) = barrier {
            barrier.wait().await;
        }
        let mut state = self.inner.lock().unwrap();
        if state.finals.contains_key(&key.storage_path()) {
            return Ok(Create::AlreadyExists);
        }
        let (actual, data) = state
            .stages
            .get(&from.key().storage_path())
            .ok_or(ArtifactError::StoreFailure)?;
        assert_eq!(actual, from);
        let bytes = data.clone();
        let returned = if state.wrong_final_key {
            FinalKey::new(
                Scope::Owner {
                    owner_id: Uuid::from_u128(100),
                },
                key.artifact().clone(),
            )
            .unwrap()
        } else {
            key.clone()
        };
        let version = Version::new(self.store.clone(), returned, "final-exact-v1".into()).unwrap();
        state
            .finals
            .insert(key.storage_path(), (version.clone(), bytes));
        state.creates += 1;
        if state.ambiguous_final {
            state.ambiguous_final = false;
            return Err(ArtifactError::StoreFailure);
        }
        Ok(Create::Created(version))
    }

    async fn read_final(&self, version: &FinalVersion) -> ArtifactResult<ExactRead<FinalVersion>> {
        let mut state = self.inner.lock().unwrap();
        state.final_reads.push(version.clone());
        let (actual, bytes) = state
            .finals
            .get(&version.key().storage_path())
            .ok_or(ArtifactError::StoreFailure)?;
        if actual != version {
            return Err(ArtifactError::StoreFailure);
        }
        let mut bytes = bytes.clone();
        if state.corrupt_final {
            bytes[0] ^= 1;
        }
        if state.truncate_final {
            bytes.pop();
        }
        let returned = if state.wrong_final_read {
            Version::new(
                self.store.clone(),
                version.key().clone(),
                "other-final-version".into(),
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

#[async_trait]
impl ArtifactRecords for Fake {
    async fn find(&self, key: &FinalKey) -> ArtifactResult<Option<FinalVersion>> {
        let state = self.inner.lock().unwrap();
        Ok(state
            .wrong_record
            .clone()
            .or_else(|| state.records.get(&key.storage_path()).cloned()))
    }

    async fn record(&self, verified: &VerifiedArtifact) -> ArtifactResult<FinalVersion> {
        let mut state = self.inner.lock().unwrap();
        if state.fail_record {
            state.fail_record = false;
            return Err(ArtifactError::StoreFailure);
        }
        let version = verified.version();
        if state.wrong_append {
            return Version::new(
                version.store_id().clone(),
                version.key().clone(),
                "other-recorded-version".into(),
            );
        }
        Ok(state
            .records
            .entry(version.key().storage_path())
            .or_insert_with(|| version.clone())
            .clone())
    }
}

#[test]
fn exact_refs_require_immutable_version_generation_and_valid_scope() {
    let a = digest(b"ordinary module");
    let key = StageKey::new(Scope::Public, Uuid::from_u128(1), a.clone()).unwrap();
    for version in ["", "null", "check\nidentity"] {
        assert!(
            Version::new(
                StoreId::new("a".repeat(64)).unwrap(),
                key.clone(),
                version.into()
            )
            .is_err()
        );
    }
    assert!(StageKey::new(Scope::Public, Uuid::nil(), a.clone()).is_err());
    assert!(
        FinalKey::new(
            Scope::Owner {
                owner_id: Uuid::nil()
            },
            a.clone()
        )
        .is_err()
    );
    assert!(ArtifactDigest::new("A".repeat(64), 1).is_err());
    assert!(ArtifactDigest::new("a".repeat(64), (1 << 30) + 1).is_err());
    let key = FinalKey::new(Scope::Public, a.clone()).unwrap();
    assert_eq!(
        key.storage_path(),
        format!("sha256/{}/{}", &a.sha256()[..2], a.sha256())
    );
}

#[tokio::test]
async fn stage_creation_and_final_publication_are_independently_verified_exact_reads() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"ordinary non-Mathlib module";
    let a = digest(bytes);
    let stage = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    assert_eq!(stage.version().version_id(), "stage-exact-v1");
    let final_record = c.publish(&stage).await.unwrap();
    assert_eq!(final_record.version().version_id(), "final-exact-v1");
    assert_eq!(final_record.version().key().artifact(), &a);
    assert_eq!(
        c.lookup(Scope::Public, a.clone())
            .await
            .unwrap()
            .unwrap()
            .version(),
        final_record.version()
    );
    assert_eq!(
        c.publish(&stage).await.unwrap().version(),
        final_record.version()
    );
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.creates, 1);
    assert_eq!(state.records.len(), 1);
    assert_eq!(state.final_reads.len(), 3); // initial seal, exact lookup, exact repeat
    assert!(
        state
            .final_reads
            .iter()
            .all(|r| r == final_record.version())
    );
}

#[tokio::test]
async fn interrupted_stage_is_retriable_only_with_exact_receipt_or_new_generation() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    fake.inner.lock().unwrap().fail_stage = true;
    assert_eq!(
        c.stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
            .await
            .unwrap_err(),
        ArtifactError::StoreFailure
    );
    let receipt = c
        .begin_stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    // Simulate stopping after provider replied, before verification.
    let stage = c.finish_stage(&receipt).await.unwrap();
    assert_eq!(stage.version().version_id(), "stage-exact-v1");
    assert_eq!(
        c.stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
            .await
            .unwrap_err(),
        ArtifactError::UnrecordedStageConflict
    );

    fake.inner.lock().unwrap().ambiguous_stage = true;
    assert_eq!(
        c.stage(Scope::Public, Uuid::from_u128(2), a.clone(), input(bytes))
            .await
            .unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(
        c.stage(Scope::Public, Uuid::from_u128(2), a.clone(), input(bytes))
            .await
            .unwrap_err(),
        ArtifactError::UnrecordedStageConflict
    );
    assert!(
        c.stage(Scope::Public, Uuid::from_u128(3), a, input(bytes))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn invalid_input_and_stage_readback_never_yield_a_checked_stage() {
    let bytes = b"module bytes";
    for edit in [
        |s: &mut State| s.wrong_stage_key = true,
        |s: &mut State| s.wrong_stage_read = true,
        |s: &mut State| s.corrupt_stage = true,
        |s: &mut State| s.truncate_stage = true,
        |s: &mut State| s.skip_input = true,
    ] {
        let fake = Fake::default();
        edit(&mut fake.inner.lock().unwrap());
        assert!(
            fake.coordinator()
                .stage(
                    Scope::Public,
                    Uuid::from_u128(1),
                    digest(bytes),
                    input(bytes)
                )
                .await
                .is_err()
        );
        assert!(fake.inner.lock().unwrap().records.is_empty());
    }
    for invalid in [
        b"short".as_slice(),
        b"longer than module bytes".as_slice(),
        b"modulE bytes".as_slice(),
    ] {
        let fake = Fake::default();
        assert!(
            fake.coordinator()
                .stage(
                    Scope::Public,
                    Uuid::from_u128(1),
                    digest(bytes),
                    input(invalid)
                )
                .await
                .is_err()
        );
        assert!(fake.inner.lock().unwrap().stages.is_empty());
    }
    let fake = Fake::default();
    let bad = Box::pin(stream::iter([Ok(vec![0u8; (1 << 20) + 1])])) as ArtifactStream;
    assert!(
        fake.coordinator()
            .stage(Scope::Public, Uuid::from_u128(1), digest(bytes), bad)
            .await
            .is_err()
    );
    let fake = Fake::default();
    let c = Artifacts::new(&fake, &fake, Duration::from_millis(20)).unwrap();
    let pending = Box::pin(stream::pending()) as ArtifactStream;
    assert!(matches!(
        c.stage(Scope::Public, Uuid::from_u128(1), digest(bytes), pending)
            .await,
        Err(ArtifactError::Timeout(_))
    ));
}

#[tokio::test]
async fn final_corruption_identity_mismatch_and_bad_record_never_become_admitted_metadata() {
    for edit in [
        |s: &mut State| s.wrong_final_key = true,
        |s: &mut State| s.wrong_final_read = true,
        |s: &mut State| s.corrupt_final = true,
        |s: &mut State| s.truncate_final = true,
    ] {
        let fake = Fake::default();
        let c = fake.coordinator();
        let bytes = b"module bytes";
        let a = digest(bytes);
        let stage = c
            .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
            .await
            .unwrap();
        edit(&mut fake.inner.lock().unwrap());
        assert!(c.publish(&stage).await.is_err());
        assert!(fake.inner.lock().unwrap().records.is_empty());
    }
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    let stage = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    let checked = c.publish(&stage).await.unwrap();
    fake.inner.lock().unwrap().wrong_record = Some(
        Version::new(
            fake.store.clone(),
            FinalKey::new(
                Scope::Owner {
                    owner_id: Uuid::from_u128(1),
                },
                a.clone(),
            )
            .unwrap(),
            checked.version().version_id().into(),
        )
        .unwrap(),
    );
    assert_eq!(
        c.lookup(Scope::Public, a.clone()).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    fake.inner.lock().unwrap().wrong_record = None;
    fake.inner.lock().unwrap().wrong_final_read = true;
    assert_eq!(
        c.lookup(Scope::Public, a).await.unwrap_err(),
        ArtifactError::VersionMismatch
    );
}

#[tokio::test]
async fn competing_creates_and_publication_interruption_use_only_trusted_receipts() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    let first = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    let second = c
        .stage(Scope::Public, Uuid::from_u128(2), a.clone(), input(bytes))
        .await
        .unwrap();
    // Both independent generations reach the conditional create before either can win.
    fake.inner.lock().unwrap().create_barrier = Some(Arc::new(Barrier::new(2)));
    let (left, right) = tokio::join!(c.begin_publication(&first), c.begin_publication(&second));
    fake.inner.lock().unwrap().create_barrier = None;
    let receipt = match (left, right) {
        (Ok(Publication::Created(r)), Err(ArtifactError::UnrecordedFinalConflict))
        | (Err(ArtifactError::UnrecordedFinalConflict), Ok(Publication::Created(r))) => r,
        other => panic!("unexpected competing publications {other:?}"),
    };
    assert_eq!(fake.inner.lock().unwrap().creates, 1);
    fake.inner.lock().unwrap().fail_record = true;
    assert_eq!(
        c.finish_publication(&receipt).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert!(fake.inner.lock().unwrap().records.is_empty());
    assert_eq!(
        c.publish(&second).await.unwrap_err(),
        ArtifactError::UnrecordedFinalConflict
    );
    let recorded = c.finish_publication(&receipt).await.unwrap();
    assert_eq!(
        c.publish(&second).await.unwrap().version(),
        recorded.version()
    );
    assert_eq!(fake.inner.lock().unwrap().creates, 1);
}

#[tokio::test]
async fn ambiguous_final_creation_never_adopts_latest_provider_object() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    let stage = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    fake.inner.lock().unwrap().ambiguous_final = true;
    assert_eq!(
        c.publish(&stage).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(
        c.publish(&stage).await.unwrap_err(),
        ArtifactError::UnrecordedFinalConflict
    );
    assert_eq!(c.lookup(Scope::Public, a).await.unwrap(), None);
    let state = fake.inner.lock().unwrap();
    assert_eq!(state.creates, 1);
    assert!(state.records.is_empty() && state.final_reads.is_empty());
}

#[tokio::test]
async fn equal_bytes_in_separate_owner_scopes_do_not_deduplicate_or_leak() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    let one = Scope::Owner {
        owner_id: Uuid::from_u128(1),
    };
    let two = Scope::Owner {
        owner_id: Uuid::from_u128(2),
    };
    let stage = c
        .stage(one, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    let first = c.publish(&stage).await.unwrap();
    assert_eq!(c.lookup(two, a.clone()).await.unwrap(), None);
    assert_eq!(c.lookup(Scope::Public, a.clone()).await.unwrap(), None);
    let stage = c
        .stage(two, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    let second = c.publish(&stage).await.unwrap();
    assert_ne!(
        first.version().key().storage_path(),
        second.version().key().storage_path()
    );
    assert_eq!(fake.inner.lock().unwrap().creates, 2);
}

#[tokio::test]
async fn version_receipts_cannot_move_to_another_store_identity() {
    let fake = Fake::default();
    let other = Fake {
        store: StoreId::new("b".repeat(64)).unwrap(),
        ..Fake::default()
    };
    let bytes = b"module bytes";
    let a = digest(bytes);
    let receipt = fake
        .coordinator()
        .begin_stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    assert_eq!(
        other
            .coordinator()
            .finish_stage(&receipt)
            .await
            .unwrap_err(),
        ArtifactError::VersionMismatch
    );
    let stage = fake.coordinator().finish_stage(&receipt).await.unwrap();
    assert_eq!(
        other.coordinator().publish(&stage).await.unwrap_err(),
        ArtifactError::VersionMismatch
    );
    let Publication::Created(final_receipt) =
        fake.coordinator().begin_publication(&stage).await.unwrap()
    else {
        panic!("unexpected existing record")
    };
    assert_eq!(
        other
            .coordinator()
            .finish_publication(&final_receipt)
            .await
            .unwrap_err(),
        ArtifactError::VersionMismatch
    );
    assert!(other.inner.lock().unwrap().records.is_empty());
}

#[tokio::test]
async fn publication_rechecks_stage_and_record_identity_and_never_replaces_a_missing_recorded_version()
 {
    let fake = Fake::default();
    let c = fake.coordinator();
    let bytes = b"module bytes";
    let a = digest(bytes);
    let stage = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(bytes))
        .await
        .unwrap();
    fake.inner.lock().unwrap().wrong_stage_read = true;
    assert_eq!(
        c.begin_publication(&stage).await.unwrap_err(),
        ArtifactError::VersionMismatch
    );
    assert_eq!(fake.inner.lock().unwrap().creates, 0);
    fake.inner.lock().unwrap().wrong_stage_read = false;
    let Publication::Created(receipt) = c.begin_publication(&stage).await.unwrap() else {
        panic!("expected creation")
    };
    fake.inner.lock().unwrap().wrong_append = true;
    assert_eq!(
        c.finish_publication(&receipt).await.unwrap_err(),
        ArtifactError::RecordMismatch
    );
    assert!(fake.inner.lock().unwrap().records.is_empty());
    fake.inner.lock().unwrap().wrong_append = false;
    let verified = c.finish_publication(&receipt).await.unwrap();
    assert_eq!(verified.version(), receipt.version());
    fake.inner.lock().unwrap().finals.clear();
    assert_eq!(
        c.lookup(Scope::Public, a).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(
        c.begin_publication(&stage).await.unwrap_err(),
        ArtifactError::StoreFailure
    );
    assert_eq!(fake.inner.lock().unwrap().creates, 1);
}

#[tokio::test]
async fn empty_artifact_is_valid_but_an_empty_chunk_is_not() {
    let fake = Fake::default();
    let c = fake.coordinator();
    let a = digest(b"");
    let stage = c
        .stage(Scope::Public, Uuid::from_u128(1), a.clone(), input(b""))
        .await
        .unwrap();
    assert!(c.publish(&stage).await.is_ok());
    let empty_chunk: ArtifactStream = Box::pin(stream::iter([Ok(vec![])]));
    assert_eq!(
        c.begin_stage(Scope::Public, Uuid::from_u128(2), a, empty_chunk)
            .await
            .unwrap_err(),
        ArtifactError::ChunkBounds
    );
}
