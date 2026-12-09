//! Held Postgres allocation ledger. The library-run coordinator and entitlement resolver
//! must supply the scope and run authority; this adapter neither issues identity credentials nor
//! authorizes an API caller. No current verifier or web route uses it.

use std::time::Duration;

use async_trait::async_trait;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::package::{
    Scope,
    artifacts::{
        ArtifactDigest, ArtifactError, ArtifactResult, StoreId, Version,
        allocated::{
            AllocationKey, AllocationRecords, AllocationReservation, AllocationVersion,
            SelectionKey, UploadReceipt, VerifiedCandidate, WriterFence,
        },
    },
};

#[cfg(test)]
mod tests;

pub struct PgAllocationRecords {
    pool: PgPool,
    scope: Scope,
    scope_id: Uuid,
    store: StoreId,
}

impl PgAllocationRecords {
    /// The caller has already resolved and authorized this exact scope and configured store.
    pub fn new(pool: PgPool, scope: Scope, store: StoreId) -> ArtifactResult<Self> {
        let scope_id = match scope {
            Scope::Public => Uuid::nil(),
            Scope::Owner { owner_id } if !owner_id.is_nil() => owner_id,
            _ => return Err(ArtifactError::InvalidIdentity("allocation scope")),
        };
        Ok(Self {
            pool,
            scope,
            scope_id,
            store,
        })
    }

    /// Acquire the next fence of a trusted library run. A live lease cannot be stolen, and
    /// scope and store cannot change across fences. A lost response leaves that lease to expire.
    /// No renewal or adoption by a later fence is provided in this held cut.
    pub async fn acquire_writer(
        &self,
        run_id: Uuid,
        duration: Duration,
    ) -> ArtifactResult<WriterFence> {
        if run_id.is_nil() || duration.as_millis() == 0 || duration > Duration::from_secs(3600) {
            return Err(ArtifactError::InvalidIdentity(
                "writer run or lease duration",
            ));
        }
        let ms = duration.as_millis() as i64;
        let owner = match self.scope {
            Scope::Public => None,
            Scope::Owner { owner_id } => Some(owner_id),
        };
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        sqlx::query(
            "insert into registry_artifact_scopes (id, owner_id) values ($1, $2)
             on conflict (id) do nothing",
        )
        .bind(self.scope_id)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        let fence: Option<i64> = sqlx::query_scalar(
            "insert into registry_artifact_writers (run_id, scope_id, store_id, fence, expires_at)
             values ($1, $2, $3, 1, clock_timestamp() + $4::bigint * interval '1 ms')
             on conflict (run_id) do update set
                fence = registry_artifact_writers.fence + 1,
                expires_at = clock_timestamp() + $4::bigint * interval '1 ms'
             where registry_artifact_writers.scope_id = excluded.scope_id
                and registry_artifact_writers.store_id = excluded.store_id
                and registry_artifact_writers.expires_at <= clock_timestamp()
                and registry_artifact_writers.fence < 9223372036854775807
             returning fence",
        )
        .bind(run_id)
        .bind(self.scope_id)
        .bind(self.store.digest())
        .bind(ms)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let fence = fence.ok_or(ArtifactError::FenceRejected)?;
        let writer = WriterFence::new(run_id, fence as u64)?;
        self.require_current(&mut tx, writer).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(writer)
    }

    fn require_scope(&self, scope: Scope) -> ArtifactResult<()> {
        if scope != self.scope {
            return Err(ArtifactError::RecordMismatch);
        }
        Ok(())
    }

    fn require_reservation(&self, reservation: &AllocationReservation) -> ArtifactResult<()> {
        self.require_scope(reservation.key().scope())?;
        if reservation.store_id() != &self.store {
            return Err(ArtifactError::RecordMismatch);
        }
        Ok(())
    }

    fn require_version(
        &self,
        reservation: &AllocationReservation,
        version: &AllocationVersion,
    ) -> ArtifactResult<()> {
        self.require_reservation(reservation)?;
        if version.store_id() != reservation.store_id() || version.key() != reservation.key() {
            return Err(ArtifactError::VersionMismatch);
        }
        Ok(())
    }

    /// Serialize with fence acquisition. Test expiry after row-lock acquisition, using the
    /// database clock rather than the transaction's start time. The transaction holds the lock
    /// through its commit; recheck expiry after any potentially blocking insert.
    async fn require_current(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        writer: WriterFence,
    ) -> ArtifactResult<()> {
        let fence: Option<i64> = sqlx::query_scalar(
            "select fence from registry_artifact_writers
             where run_id = $1 and scope_id = $2 and store_id = $3 for update",
        )
        .bind(writer.run_id())
        .bind(self.scope_id)
        .bind(self.store.digest())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        if fence != Some(writer.fence() as i64) {
            return Err(ArtifactError::FenceRejected);
        }
        let live: bool = sqlx::query_scalar(
            "select expires_at > clock_timestamp() from registry_artifact_writers where run_id = $1",
        )
        .bind(writer.run_id())
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
        if !live {
            return Err(ArtifactError::FenceRejected);
        }
        Ok(())
    }

    async fn require_dispatched(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        reservation: &AllocationReservation,
    ) -> ArtifactResult<()> {
        let key = reservation.key();
        let writer = reservation.writer();
        let matches: bool = sqlx::query_scalar(
            "select exists(select 1 from registry_artifact_allocations
             where generation = $1 and scope_id = $2 and store_id = $3
                and sha256 = $4 and bytes = $5 and object_key = $6
                and writer_run = $7 and writer_fence = $8)",
        )
        .bind(key.generation())
        .bind(self.scope_id)
        .bind(self.store.digest())
        .bind(key.artifact().sha256())
        .bind(key.artifact().bytes() as i64)
        .bind(key.storage_path())
        .bind(writer.run_id())
        .bind(writer.fence() as i64)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
        if !matches {
            return Err(ArtifactError::RecordMismatch);
        }
        Ok(())
    }

    async fn require_receipt(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        reservation: &AllocationReservation,
        version: &AllocationVersion,
    ) -> ArtifactResult<()> {
        let matches: bool = sqlx::query_scalar(
            "select exists(select 1 from registry_artifact_receipts
             where generation = $1 and version_id = $2 and writer_fence = $3)",
        )
        .bind(version.key().generation())
        .bind(version.version_id())
        .bind(reservation.writer().fence() as i64)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
        if !matches {
            return Err(ArtifactError::RecordMismatch);
        }
        Ok(())
    }

    async fn read_selection(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        artifact: &ArtifactDigest,
    ) -> ArtifactResult<Option<AllocationVersion>> {
        let row: Option<(Uuid, String, i64, String)> = sqlx::query_as(
            "select generation, store_id, bytes, version_id from registry_artifact_selections
             where scope_id = $1 and sha256 = $2",
        )
        .bind(self.scope_id)
        .bind(artifact.sha256())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        row.map(|(generation, store, bytes, version)| {
            if store != self.store.digest() || bytes != artifact.bytes() as i64 {
                return Err(ArtifactError::RecordMismatch);
            }
            Version::new(
                self.store.clone(),
                AllocationKey::new(self.scope, generation, artifact.clone())?,
                version,
            )
        })
        .transpose()
    }
}

fn db_error(error: sqlx::Error) -> ArtifactError {
    // Do not expose private record values or raw SQL errors to a caller.
    #[cfg(test)]
    eprintln!(
        "artifact ledger test SQLSTATE: {:?}",
        error.as_database_error().and_then(|e| e.code())
    );
    tracing::warn!(
        sqlstate = ?error.as_database_error().and_then(|e| e.code()),
        "artifact ledger operation failed"
    );
    ArtifactError::StoreFailure
}

#[async_trait]
impl AllocationRecords for PgAllocationRecords {
    async fn reserve_dispatch(
        &self,
        request: &AllocationReservation,
    ) -> ArtifactResult<AllocationReservation> {
        self.require_reservation(request)?;
        let key = request.key();
        let writer = request.writer();
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        self.require_current(&mut tx, writer).await?;
        let result = sqlx::query(
            "insert into registry_artifact_allocations
                (generation, scope_id, store_id, sha256, bytes, object_key, writer_run, writer_fence)
             values ($1, $2, $3, $4, $5, $6, $7, $8)
             on conflict do nothing",
        )
        .bind(key.generation())
        .bind(self.scope_id)
        .bind(self.store.digest())
        .bind(key.artifact().sha256())
        .bind(key.artifact().bytes() as i64)
        .bind(key.storage_path())
        .bind(writer.run_id())
        .bind(writer.fence() as i64)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        if result.rows_affected() != 1 {
            return Err(ArtifactError::ReusedAllocation);
        }
        self.require_current(&mut tx, writer).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(request.clone())
    }

    async fn retain_receipt(&self, receipt: &UploadReceipt) -> ArtifactResult<AllocationVersion> {
        let reservation = receipt.reservation();
        let version = receipt.version();
        self.require_version(reservation, version)?;
        let writer = reservation.writer();
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        self.require_current(&mut tx, writer).await?;
        self.require_dispatched(&mut tx, reservation).await?;
        sqlx::query(
            "insert into registry_artifact_receipts (generation, version_id, writer_fence)
             values ($1, $2, $3) on conflict (generation) do nothing",
        )
        .bind(version.key().generation())
        .bind(version.version_id())
        .bind(writer.fence() as i64)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        self.require_receipt(&mut tx, reservation, version).await?;
        self.require_current(&mut tx, writer).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(version.clone())
    }

    async fn select(&self, checked: &VerifiedCandidate) -> ArtifactResult<AllocationVersion> {
        let reservation = checked.reservation();
        let version = checked.version();
        self.require_version(reservation, version)?;
        let key = version.key();
        let writer = reservation.writer();
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        // Serialize contenders for the same scoped content address before taking a
        // writer row lock. Distinct artifact identities do not share the lock
        // (a hash collision only serializes two transactions). Test the lease
        // after waiting, and always keep the first authorized selection.
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('registry-artifact-selection:' || $1::uuid::text || ':' || $2, 0))")
            .bind(self.scope_id).bind(key.artifact().sha256()).execute(&mut *tx).await.map_err(db_error)?;
        self.require_current(&mut tx, writer).await?;
        self.require_dispatched(&mut tx, reservation).await?;
        self.require_receipt(&mut tx, reservation, version).await?;
        sqlx::query(
            "insert into registry_artifact_byte_checks
                (generation, version_id, sha256, bytes, writer_fence)
             values ($1, $2, $3, $4, $5) on conflict (generation) do nothing",
        )
        .bind(key.generation())
        .bind(version.version_id())
        .bind(key.artifact().sha256())
        .bind(key.artifact().bytes() as i64)
        .bind(writer.fence() as i64)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        // Composite foreign keys bind the selection to this checked receipt. A conflict on the
        // scoped content address returns the existing winner; no UPDATE path exists.
        sqlx::query(
            "insert into registry_artifact_selections
                (scope_id, sha256, bytes, store_id, generation, version_id)
             values ($1, $2, $3, $4, $5, $6) on conflict (scope_id, sha256) do nothing",
        )
        .bind(self.scope_id)
        .bind(key.artifact().sha256())
        .bind(key.artifact().bytes() as i64)
        .bind(self.store.digest())
        .bind(key.generation())
        .bind(version.version_id())
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        let winner = self
            .read_selection(&mut tx, key.artifact())
            .await?
            .ok_or(ArtifactError::RecordMismatch)?;
        self.require_current(&mut tx, writer).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(winner)
    }

    async fn selected(&self, key: &SelectionKey) -> ArtifactResult<Option<AllocationVersion>> {
        self.require_scope(key.scope())?;
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let value = self.read_selection(&mut tx, key.artifact()).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(value)
    }
}
