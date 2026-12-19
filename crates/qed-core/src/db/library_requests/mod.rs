//! Durable pending library requests, keyed by the exact scoped package build.
//!
//! This adapter is held until the resolver and scheduler are qualified. It creates
//! no jobs and grants no entitlement, lease, verification or package admission.
use sqlx::PgPool;
use uuid::Uuid;

use crate::package::{BuildInputs, IdentityError, Scope, ScopedBuildKey};

#[cfg(test)]
mod tests;

/// Maximum unresolved requests across scopes. The database's unique bounded
/// slots enforce the same limit even if several transactions append together.
pub const MAX_PENDING_REQUESTS: usize = 256;
const REQUEST_LOCK: &str = "qed:registry-library-request";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryRequestStatus {
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRequest {
    request_id: Uuid,
    key: ScopedBuildKey,
}

impl LibraryRequest {
    pub fn request_id(&self) -> Uuid {
        self.request_id
    }

    pub fn key(&self) -> &ScopedBuildKey {
        &self.key
    }

    pub fn status(&self) -> LibraryRequestStatus {
        LibraryRequestStatus::Pending
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryRequestError {
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("an owner scope must name a non-nil identity")]
    InvalidScope,
    #[error("the pending library request limit is reached")]
    Full,
    #[error("the stored library request differs from the exact pending inputs")]
    RecordMismatch,
    #[error("could not access the library request ledger")]
    Database(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, LibraryRequestError>;
type RequestRow = (Uuid, Vec<u8>, Option<Uuid>, Option<i16>);

const READ_REQUEST: &str = "select request_id, build_inputs, job_id, pending_slot
    from registry_library_requests where scope_id = $1 and build_key = $2";

pub struct PgLibraryRequests {
    pool: PgPool,
    scope: Scope,
    scope_id: Uuid,
}

impl PgLibraryRequests {
    /// The caller has already resolved and authorized this exact scope. This
    /// takes no user token and does not authorize a package or an API caller.
    pub fn new(pool: PgPool, scope: Scope) -> Result<Self> {
        let scope_id = match scope {
            Scope::Public => Uuid::nil(),
            Scope::Owner { owner_id } if !owner_id.is_nil() => owner_id,
            _ => return Err(LibraryRequestError::InvalidScope),
        };
        Ok(Self {
            pool,
            scope,
            scope_id,
        })
    }

    fn input_key(&self, canonical: &[u8]) -> Result<ScopedBuildKey> {
        Ok(BuildInputs::from_canonical(canonical)?.scoped(self.scope)?)
    }

    fn exact_pending(
        key: ScopedBuildKey,
        canonical: &[u8],
        (request_id, stored, job_id, slot): RequestRow,
    ) -> Result<LibraryRequest> {
        if request_id.is_nil()
            || stored != canonical
            || job_id.is_some()
            || !slot.is_some_and(|s| (1..=MAX_PENDING_REQUESTS as i16).contains(&s))
        {
            return Err(LibraryRequestError::RecordMismatch);
        }
        Ok(LibraryRequest { request_id, key })
    }

    /// Find an exact pending request in the authorized scope. A linked request
    /// is outside the current adapter's state machine and is refused.
    pub async fn find(&self, canonical: &[u8]) -> Result<Option<LibraryRequest>> {
        let key = self.input_key(canonical)?;
        let row = sqlx::query_as::<_, RequestRow>(READ_REQUEST)
            .bind(self.scope_id)
            .bind(key.key())
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| Self::exact_pending(key, canonical, r))
            .transpose()
    }

    /// Commit one durable request for the exact canonical inputs and scope. A
    /// duplicate returns its original request ID, even at capacity. The lock
    /// serializes choosing free slots; SQL uniqueness is the hard cap.
    pub async fn request(&self, canonical: &[u8]) -> Result<LibraryRequest> {
        let key = self.input_key(canonical)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(REQUEST_LOCK)
            .execute(&mut *tx)
            .await?;
        let row = sqlx::query_as::<_, RequestRow>(READ_REQUEST)
            .bind(self.scope_id)
            .bind(key.key())
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(row) = row {
            let existing = Self::exact_pending(key, canonical, row)?;
            tx.commit().await?;
            return Ok(existing);
        }
        let slot: Option<i16> = sqlx::query_scalar(
            "select candidate.slot::smallint from generate_series(1, $1) as candidate(slot)
             where not exists (select 1 from registry_library_requests r where r.pending_slot = candidate.slot)
             order by candidate.slot limit 1",
        )
        .bind(MAX_PENDING_REQUESTS as i32)
        .fetch_optional(&mut *tx)
        .await?;
        let slot = slot.ok_or(LibraryRequestError::Full)?;
        let owner_id = match self.scope {
            Scope::Public => None,
            Scope::Owner { owner_id } => Some(owner_id),
        };
        sqlx::query(
            "insert into registry_artifact_scopes (id, owner_id) values ($1, $2)
             on conflict (id) do nothing",
        )
        .bind(self.scope_id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, RequestRow>(
            "insert into registry_library_requests (scope_id, build_key, build_inputs, pending_slot)
             values ($1, $2, $3, $4) returning request_id, build_inputs, job_id, pending_slot",
        )
        .bind(self.scope_id)
        .bind(key.key())
        .bind(canonical)
        .bind(slot)
        .fetch_one(&mut *tx)
        .await?;
        let request = Self::exact_pending(key, canonical, row)?;
        tx.commit().await?;
        Ok(request)
    }
}
