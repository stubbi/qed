//! Immutable artifact allocation protocol for the package registry (proposed ADR 0042).
//!
//! These are trusted worker/record adapter contracts and held storage components, not an active
//! writer or public download route. All reads name one exact provider namespace, object key and immutable version.
//! A matching content digest does not authorize access. The initial live route, when qualified,
//! is public only; owner scope is modelled and isolated here but requires future entitlement rules.
//! A byte check establishes neither admission nor a verdict.

pub mod allocated;
mod identity;
mod stream;

use std::pin::Pin;

use futures::Stream;

pub use identity::{ArtifactDigest, StoreId, Version};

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
    #[error("the artifact input stream did not finish its verification")]
    IncompleteInput,
    #[error("the artifact exceeds the selected transport's single-upload limit")]
    TransportLimit,
    #[error("the artifact length differs from its descriptor")]
    LengthMismatch,
    #[error("the artifact SHA-256 differs from its descriptor")]
    DigestMismatch,
    #[error("the returned allocation reservation differs from the issued request")]
    ReservationMismatch,
    #[error("the allocation generation has already been dispatched")]
    ReusedAllocation,
    #[error("the writer lease fence is no longer current")]
    FenceRejected,
    #[error("the exact recorded artifact does not match the requested scope, key or version")]
    RecordMismatch,
}

/// Return the exact identity reported by the provider with the stream. An adapter must reject
/// missing or unversioned responses; the coordinator also compares the full identity.
pub struct ExactRead<V> {
    pub version: V,
    pub chunks: ArtifactStream,
}
