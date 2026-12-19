//! Never-reused physical allocations and exact-version selection. A lost write response remains
//! unresolved; a later attempt gets a new generation rather than reading the current key.

use std::{future::Future, sync::atomic::Ordering, time::Duration};

use uuid::Uuid;

use crate::package::Scope;

use super::super::{ArtifactDigest, ArtifactError, ArtifactResult, ArtifactStream, stream};
use super::{
    AllocationKey, AllocationPort, AllocationRecords, AllocationReservation, AllocationVersion,
    SelectionKey, WriterFence,
};

const MAX_OPERATION_TIMEOUT: Duration = Duration::from_secs(3600);

/// A one-use dispatch. No caller can construct or clone this permit. The provider consumes it
/// once and must not internally retry the allocation write.
#[derive(Debug)]
pub struct WritePermit {
    reservation: AllocationReservation,
}

impl WritePermit {
    pub fn reservation(&self) -> &AllocationReservation {
        &self.reservation
    }
}

/// An actual successful allocation write response. Retain it before readback or record work.
/// Unknown write responses are not receipts and may not be recovered from the current key.
#[must_use = "retain this exact write receipt before verification and selection"]
#[derive(Debug)]
pub struct UploadReceipt {
    reservation: AllocationReservation,
    version: AllocationVersion,
}

impl UploadReceipt {
    pub fn reservation(&self) -> &AllocationReservation {
        &self.reservation
    }

    pub fn version(&self) -> &AllocationVersion {
        &self.version
    }
}

/// A retained exact write receipt whose full bytes have been independently checked. Only the
/// coordinator constructs this input to the selection transaction.
#[derive(Debug)]
pub struct VerifiedCandidate {
    reservation: AllocationReservation,
    version: AllocationVersion,
}

impl VerifiedCandidate {
    pub fn reservation(&self) -> &AllocationReservation {
        &self.reservation
    }

    pub fn version(&self) -> &AllocationVersion {
        &self.version
    }
}

/// The authorized selected version after exact-byte verification. Not a package admission,
/// proof check or permission to expose an artifact.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedAllocation {
    version: AllocationVersion,
}

impl VerifiedAllocation {
    pub fn version(&self) -> &AllocationVersion {
        &self.version
    }
}

pub struct Allocations<'a> {
    port: &'a dyn AllocationPort,
    records: &'a dyn AllocationRecords,
    timeout: Duration,
}

impl<'a> Allocations<'a> {
    pub fn new(
        port: &'a dyn AllocationPort,
        records: &'a dyn AllocationRecords,
        timeout: Duration,
    ) -> ArtifactResult<Self> {
        if timeout.is_zero() || timeout > MAX_OPERATION_TIMEOUT {
            return Err(ArtifactError::InvalidIdentity(
                "allocation operation timeout",
            ));
        }
        Ok(Self {
            port,
            records,
            timeout,
        })
    }

    async fn within<T>(
        &self,
        operation: &'static str,
        future: impl Future<Output = ArtifactResult<T>>,
    ) -> ArtifactResult<T> {
        tokio::time::timeout(self.timeout, future)
            .await
            .map_err(|_| ArtifactError::Timeout(operation))?
    }

    /// Use a fresh generation for every invocation, including retries that never reached the
    /// provider. The ledger's unique dispatch transaction is the collision and stale-writer
    /// gate. There is no API accepting a caller-selected existing generation for an upload.
    /// A caller may first look up an already authorized selection to avoid redundant allocation.
    pub async fn begin_upload(
        &self,
        scope: Scope,
        writer: WriterFence,
        expected: ArtifactDigest,
        source: ArtifactStream,
    ) -> ArtifactResult<UploadReceipt> {
        let request = AllocationReservation::new(
            self.port.store_id().clone(),
            AllocationKey::new(scope, Uuid::new_v4(), expected)?,
            writer,
        );
        let reservation = self
            .within(
                "reserve allocation dispatch",
                self.records.reserve_dispatch(&request),
            )
            .await?;
        if reservation != request {
            return Err(ArtifactError::ReservationMismatch);
        }
        let (input, complete) = stream::checked_input(source, request.key().artifact());
        let version = self
            .within(
                "write fresh allocation",
                self.port.write_once(WritePermit { reservation }, input),
            )
            .await?;
        if version.store_id() != request.store_id() || version.key() != request.key() {
            return Err(ArtifactError::VersionMismatch);
        }
        if !complete.load(Ordering::Acquire) {
            return Err(ArtifactError::IncompleteInput);
        }
        Ok(UploadReceipt {
            reservation: request,
            version,
        })
    }

    async fn verify_exact(&self, version: &AllocationVersion) -> ArtifactResult<()> {
        if version.store_id() != self.port.store_id() {
            return Err(ArtifactError::VersionMismatch);
        }
        self.within("verify exact allocation version", async {
            let read = self.port.read_exact(version).await?;
            if &read.version != version {
                return Err(ArtifactError::VersionMismatch);
            }
            stream::verify(read.chunks, version.key().artifact()).await
        })
        .await
    }

    /// Retain the exact version receipt under the current writer fence, verify full readback
    /// and atomically select it. If another checked version won the same logical key, independently
    /// verify that authorized exact version instead. A failed receipt/read/selection resumes
    /// from the original receipt, never through a new write to its allocation key.
    pub async fn verify_and_select(
        &self,
        receipt: &UploadReceipt,
    ) -> ArtifactResult<VerifiedAllocation> {
        if receipt.reservation.store_id() != self.port.store_id()
            || receipt.version.store_id() != receipt.reservation.store_id()
            || receipt.version.key() != receipt.reservation.key()
        {
            return Err(ArtifactError::VersionMismatch);
        }
        let retained = self
            .within(
                "retain immutable allocation receipt",
                self.records.retain_receipt(receipt),
            )
            .await?;
        if retained != receipt.version {
            return Err(ArtifactError::RecordMismatch);
        }
        self.verify_exact(&retained).await?;
        let checked = VerifiedCandidate {
            reservation: receipt.reservation.clone(),
            version: retained,
        };
        let winner = self
            .within(
                "select authorized artifact version",
                self.records.select(&checked),
            )
            .await?;
        let key = SelectionKey::new(
            checked.version.key().scope(),
            checked.version.key().artifact().clone(),
        )?;
        if winner.store_id() != self.port.store_id() || !key.matches(&winner) {
            return Err(ArtifactError::RecordMismatch);
        }
        if winner != checked.version {
            self.verify_exact(&winner).await?;
        }
        Ok(VerifiedAllocation { version: winner })
    }

    /// Look up the exact scoped authoritative record and verify the referenced version. No
    /// provider operation is performed on a miss; an occupied object key cannot supply a hit.
    pub async fn lookup(
        &self,
        scope: Scope,
        expected: ArtifactDigest,
    ) -> ArtifactResult<Option<VerifiedAllocation>> {
        let key = SelectionKey::new(scope, expected)?;
        let Some(version) = self
            .within(
                "find authorized selected version",
                self.records.selected(&key),
            )
            .await?
        else {
            return Ok(None);
        };
        if version.store_id() != self.port.store_id() || !key.matches(&version) {
            return Err(ArtifactError::RecordMismatch);
        }
        self.verify_exact(&version).await?;
        Ok(Some(VerifiedAllocation { version }))
    }
}
