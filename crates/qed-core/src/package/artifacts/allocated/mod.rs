//! Immutable publication for versioned providers, without conditional PUT.
//! Physical allocation keys are never reused; an exact verified version is selected by an
//! atomic scoped record transaction. The selected protocol is specified in ADR 0042.
//!
//! The provider and database adapters are held. There is no runtime construction or entitlement.

mod coordinator;
mod identity;
pub mod s3;

use async_trait::async_trait;

use super::{ArtifactResult, ArtifactStream, ExactRead, StoreId};

pub use coordinator::{
    Allocations, UploadReceipt, VerifiedAllocation, VerifiedCandidate, WritePermit,
};
pub use identity::{
    AllocationKey, AllocationReservation, AllocationVersion, SelectionKey, WriterFence,
};

/// A versioned provider writes a freshly dispatched key once. It must not retry an ambiguous
/// write to that key, return an inferred version, or query the current object. A concrete
/// adapter must qualify the provider's exact version responses and disable allocation-key
/// reuse, including retries inside transport libraries.
#[async_trait]
pub trait AllocationPort: Send + Sync {
    fn store_id(&self) -> &StoreId;

    /// Consume the one-use permit and checked input to EOF. Only an actual immutable write
    /// response may establish the exact version. There is no second write for this allocation.
    async fn write_once(
        &self,
        permit: WritePermit,
        input: ArtifactStream,
    ) -> ArtifactResult<AllocationVersion>;

    async fn read_exact(
        &self,
        version: &AllocationVersion,
    ) -> ArtifactResult<ExactRead<AllocationVersion>>;
}

/// Read the exact version returned by the current trusted entitlement adapter.
/// This does not authorize a lookup: never construct a version from a request URL.
pub async fn read_verified_bytes(
    port: &dyn AllocationPort,
    version: &AllocationVersion,
    limit: u64,
    timeout: std::time::Duration,
) -> ArtifactResult<Vec<u8>> {
    use super::ArtifactError;
    if version.store_id() != port.store_id() {
        return Err(ArtifactError::VersionMismatch);
    }
    if version.key().artifact().bytes() > limit {
        return Err(ArtifactError::TransportLimit);
    }
    if timeout.is_zero() || timeout > std::time::Duration::from_secs(3600) {
        return Err(ArtifactError::InvalidIdentity("allocation read timeout"));
    }
    tokio::time::timeout(timeout, async {
        let read = port.read_exact(version).await?;
        if &read.version != version {
            return Err(ArtifactError::VersionMismatch);
        }
        super::stream::collect_verified(read.chunks, version.key().artifact(), limit).await
    })
    .await
    .map_err(|_| ArtifactError::Timeout("read exact allocation bytes"))?
}

/// A trusted scoped record adapter. Entitlement is established before calls; no arbitrary
/// visibility or writer credential is authorized here. The transaction and fence semantics
/// are required contracts to qualify against the eventual database.
#[async_trait]
pub trait AllocationRecords: Send + Sync {
    /// In one transaction, check the current issued writer fence, allocate the globally unique
    /// generation and mark it dispatched before returning. Never return or reissue an existing
    /// generation, even after an interrupted or failed write. A collision or stale fence fails.
    async fn reserve_dispatch(
        &self,
        request: &AllocationReservation,
    ) -> ArtifactResult<AllocationReservation>;

    /// Conditionally append the actual immutable provider response for this dispatch and writer
    /// fence. Idempotently return the original exact version; never replace a receipt. A changed
    /// writer fence requires separately qualified adoption of a previously recorded receipt.
    async fn retain_receipt(&self, receipt: &UploadReceipt) -> ArtifactResult<AllocationVersion>;

    /// In one transaction, require the current fence, matching retained receipt and checked
    /// allocation identity. Insert one immutable selection for the scope and content digest, or
    /// return the already authorized exact selection. Length is bound in the record and must
    /// not differ. The selected version must come from a checked, retained receipt.
    async fn select(&self, checked: &VerifiedCandidate) -> ArtifactResult<AllocationVersion>;

    /// Look up only the authorized scoped selection, never an object at a mutable provider key.
    async fn selected(&self, key: &SelectionKey) -> ArtifactResult<Option<AllocationVersion>>;
}
