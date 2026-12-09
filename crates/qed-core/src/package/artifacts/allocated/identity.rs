//! Allocated physical objects and independently selected logical content identities.

use uuid::Uuid;

use crate::package::Scope;

use super::super::{
    ArtifactDigest, ArtifactError, ArtifactResult, StoreId, Version,
    identity::{scope_valid, scoped_path},
};

/// A trusted writer lease identity, not an authorization token. The record adapter validates
/// it against the current durable fence before dispatch, receipt append and selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WriterFence {
    run_id: Uuid,
    fence: u64,
}

impl WriterFence {
    pub fn new(run_id: Uuid, fence: u64) -> ArtifactResult<Self> {
        if run_id.is_nil() || fence == 0 || fence > i64::MAX as u64 {
            return Err(ArtifactError::InvalidIdentity("writer run or fence"));
        }
        Ok(Self { run_id, fence })
    }

    pub fn run_id(&self) -> Uuid {
        self.run_id
    }

    pub fn fence(&self) -> u64 {
        self.fence
    }
}

/// One physical allocation. Its generation is globally unique across all scopes and retained
/// forever as a non-reuse record, even if an object is later reclaimed. An allocation generation
/// is separate from the writer's lease fence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AllocationKey {
    scope: Scope,
    generation: Uuid,
    artifact: ArtifactDigest,
}

impl AllocationKey {
    pub fn new(scope: Scope, generation: Uuid, artifact: ArtifactDigest) -> ArtifactResult<Self> {
        if !scope_valid(scope) || generation.is_nil() {
            return Err(ArtifactError::InvalidIdentity(
                "allocation scope or generation",
            ));
        }
        Ok(Self {
            scope,
            generation,
            artifact,
        })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn generation(&self) -> Uuid {
        self.generation
    }

    pub fn artifact(&self) -> &ArtifactDigest {
        &self.artifact
    }

    /// A never-reused allocation path, not a mutable shared final content-addressed key.
    pub fn storage_path(&self) -> String {
        scoped_path(
            self.scope,
            &format!("allocations/{}/{}", self.generation, self.artifact.sha256()),
        )
    }
}

pub type AllocationVersion = Version<AllocationKey>;

/// The logical content identity resolved by the record transaction. It has no provider path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SelectionKey {
    scope: Scope,
    artifact: ArtifactDigest,
}

impl SelectionKey {
    pub fn new(scope: Scope, artifact: ArtifactDigest) -> ArtifactResult<Self> {
        if !scope_valid(scope) {
            return Err(ArtifactError::InvalidIdentity("selection scope"));
        }
        Ok(Self { scope, artifact })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn artifact(&self) -> &ArtifactDigest {
        &self.artifact
    }

    pub(super) fn matches(&self, version: &AllocationVersion) -> bool {
        version.key().scope() == self.scope && version.key().artifact() == &self.artifact
    }
}

/// The exact request committed as dispatched by the trusted ledger. Creating this data shape
/// does not establish that such a transaction happened. Only the coordinator makes a permit
/// from a matching successful transaction response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocationReservation {
    store: StoreId,
    key: AllocationKey,
    writer: WriterFence,
}

impl AllocationReservation {
    pub fn new(store: StoreId, key: AllocationKey, writer: WriterFence) -> Self {
        Self { store, key, writer }
    }

    pub fn store_id(&self) -> &StoreId {
        &self.store
    }

    pub fn key(&self) -> &AllocationKey {
        &self.key
    }

    pub fn writer(&self) -> WriterFence {
        self.writer
    }
}
