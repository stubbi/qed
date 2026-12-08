//! Conditional publication and exact readback. Receipts are constructed only from successful
//! trusted conditional creates. A missing receipt or record never licenses a mutable read.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

use uuid::Uuid;

use crate::package::Scope;

use super::{
    ArtifactDigest, ArtifactError, ArtifactPort, ArtifactRecords, ArtifactResult, ArtifactStream,
    Create, FinalKey, FinalVersion, StageKey, StageVersion, stream,
};

const MAX_OPERATION_TIMEOUT: Duration = Duration::from_secs(3600);

/// Successful conditional staging response. Future durable recovery needs a fenced, trusted
/// receipt store; no external caller can turn a version string into this receipt.
#[must_use = "retain this exact version receipt before verifying the staged object"]
#[derive(Debug)]
pub struct StageReceipt {
    version: StageVersion,
}

impl StageReceipt {
    pub fn version(&self) -> &StageVersion {
        &self.version
    }
}

/// The provider's exact staged version was verified against its digest and length. The final
/// publication operation independently reads it again; it does not trust an earlier check alone.
#[derive(Debug)]
pub struct CheckedStage {
    version: StageVersion,
}

impl CheckedStage {
    pub fn version(&self) -> &StageVersion {
        &self.version
    }
}

/// Successful conditional final creation. Keep this exact receipt for a failed verification or
/// record operation. A reply lost before a receipt exists cannot be inferred from a key hit.
#[must_use = "retain this exact version receipt before recording the final object"]
#[derive(Debug)]
pub struct PublicationReceipt {
    from: StageVersion,
    version: FinalVersion,
}

impl PublicationReceipt {
    pub fn source(&self) -> &StageVersion {
        &self.from
    }

    pub fn version(&self) -> &FinalVersion {
        &self.version
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedArtifact {
    version: FinalVersion,
}

impl VerifiedArtifact {
    pub fn version(&self) -> &FinalVersion {
        &self.version
    }
}

#[derive(Debug)]
pub enum Publication {
    Existing(VerifiedArtifact),
    Created(PublicationReceipt),
}

/// Uses only the authorized scope and recorded version. No route, runtime wiring, provider or
/// ledger implementation is selected by this module.
pub struct Artifacts<'a> {
    port: &'a dyn ArtifactPort,
    records: &'a dyn ArtifactRecords,
    timeout: Duration,
}

impl<'a> Artifacts<'a> {
    pub fn new(
        port: &'a dyn ArtifactPort,
        records: &'a dyn ArtifactRecords,
        timeout: Duration,
    ) -> ArtifactResult<Self> {
        if timeout.is_zero() || timeout > MAX_OPERATION_TIMEOUT {
            return Err(ArtifactError::InvalidIdentity("artifact operation timeout"));
        }
        Ok(Self {
            port,
            records,
            timeout,
        })
    }

    async fn within<T>(
        &self,
        name: &'static str,
        operation: impl Future<Output = ArtifactResult<T>>,
    ) -> ArtifactResult<T> {
        tokio::time::timeout(self.timeout, operation)
            .await
            .map_err(|_| ArtifactError::Timeout(name))?
    }

    pub async fn begin_stage(
        &self,
        scope: Scope,
        generation: Uuid,
        expected: ArtifactDigest,
        source: ArtifactStream,
    ) -> ArtifactResult<StageReceipt> {
        let key = StageKey::new(scope, generation, expected)?;
        let (input, complete) = stream::checked_input(source, key.artifact());
        match self
            .within(
                "create staged object",
                self.port.create_stage_if_absent(&key, input),
            )
            .await?
        {
            Create::Created(version) => {
                if version.store_id() != self.port.store_id() || version.key() != &key {
                    return Err(ArtifactError::VersionMismatch);
                }
                if !complete.load(Ordering::Acquire) {
                    return Err(ArtifactError::IncompleteInput);
                }
                Ok(StageReceipt { version })
            }
            Create::AlreadyExists => Err(ArtifactError::UnrecordedStageConflict),
        }
    }

    async fn verify_stage(&self, version: &StageVersion) -> ArtifactResult<()> {
        if version.store_id() != self.port.store_id() {
            return Err(ArtifactError::VersionMismatch);
        }
        self.within("verify staged version", async {
            let read = self.port.read_stage(version).await?;
            if &read.version != version {
                return Err(ArtifactError::VersionMismatch);
            }
            stream::verify(read.chunks, version.key().artifact()).await
        })
        .await
    }

    pub async fn finish_stage(&self, receipt: &StageReceipt) -> ArtifactResult<CheckedStage> {
        self.verify_stage(&receipt.version).await?;
        Ok(CheckedStage {
            version: receipt.version.clone(),
        })
    }

    async fn verify_final(&self, version: &FinalVersion) -> ArtifactResult<VerifiedArtifact> {
        if version.store_id() != self.port.store_id() {
            return Err(ArtifactError::VersionMismatch);
        }
        self.within("verify final version", async {
            let read = self.port.read_final(version).await?;
            if &read.version != version {
                return Err(ArtifactError::VersionMismatch);
            }
            stream::verify(read.chunks, version.key().artifact()).await
        })
        .await?;
        Ok(VerifiedArtifact {
            version: version.clone(),
        })
    }

    async fn find(&self, key: &FinalKey) -> ArtifactResult<Option<VerifiedArtifact>> {
        let Some(record) = self
            .within("find artifact record", self.records.find(key))
            .await?
        else {
            return Ok(None);
        };
        if record.store_id() != self.port.store_id() || record.key() != key {
            return Err(ArtifactError::RecordMismatch);
        }
        self.verify_final(&record).await.map(Some)
    }

    /// A shared exact-byte lookup primitive for future authorized worker and external adapters.
    /// It returns a checked reference, not an entitlement or permission to mount the artifact.
    pub async fn lookup(
        &self,
        scope: Scope,
        artifact: ArtifactDigest,
    ) -> ArtifactResult<Option<VerifiedArtifact>> {
        self.find(&FinalKey::new(scope, artifact)?).await
    }

    pub async fn begin_publication(&self, stage: &CheckedStage) -> ArtifactResult<Publication> {
        let from = &stage.version;
        if from.store_id() != self.port.store_id() {
            return Err(ArtifactError::VersionMismatch);
        }
        let key = FinalKey::new(from.key().scope(), from.key().artifact().clone())?;
        if let Some(existing) = self.find(&key).await? {
            return Ok(Publication::Existing(existing));
        }
        self.verify_stage(from).await?;
        match self
            .within(
                "conditionally create final version",
                self.port.create_final_if_absent(&key, from),
            )
            .await?
        {
            Create::Created(version) => {
                if version.store_id() != self.port.store_id() || version.key() != &key {
                    return Err(ArtifactError::VersionMismatch);
                }
                Ok(Publication::Created(PublicationReceipt {
                    from: from.clone(),
                    version,
                }))
            }
            Create::AlreadyExists => {
                // The conflict says nothing about its bytes or entitlement. Reconcile only a
                // matching exact record that the authorized scope can read.
                self.find(&key)
                    .await?
                    .map(Publication::Existing)
                    .ok_or(ArtifactError::UnrecordedFinalConflict)
            }
        }
    }

    pub async fn finish_publication(
        &self,
        receipt: &PublicationReceipt,
    ) -> ArtifactResult<VerifiedArtifact> {
        let artifact = self.verify_final(&receipt.version).await?;
        let recorded = self
            .within(
                "append immutable artifact record",
                self.records.record(&artifact),
            )
            .await?;
        if recorded != receipt.version {
            return Err(ArtifactError::RecordMismatch);
        }
        Ok(artifact)
    }
}
