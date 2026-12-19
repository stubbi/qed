//! Check-only submissions at intake (ADR 0056, decision 1): uploaded exports, checks, the cap of
//! checks in flight per account and the `queued` state with its deadline.
//!
//! A lane check is recorded `queued` and starts at once when its account has fewer checks
//! running than its cap (4 unless the owner set another, `check_accounts`). Otherwise it waits;
//! when one of the account's checks ends, the oldest waiting one starts. A check that waited
//! [`QUEUE_DEADLINE_SECS`] without starting ends with `in_flight_cap` and no run. A batch check
//! has no cap and no deadline: it waits its turn on the batch path.
//!
//! Admission of one account is serialized by a transaction lock per account, so replicas never
//! start more than the cap. Starting goes through [`CheckRuns::start`], which is idempotent by
//! check, so a start whose record was lost is repeated safely.

use chrono::{DateTime, Utc};
use qed_source::check::{
    CheckRequest, DEFAULT_IN_FLIGHT, ExportSummary, QUEUE_DEADLINE_SECS,
};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::checks::{Admitted, CheckRuns, Ended, Path, Reason, StartError};

/// How many running checks one sweep asks the run kind about, and how many waiting batch checks
/// it starts.
pub const SWEEP_BATCH: i64 = 500;

/// One check, as its account reads it.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Check {
    pub id: Uuid,
    /// `queued`: waiting to start, behind the account's cap (lane) or in the batch queue (batch).
    /// `running`: its run is under way. `ended`: it has a verdict, or a code that says why not.
    pub state: String,
    /// `lane` or `batch` (ADR 0056, decisions 1 and 12).
    pub path: String,
    pub environment: String,
    pub export_sha256: String,
    /// The Lean module name the client compiled the submission as.
    pub module: String,
    /// `pass` or `fail` once ended with a verdict: the counted kernels' verdict on the exact
    /// declarations of the export. QED did not compile the source.
    pub verdict: Option<String>,
    /// Why the check ended without a verdict, such as `in_flight_cap` or `kernel_time_limit`.
    pub code: Option<String>,
    pub message: Option<String>,
    pub next: Option<String>,
    /// The run of the check, once it started.
    pub run_id: Option<Uuid>,
    /// The sealed verification of the run, once it ended with one: GET /api/v1/verifications/{id}.
    pub verification_id: Option<Uuid>,
    /// The verification batch and item key of a batch check.
    pub batch_id: Option<Uuid>,
    pub key: Option<String>,
    pub created_at: DateTime<Utc>,
    /// A lane check that waits ends with `in_flight_cap` at this time unless it started.
    pub deadline_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

const COLUMNS: &str = "id, state, path, environment, export_sha256, request->>'module' as module, \
    verdict, code, message, next, run_id, verification_id, batch_id, client_key as key, \
    created_at, case when state = 'queued' then deadline_at end as deadline_at, started_at, ended_at";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The account uploaded no export with this SHA-256.
    #[error("this account uploaded no export with SHA-256 {0}")]
    UnknownExport(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Record an export the account uploaded. Returns whether it is new for the account.
pub async fn record_export(
    pool: &PgPool,
    owner: Uuid,
    e: &ExportSummary,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "insert into check_exports(owner_id, sha256, bytes, lines, declarations, imports, format_version, lean_githash, depth)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9) on conflict do nothing",
    )
    .bind(owner)
    .bind(&e.sha256)
    .bind(e.bytes as i64)
    .bind(e.lines as i64)
    .bind(e.declarations as i32)
    .bind(&e.imports)
    .bind(&e.format_version)
    .bind(&e.lean_githash)
    .bind(e.depth as i32)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// An export the account uploaded, as the intake scan found it.
pub async fn export(
    pool: &PgPool,
    owner: Uuid,
    sha256: &str,
) -> Result<Option<ExportSummary>, sqlx::Error> {
    let row = sqlx::query(
        "select sha256, bytes, lines, declarations, imports, format_version, lean_githash, depth
         from check_exports where owner_id = $1 and sha256 = $2",
    )
    .bind(owner)
    .bind(sha256)
    .fetch_optional(pool)
    .await?;
    row.map(|r| -> Result<ExportSummary, sqlx::Error> {
        Ok(ExportSummary {
            sha256: r.try_get("sha256")?,
            bytes: r.try_get::<i64, _>("bytes")? as u64,
            lines: r.try_get::<i64, _>("lines")? as u64,
            declarations: r.try_get::<i32, _>("declarations")? as u64,
            imports: r.try_get("imports")?,
            format_version: r.try_get("format_version")?,
            lean_githash: r.try_get("lean_githash")?,
            depth: r.try_get::<i32, _>("depth")? as u32,
        })
    })
    .transpose()
}

/// The account's cap on lane checks in flight.
pub async fn cap(pool: &PgPool, owner: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select coalesce((select in_flight from check_accounts where owner_id = $1), $2)::bigint")
        .bind(owner)
        .bind(DEFAULT_IN_FLIGHT as i32)
        .fetch_one(pool)
        .await
}

async fn lock_account(tx: &mut Transaction<'_, Postgres>, owner: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed:checks:{owner}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn try_lock_account(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select pg_try_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed:checks:{owner}"))
        .fetch_one(&mut **tx)
        .await
}

/// Record a lane check, or find the one the same request made. A repeated request returns the
/// check it made while that check is open, or ended with a verdict; with `fresh`, only while it
/// is open. A check that ended without a verdict (a fault, `in_flight_cap`) is made again.
/// Returns the check and whether it is new. The caller validated the request and its limits.
pub async fn submit(
    pool: &PgPool,
    owner: Uuid,
    request: &CheckRequest,
) -> Result<(Uuid, bool), Error> {
    let digest = request.digest();
    let mut tx = pool.begin().await?;
    lock_account(&mut tx, owner).await?;
    let known: Option<Uuid> = sqlx::query_scalar(
        "select id from checks where owner_id = $1 and request_sha256 = $2 and path = 'lane'
           and (state <> 'ended' or (verdict is not null and not $3))
         order by created_at desc limit 1",
    )
    .bind(owner)
    .bind(&digest)
    .bind(request.fields.fresh)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = known {
        tx.commit().await?;
        return Ok((id, false));
    }
    let uploaded: bool = sqlx::query_scalar(
        "select exists(select 1 from check_exports where owner_id = $1 and sha256 = $2)",
    )
    .bind(owner)
    .bind(&request.export_sha256)
    .fetch_one(&mut *tx)
    .await?;
    if !uploaded {
        return Err(Error::UnknownExport(request.export_sha256.clone()));
    }
    let id: Uuid = sqlx::query_scalar(
        "insert into checks(owner_id, environment, export_sha256, request_sha256, request, path, state, deadline_at)
         values ($1, $2, $3, $4, $5, 'lane', 'queued', now() + make_interval(secs => $6))
         returning id",
    )
    .bind(owner)
    .bind(&request.environment)
    .bind(&request.export_sha256)
    .bind(&digest)
    .bind(sqlx::types::Json(request))
    .bind(QUEUE_DEADLINE_SECS as f64)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, true))
}

/// A check of a verification batch, recorded with the batch in the caller's transaction.
pub struct BatchCheck<'a> {
    pub ordinal: i32,
    pub key: &'a str,
    pub request: CheckRequest,
}

/// Record a batch's checks in `tx`, the batch's own transaction. Each must name an export its
/// account uploaded.
pub async fn submit_batch(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    batch: Uuid,
    checks: &[BatchCheck<'_>],
) -> Result<(), Error> {
    for c in checks {
        let uploaded: bool = sqlx::query_scalar(
            "select exists(select 1 from check_exports where owner_id = $1 and sha256 = $2)",
        )
        .bind(owner)
        .bind(&c.request.export_sha256)
        .fetch_one(&mut **tx)
        .await?;
        if !uploaded {
            return Err(Error::UnknownExport(c.request.export_sha256.clone()));
        }
        sqlx::query(
            "insert into checks(owner_id, environment, export_sha256, request_sha256, request, path, state, batch_id, ordinal, client_key)
             values ($1, $2, $3, $4, $5, 'batch', 'queued', $6, $7, $8)",
        )
        .bind(owner)
        .bind(&c.request.environment)
        .bind(&c.request.export_sha256)
        .bind(c.request.digest())
        .bind(sqlx::types::Json(&c.request))
        .bind(batch)
        .bind(c.ordinal)
        .bind(c.key)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// What admission or a sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub started: u64,
    pub refused: u64,
    pub ended: u64,
    pub expired: u64,
}

impl std::ops::AddAssign for Moved {
    fn add_assign(&mut self, o: Moved) {
        self.started += o.started;
        self.refused += o.refused;
        self.ended += o.ended;
        self.expired += o.expired;
    }
}

struct Waiting {
    id: Uuid,
    owner: Uuid,
    path: Path,
    request: CheckRequest,
}

async fn waiting_rows(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
    owner: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Waiting>, sqlx::Error> {
    let rows = sqlx::query(sql)
        .bind(owner)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let request: sqlx::types::Json<CheckRequest> = r.try_get("request")?;
        let path: String = r.try_get("path")?;
        out.push(Waiting {
            id: r.try_get("id")?,
            owner: r.try_get("owner_id")?,
            path: if path == "batch" {
                Path::Batch
            } else {
                Path::Lane
            },
            request: request.0,
        });
    }
    Ok(out)
}

/// Start each waiting check through the run kind, in `tx`, and record what happened. A check the
/// run kind cannot take now stays queued; the rest of the list then waits for the next pass.
async fn start_all(
    tx: &mut Transaction<'_, Postgres>,
    runs: &dyn CheckRuns,
    waiting: Vec<Waiting>,
) -> Result<Moved, sqlx::Error> {
    let mut moved = Moved::default();
    for w in waiting {
        let export = sqlx::query(
            "select sha256, bytes, lines, declarations, imports, format_version, lean_githash, depth
             from check_exports where owner_id = $1 and sha256 = $2",
        )
        .bind(w.owner)
        .bind(&w.request.export_sha256)
        .fetch_one(&mut **tx)
        .await?;
        let export = ExportSummary {
            sha256: export.try_get("sha256")?,
            bytes: export.try_get::<i64, _>("bytes")? as u64,
            lines: export.try_get::<i64, _>("lines")? as u64,
            declarations: export.try_get::<i32, _>("declarations")? as u64,
            imports: export.try_get("imports")?,
            format_version: export.try_get("format_version")?,
            lean_githash: export.try_get("lean_githash")?,
            depth: export.try_get::<i32, _>("depth")? as u32,
        };
        let admitted = Admitted {
            id: w.id,
            owner: w.owner,
            path: w.path,
            request: w.request,
            export,
        };
        match runs.start(&admitted).await {
            Ok(run) => {
                sqlx::query(
                    "update checks set state = 'running', run_id = $2, started_at = now() where id = $1 and state = 'queued'",
                )
                .bind(w.id)
                .bind(run)
                .execute(&mut **tx)
                .await?;
                moved.started += 1;
            }
            Err(StartError::Refused(reason)) => {
                end(tx, w.id, "queued", None, Some(&reason), None).await?;
                moved.refused += 1;
            }
            Err(StartError::Unavailable(e)) => {
                tracing::warn!(check = %w.id, error = %e, "the run kind could not start a check; it stays queued");
                break;
            }
        }
    }
    Ok(moved)
}

async fn end(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    from: &str,
    verdict: Option<&str>,
    reason: Option<&Reason>,
    verification: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "update checks set state = 'ended', verdict = $3, code = $4, message = $5, next = $6,
                verification_id = coalesce($7, verification_id), ended_at = now()
         where id = $1 and state = $2",
    )
    .bind(id)
    .bind(from)
    .bind(verdict)
    .bind(reason.map(|r| r.code.as_str()))
    .bind(reason.map(|r| r.message.as_str()))
    .bind(reason.map(|r| r.next.as_str()))
    .bind(verification)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}

/// Start the account's oldest waiting lane checks while it has fewer running than its cap.
/// With `wait` false another replica that admits the account at the same time wins, and this
/// returns at once.
pub async fn admit(
    pool: &PgPool,
    runs: &dyn CheckRuns,
    owner: Uuid,
    wait: bool,
) -> Result<Moved, sqlx::Error> {
    let mut tx = pool.begin().await?;
    if wait {
        lock_account(&mut tx, owner).await?;
    } else if !try_lock_account(&mut tx, owner).await? {
        return Ok(Moved::default());
    }
    let room: i64 = sqlx::query_scalar(
        "select coalesce((select in_flight from check_accounts where owner_id = $1), $2)::bigint
              - (select count(*) from checks where owner_id = $1 and path = 'lane' and state = 'running')",
    )
    .bind(owner)
    .bind(DEFAULT_IN_FLIGHT as i32)
    .fetch_one(&mut *tx)
    .await?;
    if room <= 0 {
        tx.commit().await?;
        return Ok(Moved::default());
    }
    // `for update` holds the rows against the sweep that ends expired ones meanwhile.
    let waiting = waiting_rows(
        &mut tx,
        "select id, owner_id, path, request from checks
         where owner_id = $1 and path = 'lane' and state = 'queued' and deadline_at > now()
         order by created_at, id limit $2 for update",
        Some(owner),
        room,
    )
    .await?;
    let moved = start_all(&mut tx, runs, waiting).await?;
    tx.commit().await?;
    Ok(moved)
}

/// One pass over every account: end the checks whose runs ended, end lane checks whose wait
/// passed its deadline with `in_flight_cap`, admit the accounts with waiting lane checks, and
/// start waiting batch checks. Every replica runs it; row and account locks keep them apart.
pub async fn sweep(pool: &PgPool, runs: &dyn CheckRuns) -> Result<Moved, sqlx::Error> {
    let mut moved = Moved::default();
    moved.ended += end_finished(pool, runs).await?;
    moved.expired += expire(pool).await?;
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "select distinct owner_id from checks where state = 'queued' and path = 'lane' and deadline_at > now()",
    )
    .fetch_all(pool)
    .await?;
    for owner in owners {
        moved += admit(pool, runs, owner, false).await?;
    }
    let mut tx = pool.begin().await?;
    let waiting = waiting_rows(
        &mut tx,
        "select id, owner_id, path, request from checks
         where path = 'batch' and state = 'queued' and ($1::uuid is null or owner_id = $1)
         order by created_at, id limit $2 for update skip locked",
        None,
        SWEEP_BATCH,
    )
    .await?;
    moved += start_all(&mut tx, runs, waiting).await?;
    tx.commit().await?;
    Ok(moved)
}

async fn end_finished(pool: &PgPool, runs: &dyn CheckRuns) -> Result<u64, sqlx::Error> {
    let running: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select id, run_id from checks where state = 'running' and run_id is not null
         order by started_at limit $1",
    )
    .bind(SWEEP_BATCH)
    .fetch_all(pool)
    .await?;
    if running.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = running.iter().map(|(_, run)| *run).collect();
    let ended: Vec<Ended> = match runs.ended(&ids).await {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error = %e, "the run kind could not say which runs ended");
            return Ok(0);
        }
    };
    let mut n = 0;
    let mut tx = pool.begin().await?;
    for e in ended {
        let Some((check, _)) = running.iter().find(|(_, run)| *run == e.run) else {
            continue;
        };
        let reason = match (&e.verdict, &e.reason) {
            (None, None) => Some(Reason::new(
                "fault",
                "The run ended without a verdict.",
                "Read the run's steps at /api/v1/verifications/{id}, or send the check again with fresh: true.",
            )),
            (_, r) => r.clone(),
        };
        n += end(
            &mut tx,
            *check,
            "running",
            e.verdict.map(|v| v.as_str()),
            reason.as_ref(),
            e.verification_id,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(n)
}

/// End every lane check that waited past its deadline, with `in_flight_cap` (decision 1).
async fn expire(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "update checks c set state = 'ended', ended_at = now(), code = 'in_flight_cap',
                message = format('This check waited %s s for one of the account''s %s checks in flight to end, and none did.',
                                 $1::bigint,
                                 coalesce((select in_flight from check_accounts a where a.owner_id = c.owner_id), $2)),
                next = 'Send it again when fewer checks run, or send many checks as items of a verification batch (POST /api/v1/verification-batches), which wait their turn without a deadline. QED''s owner sets an account''s cap.'
         where state = 'queued' and path = 'lane' and deadline_at <= now()",
    )
    .bind(QUEUE_DEADLINE_SECS as i64)
    .bind(DEFAULT_IN_FLIGHT as i32)
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

/// One check of the account.
pub async fn get(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<Check>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {COLUMNS} from checks where owner_id = $1 and id = $2"
    ))
    .bind(owner)
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// The checks of an account's batch, in item order.
pub async fn of_batch(pool: &PgPool, owner: Uuid, batch: Uuid) -> Result<Vec<Check>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {COLUMNS} from checks where owner_id = $1 and batch_id = $2 order by ordinal"
    ))
    .bind(owner)
    .bind(batch)
    .fetch_all(pool)
    .await
}

/// A page of the account's checks, newest first, after the check `after` if given.
pub async fn list(
    pool: &PgPool,
    owner: Uuid,
    state: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Check>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {COLUMNS} from checks
         where owner_id = $1 and ($2::text is null or state = $2)
           and ($3::uuid is null or (created_at, id) < (select created_at, id from checks where id = $3 and owner_id = $1))
         order by created_at desc, id desc limit $4"
    ))
    .bind(owner)
    .bind(state)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
}
