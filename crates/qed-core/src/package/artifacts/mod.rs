//! Held artifact publication port for the package registry (proposed ADR 0030).
//!
//! These are trusted worker/record adapter contracts, not a storage implementation or public
//! download route. All reads name one exact provider namespace, object key and immutable version.
//! A matching content digest does not authorize access. The initial live route, when qualified,
//! is public only; owner scope is modelled and isolated here but requires future entitlement rules.
//! A byte check establishes neither admission nor a verdict.

pub mod allocated;
mod coordinator;
mod identity;
mod stream;

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;

pub use coordinator::{
    Artifacts, CheckedStage, Publication, PublicationReceipt, StageReceipt, VerifiedArtifact,
};
pub use identity::{
    ArtifactDigest, FinalKey, FinalVersion, StageKey, StageVersion, StoreId, Version,
};

pub type ArtifactResult<T> = std::result::Result<T, ArtifactError>;
pub type ArtifactStream = Pin<Box<dyn Stream<Item = ArtifactResult<Vec<u8>>> + Send>>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArtifactError {
    #[error("invalid artifact identity: {0}")]
    InvalidIdentity(&'static str),
    #[error("the artifact store operation failed")]
    StoreFailure,
    #[error("artifact operation timed out: {0}")]
    Timeout(&'static str),
    #[error("the returned object key, namespace or immutable version differs from the request")]
    VersionMismatch,
    #[error("the stream contains an empty or oversized chunk, or too many chunks")]
    ChunkBounds,
    #[error("the staged input stream did not finish its verification")]
    IncompleteInput,
    #[error("the artifact exceeds the selected transport's single-upload limit")]
    TransportLimit,
    #[error("the artifact length differs from its descriptor")]
    LengthMismatch,
    #[error("the artifact SHA-256 differs from its descriptor")]
    DigestMismatch,
    #[error("the staging key is occupied without a trusted exact stage receipt")]
    UnrecordedStageConflict,
    #[error("the final key is occupied without an authorized exact artifact record")]
    UnrecordedFinalConflict,
    #[error("the returned allocation reservation differs from the issued request")]
    ReservationMismatch,
    #[error("the allocation generation has already been dispatched")]
    ReusedAllocation,
    #[error("the writer lease fence is no longer current")]
    FenceRejected,
    #[error("the exact recorded artifact does not match the requested scope, key or version")]
    RecordMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Create<V> {
    /// The version returned by a successful conditional create at the requested key.
    Created(V),
    /// The key was occupied. This conveys no identity or authority to read the current object.
    AlreadyExists,
}

/// Return the exact identity reported by the provider with the stream. An adapter must reject
/// missing or unversioned responses; the coordinator also compares the full identity.
pub struct ExactRead<V> {
    pub version: V,
    pub chunks: ArtifactStream,
}

/// This port is implemented only after the provider's actual versioning and conditional creation
/// semantics are qualified. It must not fall back to a mutable-key read, list/latest or overwrite.
/// No implementation is supplied here.
#[async_trait]
pub trait ArtifactPort: Send + Sync {
    fn store_id(&self) -> &StoreId;

    /// Consume the checked stream to EOF and create only if the scoped staging key is absent.
    /// Return the exact immutable version, not an ETag or an inferred latest version.
    async fn create_stage_if_absent(
        &self,
        key: &StageKey,
        input: ArtifactStream,
    ) -> ArtifactResult<Create<StageVersion>>;

    async fn read_stage(&self, version: &StageVersion) -> ArtifactResult<ExactRead<StageVersion>>;

    /// Create the final key only if it is absent, using the exact staged version as input.
    /// Return AlreadyExists on a true conditional conflict, never replace the final object.
    async fn create_final_if_absent(
        &self,
        key: &FinalKey,
        from: &StageVersion,
    ) -> ArtifactResult<Create<FinalVersion>>;

    async fn read_final(&self, version: &FinalVersion) -> ArtifactResult<ExactRead<FinalVersion>>;
}

/// A trusted, scope-filtered immutable artifact record adapter. The caller establishes its
/// entitlement; this port selects only within that exact scope and never exposes another
/// owner's hit. No database implementation or authorization claim is provided here.
#[async_trait]
pub trait ArtifactRecords: Send + Sync {
    /// Return the authorized recorded exact final version, not a provider key's current version.
    async fn find(&self, key: &FinalKey) -> ArtifactResult<Option<FinalVersion>>;

    /// Append a verified exact final record conditionally, or return the already recorded version.
    /// An adapter must not overwrite or replace a record. The coordinator refuses mismatches.
    async fn record(&self, verified: &VerifiedArtifact) -> ArtifactResult<FinalVersion>;
}
