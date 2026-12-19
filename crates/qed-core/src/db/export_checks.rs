//! Checks of submitted exports in Postgres: the intake's [`create`], the account's cap and queue,
//! the budget's reservations and charges, and the end of a check (ADR 0056, decisions 1, 4 and
//! 10; docs/verification.md, "Checks of submitted exports").
//!
//! **States.** A request the intake refused has no row. A check is `queued` while its account has
//! its cap of checks in flight, for at most [`QUEUED_SECS`]; `started` while its job is in the
//! queue or running; `ended` with an `outcome`: `pass`, `fail` or `fault` once its run is sealed,
//! `refused` when the reader or the budget refused it before any run, `in_flight_cap` when it waited
//! past its deadline, `reused` when #325's table answered it.
//!
//! **The cap.** Every decision about an account's checks in flight (a new request, a promotion
//! from the queue) holds that account's advisory lock ([`lock_account`]) for its transaction, so
//! two requests at once never both take the last place. A check that ends promotes the account's
//! oldest queued check in the same transaction; the worker's housekeeping promotes and expires
//! the rest ([`promote_all`], [`expire_queued`]) every half second.
//!
//! **Fences.** Everything the worker writes of a started check is written in a transaction that
//! first locks the check's job under the worker's claim and requires its lease to run
//! (`jobs::hold_lease`): a worker whose lease ran out writes nothing, as for verify runs (ADR 0053,
//! decision 10).

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use super::jobs;
use super::runs::Claim;
use crate::export_check::{
    Code, DEFAULT_IN_FLIGHT_CAP, JOB_KIND, KernelTime, Path, QUEUED_SECS, Refusal, Request,
    Serving, Via, budget, defects,
};

/// The priority of a check's job that tries the lane first: [`jobs::INTERACTIVE_PRIORITY`], ahead
/// of batch items among check jobs.
pub const LANE_PRIORITY: i32 = jobs::INTERACTIVE_PRIORITY;

/// The priority of a batch item's check job: after every check that tries the lane.
pub const BATCH_PRIORITY: i32 = 100;

/// How often a check's job may be tried after a failure of the worker (not of the check): a check
/// that faults ends, and is never tried again on its own.
pub const MAX_ATTEMPTS: i32 = 3;

/// Where a new check stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Created {
    /// In flight: its job is queued.
    Started { id: Uuid, path: Path },
    /// Over the account's cap: it starts when one of the account's checks ends, and ends with
    /// `in_flight_cap` if none does before `deadline`.
    Queued { id: Uuid, deadline: DateTime<Utc> },
}

impl Created {
    pub fn id(&self) -> Uuid {
        match self {
            Created::Started { id, .. } | Created::Queued { id, .. } => *id,
        }
    }
}

/// Why [`create`] made no check.
#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    /// The request ends here with a code, a message and a next step. No run, check or entry is
    /// made.
    #[error("{}: {}", .0.code.as_str(), .0.message)]
    Refused(Refusal),
    /// The request breaks a rule the intake checks before it calls [`create`].
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The SHA-256 digest form every stored digest takes.
fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Hold `account`'s advisory lock for the rest of `tx`: every decision about its checks in flight
/// takes it.
pub async fn lock_account(tx: &mut PgConnection, account: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('qed:export-check:' || $1::text, 0))",
    )
    .bind(account)
    .execute(tx)
    .await?;
    Ok(())
}

/// What the owner set for an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub in_flight_cap: i32,
    pub kernel_budget_secs: i64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            in_flight_cap: DEFAULT_IN_FLIGHT_CAP,
            kernel_budget_secs: 0,
        }
    }
}

/// `account`'s limits: its row, or the defaults (a cap of 4, no budget).
pub async fn limits(conn: &mut PgConnection, account: Uuid) -> Result<Limits, sqlx::Error> {
    let row: Option<(i32, i64)> = sqlx::query_as(
        "select in_flight_cap, kernel_budget_secs from export_check_accounts where account_id = $1",
    )
    .bind(account)
    .fetch_optional(conn)
    .await?;
    Ok(
        row.map_or_else(Limits::default, |(in_flight_cap, kernel_budget_secs)| {
            Limits {
                in_flight_cap,
                kernel_budget_secs,
            }
        }),
    )
}

/// Set `account`'s cap on checks in flight and its monthly kernel-CPU budget; `None` keeps what
/// is set. Only the owner does this (`qed-worker export-check-limits`). A lower cap stops no check
/// in flight; it holds new ones back.
pub async fn set_limits(
    pool: &PgPool,
    account: Uuid,
    in_flight_cap: Option<i32>,
    kernel_budget_secs: Option<i64>,
) -> anyhow::Result<Limits> {
    let (in_flight_cap, kernel_budget_secs): (i32, i64) = sqlx::query_as(
        "insert into export_check_accounts (account_id, in_flight_cap, kernel_budget_secs)
         values ($1, coalesce($2, $4), coalesce($3, 0))
         on conflict (account_id) do update set
             in_flight_cap = coalesce($2, export_check_accounts.in_flight_cap),
             kernel_budget_secs = coalesce($3, export_check_accounts.kernel_budget_secs),
             updated_at = now()
         returning in_flight_cap, kernel_budget_secs",
    )
    .bind(account)
    .bind(in_flight_cap)
    .bind(kernel_budget_secs)
    .bind(DEFAULT_IN_FLIGHT_CAP)
    .fetch_one(pool)
    .await?;
    Ok(Limits {
        in_flight_cap,
        kernel_budget_secs,
    })
}

/// The identities of `environment` the site can read for the defect gate: its id and its image.
/// The worker checks the gate again with its counted kernels' binaries before a check runs.
async fn environment_identities(
    conn: &mut PgConnection,
    environment: &str,
) -> Result<Option<Vec<String>>, sqlx::Error> {
    let row: Option<(Option<String>,)> =
        sqlx::query_as("select image_digest from environments where id = $1")
            .bind(environment)
            .fetch_optional(conn)
            .await?;
    Ok(row.map(|(image,)| {
        let mut ids = vec![environment.to_string()];
        ids.extend(image);
        ids
    }))
}

/// Make the check of `request`: the intake's one call, once it has stored the export and the
/// source and checked decision 1's limits on them.
///
/// In one transaction, under the account's lock:
///
/// 1. `QED_EXPORT_CHECKS` must name the environment, and QED must know it; otherwise
///    `export_checks_off` (decision 1).
/// 2. No active `may_accept` defect record may affect the environment; otherwise
///    `environment_defect`, naming the record (decision 5).
/// 3. A batch item with `kernel_time: "batch"` starts on the batch path with the step limit, so
///    its account's budget must hold [`budget::RESERVATION_SECS`] now; otherwise `kernel_budget`
///    with the date the budget renews (decision 4). The reservation itself is made when an
///    attempt starts, by the worker, so that only as many start as the budget holds.
/// 4. Below the account's cap, and with none of its checks queued before it, the check is
///    `started` and its job queued: ahead of batch work for a request that tries the lane, at
///    batch priority for a batch item. Otherwise it is `queued` for [`QUEUED_SECS`].
///
/// A refusal makes no row. The surfaces send its code, message and next step as they are.
pub async fn create(
    pool: &PgPool,
    serving: &Serving,
    request: &Request,
) -> Result<Created, CreateError> {
    if !is_sha256(&request.export.sha256)
        || request
            .source
            .as_ref()
            .is_some_and(|s| !is_sha256(&s.sha256))
    {
        return Err(CreateError::Invalid(
            "the export's and the source's digests must be SHA-256 in lower-case hex".into(),
        ));
    }
    if request.module.trim().is_empty() || request.namespace.trim().is_empty() {
        return Err(CreateError::Invalid(
            "a check names its Lean module and its namespace".into(),
        ));
    }
    if !serving.serves(&request.environment) {
        return Err(CreateError::Refused(Refusal::off(&request.environment)));
    }
    let mut tx = pool.begin().await?;
    let Some(identities) = environment_identities(&mut tx, &request.environment).await? else {
        return Err(CreateError::Refused(Refusal::off(&request.environment)));
    };
    let ids: Vec<&str> = identities.iter().map(String::as_str).collect();
    if let Some(record) = defects::gate(defects::RECORDS, &ids) {
        return Err(CreateError::Refused(defects::refusal(
            record,
            &request.environment,
        )));
    }
    lock_account(&mut tx, request.owner).await?;
    let limits = limits(&mut tx, request.owner).await?;
    if request.via == Via::Batch && request.kernel_time == KernelTime::Batch {
        let left = budget_left(&mut tx, request.owner, limits).await?;
        if left < budget::RESERVATION_SECS {
            return Err(CreateError::Refused(Refusal::kernel_budget(
                left,
                budget::renews_at(Utc::now()),
            )));
        }
    }
    let (in_flight, waiting): (i64, i64) = sqlx::query_as(
        "select count(*) filter (where state = 'started'),
                count(*) filter (where state = 'queued' and deadline > now())
         from export_checks where owner_id = $1 and state in ('started', 'queued')",
    )
    .bind(request.owner)
    .fetch_one(&mut *tx)
    .await?;
    let stored = serde_json::to_value(request)
        .map_err(|e| CreateError::Invalid(format!("the request does not serialize: {e}")))?;
    let starts = waiting == 0 && in_flight < i64::from(limits.in_flight_cap);
    let id = Uuid::new_v4();
    let created = if starts {
        let job = insert_job(&mut tx, id, request.via).await?;
        insert_check(&mut tx, id, request, &stored, "started", Some(job)).await?;
        Created::Started {
            id,
            path: request.first_path(),
        }
    } else {
        insert_check(&mut tx, id, request, &stored, "queued", None).await?;
        let deadline: DateTime<Utc> =
            sqlx::query_scalar("select deadline from export_checks where id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        Created::Queued { id, deadline }
    };
    tx.commit().await?;
    Ok(created)
}

async fn insert_job(tx: &mut PgConnection, check: Uuid, via: Via) -> Result<Uuid, sqlx::Error> {
    let priority = match via {
        Via::Batch => BATCH_PRIORITY,
        Via::Rest | Via::Mcp | Via::Cli => LANE_PRIORITY,
    };
    sqlx::query_scalar(
        "insert into jobs (kind, payload, priority, idempotency_key, max_attempts, cost_class)
         values ($1, $2, $3, $4, $5, 'S') returning id",
    )
    .bind(JOB_KIND)
    .bind(json!({"check": check}))
    .bind(priority)
    .bind(format!("{JOB_KIND}:{check}"))
    .bind(MAX_ATTEMPTS)
    .fetch_one(tx)
    .await
}

async fn insert_check(
    tx: &mut PgConnection,
    id: Uuid,
    request: &Request,
    stored: &Value,
    state: &str,
    job: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into export_checks (id, owner_id, candidate_id, environment_id, request,
                                    export_sha256, source_sha256, via, kernel_time, visibility,
                                    state, path, deadline, job_id)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                 case when $11 = 'started' then $12 end,
                 case when $11 = 'queued' then now() + make_interval(secs => $13) end, $14)",
    )
    .bind(id)
    .bind(request.owner)
    .bind(request.candidate)
    .bind(&request.environment)
    .bind(stored)
    .bind(&request.export.sha256)
    .bind(request.source.as_ref().map(|s| &s.sha256))
    .bind(request.via.as_str())
    .bind(request.kernel_time.as_str())
    .bind(request.visibility.as_str())
    .bind(state)
    .bind(request.first_path().as_str())
    .bind(QUEUED_SECS as f64)
    .bind(job)
    .execute(tx)
    .await?;
    Ok(())
}

/// What `account`'s budget has left this month: its budget less what its attempts hold and spent.
async fn budget_left(
    conn: &mut PgConnection,
    account: Uuid,
    limits: Limits,
) -> Result<i64, sqlx::Error> {
    let row: Option<(i64, i64)> = sqlx::query_as(
        "select reserved_secs, charged_secs from export_check_budgets
         where account_id = $1 and month = date_trunc('month', now() at time zone 'utc')::date",
    )
    .bind(account)
    .fetch_optional(conn)
    .await?;
    let (reserved, charged) = row.unwrap_or((0, 0));
    Ok(budget::left(limits.kernel_budget_secs, reserved, charged))
}

/// A check as its requester reads it (the surfaces' status, events and results).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Status {
    pub id: Uuid,
    pub environment: String,
    pub state: String,
    pub path: Option<String>,
    pub outcome: Option<String>,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub next_step: Option<String>,
    /// Until when a queued check waits for a place.
    pub deadline: Option<DateTime<Utc>>,
    pub run_id: Option<Uuid>,
    pub verification_id: Option<Uuid>,
    /// What the outcome names besides: the renewal date of a budget, the defect record, the
    /// verification a reused answer comes from.
    pub detail: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

/// `owner`'s check `id`, or `None` when there is none or it is another account's: the same answer
/// either way.
pub async fn status(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<Status>, sqlx::Error> {
    let row = sqlx::query(
        "select id, environment_id, state, path, outcome, code, reason, next_step, deadline,
                run_id, verification_id, detail, created_at, started_at, ended_at
         from export_checks where id = $1 and owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    row.map(|r| {
        Ok(Status {
            id: r.try_get("id")?,
            environment: r.try_get("environment_id")?,
            state: r.try_get("state")?,
            path: r.try_get("path")?,
            outcome: r.try_get("outcome")?,
            code: r.try_get("code")?,
            reason: r.try_get("reason")?,
            next_step: r.try_get("next_step")?,
            deadline: r.try_get("deadline")?,
            run_id: r.try_get("run_id")?,
            verification_id: r.try_get("verification_id")?,
            detail: r.try_get("detail")?,
            created_at: r.try_get("created_at")?,
            started_at: r.try_get("started_at")?,
            ended_at: r.try_get("ended_at")?,
        })
    })
    .transpose()
}

/// A started check, as the worker that claimed its job reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub id: Uuid,
    pub owner: Uuid,
    pub request: Request,
    /// Attempts started before this claim (a worker that stopped mid-attempt).
    pub attempts: i32,
    pub run_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

/// What [`begin`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum Begin {
    /// The check is the claim's to run.
    Run(Box<Check>),
    /// The check ended already, or names another job: the job has nothing to do.
    Gone,
    /// The claim no longer holds the job, or its lease ran out: write nothing.
    Lost,
}

/// Lock `claim`'s job and renew its lease in `tx`; false when the claim lost it.
async fn hold(tx: &mut Transaction<'_, Postgres>, claim: Claim<'_>) -> anyhow::Result<bool> {
    jobs::hold_lease(
        tx,
        claim.job,
        claim.worker,
        claim.locked_at,
        claim.lease_secs,
    )
    .await
}

/// Start running check `id` under `claim`: read it, and settle the reservation an earlier attempt
/// left when its worker stopped (charged in full, since its kernels may have used it).
pub async fn begin(pool: &PgPool, claim: Claim<'_>, id: Uuid) -> anyhow::Result<Begin> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(Begin::Lost);
    }
    let row = sqlx::query(
        "select owner_id, request, attempts, run_id, created_at from export_checks
         where id = $1 and job_id = $2 and state = 'started' for update",
    )
    .bind(id)
    .bind(claim.job)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.commit().await?;
        return Ok(Begin::Gone);
    };
    settle_in(&mut tx, id, None).await?;
    sqlx::query(
        "update export_checks set started_at = coalesce(started_at, now()), updated_at = now()
         where id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let check = Check {
        id,
        owner: row.try_get("owner_id")?,
        request: serde_json::from_value(row.try_get("request")?)?,
        attempts: row.try_get("attempts")?,
        run_id: row.try_get("run_id")?,
        created_at: row.try_get("created_at")?,
    };
    tx.commit().await?;
    Ok(Begin::Run(Box::new(check)))
}

/// Record that attempt `number` of check `id` starts on `path`, under `claim`, with the run it
/// belongs to. False when the claim lost its job.
pub async fn start_attempt(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    number: u8,
    path: Path,
    run: Option<Uuid>,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(false);
    }
    let n = sqlx::query(
        "update export_checks set path = $3, attempts = greatest(attempts, $4),
                run_id = coalesce($5, run_id), updated_at = now()
         where id = $1 and job_id = $2 and state = 'started'",
    )
    .bind(id)
    .bind(claim.job)
    .bind(path.as_str())
    .bind(i32::from(number))
    .bind(run)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n == 1)
}

/// What [`reserve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reserve {
    /// The attempt holds [`budget::RESERVATION_SECS`] of the account's budget.
    Reserved,
    /// The budget cannot hold it: this much is left, and it renews then.
    Short {
        left_secs: i64,
        renews_at: DateTime<Utc>,
    },
    /// The claim lost its job.
    Lost,
}

/// Reserve [`budget::RESERVATION_SECS`] of the owner's budget for an attempt of check `id` with
/// the step limit, under `claim`, when the budget holds it. One statement adds the reservation
/// only while what is left covers it, so attempts that start at once never overdraw the budget.
/// A check holds at most one reservation at a time.
pub async fn reserve(pool: &PgPool, claim: Claim<'_>, id: Uuid) -> anyhow::Result<Reserve> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(Reserve::Lost);
    }
    let row: Option<(Uuid, i64)> = sqlx::query_as(
        "select owner_id, reserved_secs from export_checks
         where id = $1 and job_id = $2 and state = 'started' for update",
    )
    .bind(id)
    .bind(claim.job)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((owner, held)) = row else {
        return Ok(Reserve::Lost);
    };
    anyhow::ensure!(held == 0, "check {id} already holds a reservation");
    let limits = limits(&mut tx, owner).await?;
    sqlx::query(
        "insert into export_check_budgets (account_id, month)
         values ($1, date_trunc('month', now() at time zone 'utc')::date)
         on conflict do nothing",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let month: Option<NaiveDate> = sqlx::query_scalar(
        "update export_check_budgets set reserved_secs = reserved_secs + $2
         where account_id = $1 and month = date_trunc('month', now() at time zone 'utc')::date
           and $3 - reserved_secs - charged_secs >= $2
         returning month",
    )
    .bind(owner)
    .bind(budget::RESERVATION_SECS)
    .bind(limits.kernel_budget_secs)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(month) = month else {
        let left = budget_left(&mut tx, owner, limits).await?;
        tx.commit().await?;
        return Ok(Reserve::Short {
            left_secs: left,
            renews_at: budget::renews_at(Utc::now()),
        });
    };
    sqlx::query(
        "update export_checks set reserved_secs = $2, reserved_month = $3, updated_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(budget::RESERVATION_SECS)
    .bind(month)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Reserve::Reserved)
}

/// End the reservation check `id` holds, if any, in `tx`: charge what its counted kernels used past
/// 30 s each (`cpu_ms`), or the whole reservation when that is not known (`None`), and return the
/// rest to the budget. Says what was charged.
async fn settle_in(
    tx: &mut PgConnection,
    id: Uuid,
    cpu_ms: Option<&[u64]>,
) -> Result<i64, sqlx::Error> {
    let held: Option<(Uuid, i64, NaiveDate)> = sqlx::query_as(
        "select owner_id, reserved_secs, reserved_month from export_checks
         where id = $1 and reserved_secs > 0 for update",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((owner, reserved, month)) = held else {
        return Ok(0);
    };
    let charge = cpu_ms.map_or(reserved, budget::charge_secs).min(reserved);
    sqlx::query(
        "update export_checks set reserved_secs = 0, reserved_month = null,
                charged_secs = charged_secs + $2, updated_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(charge)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update export_check_budgets set reserved_secs = greatest(reserved_secs - $3, 0),
                charged_secs = charged_secs + $4
         where account_id = $1 and month = $2",
    )
    .bind(owner)
    .bind(month)
    .bind(reserved)
    .bind(charge)
    .execute(&mut *tx)
    .await?;
    Ok(charge)
}

/// End the reservation of check `id`'s attempt under `claim`, whose counted kernels used `cpu_ms`
/// of CPU each. `None` when the claim lost its job; the next claim settles it in full.
pub async fn settle(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    cpu_ms: &[u64],
) -> anyhow::Result<Option<i64>> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(None);
    }
    let charged = settle_in(&mut tx, id, Some(cpu_ms)).await?;
    tx.commit().await?;
    Ok(Some(charged))
}

/// Record that check `id`'s counted kernels and trusted analysis are done, before its seal: the
/// advisory kernels' backlog reads it ([`counted_backlog`]).
pub async fn mark_counted(pool: &PgPool, claim: Claim<'_>, id: Uuid) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(false);
    }
    let n = sqlx::query(
        "update export_checks set counted_at = coalesce(counted_at, now()), updated_at = now()
         where id = $1 and job_id = $2 and state = 'started'",
    )
    .bind(id)
    .bind(claim.job)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n == 1)
}

/// How long the oldest started check has had a counted result and no seal: the advisory kernels'
/// backlog (decision 10). `None` when no check waits so.
pub async fn counted_backlog(pool: &PgPool) -> Result<Option<std::time::Duration>, sqlx::Error> {
    let secs: Option<f64> = sqlx::query_scalar(
        "select extract(epoch from now() - min(counted_at))::float8 from export_checks
         where state = 'started' and counted_at is not null",
    )
    .fetch_one(pool)
    .await?;
    Ok(secs.map(|s| std::time::Duration::from_secs_f64(s.max(0.0))))
}

/// How a check ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Fault,
    /// No run: the reader or the budget refused it, or the gate closed while it waited.
    Refused,
    /// Answered from #325's table, without a run.
    Reused,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Fault => "fault",
            Outcome::Refused => "refused",
            Outcome::Reused => "reused",
        }
    }
}

/// The end of a started check.
#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub outcome: Outcome,
    pub code: Option<Code>,
    /// A code of the reader's own, for [`Code::Refused`], such as `name_unresolved`.
    pub reader_code: Option<String>,
    pub reason: Option<String>,
    pub next_step: Option<String>,
    pub detail: Option<Value>,
    pub run_id: Option<Uuid>,
    pub verification_id: Option<Uuid>,
}

impl End {
    /// A refusal that ends the check without a run.
    pub fn refused(r: &Refusal) -> End {
        End {
            outcome: Outcome::Refused,
            code: Some(r.code),
            reader_code: None,
            reason: Some(r.message.clone()),
            next_step: Some(r.next_step.clone()),
            detail: serde_json::to_value(r).ok(),
            run_id: None,
            verification_id: None,
        }
    }
}

/// End check `id` under `claim` in `tx`, the transaction that records its verification when it has
/// one: complete its job, settle any reservation it still holds in full, and start the account's
/// oldest queued checks that now fit. False, and nothing written, when the claim lost its job.
pub async fn end_claimed(
    tx: &mut Transaction<'_, Postgres>,
    claim: Claim<'_>,
    id: Uuid,
    end: &End,
) -> anyhow::Result<bool> {
    if !jobs::lock_running(tx, claim.job, claim.worker, claim.locked_at).await? {
        return Ok(false);
    }
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "select owner_id, run_id from export_checks where id = $1 and job_id = $2
           and state = 'started'
         for update",
    )
    .bind(id)
    .bind(claim.job)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((owner, run)) = row else {
        return Ok(false);
    };
    settle_in(tx, id, None).await?;
    // A run that ends without a verification (a refusal after it opened, a fault) is abandoned.
    if end.verification_id.is_none()
        && let Some(run) = run
    {
        abandon_run(tx, run).await?;
    }
    let code = match (&end.code, &end.reader_code) {
        (_, Some(reader)) => Some(reader.clone()),
        (Some(c), None) => Some(c.as_str().to_string()),
        (None, None) => None,
    };
    sqlx::query(
        "update export_checks set state = 'ended', outcome = $2, code = $3, reason = $4,
                next_step = $5, detail = $6, run_id = coalesce($7, run_id),
                verification_id = $8, ended_at = now(), updated_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(end.outcome.as_str())
    .bind(code)
    .bind(&end.reason)
    .bind(&end.next_step)
    .bind(&end.detail)
    .bind(end.run_id)
    .bind(end.verification_id)
    .execute(&mut **tx)
    .await?;
    if !jobs::complete_claimed(&mut **tx, claim.job, claim.worker, claim.locked_at).await? {
        return Ok(false);
    }
    promote(tx, owner).await?;
    Ok(true)
}

/// [`end_claimed`] in a transaction of its own, for a check that ends without a verification.
pub async fn end(pool: &PgPool, claim: Claim<'_>, id: Uuid, end: &End) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    let ended = end_claimed(&mut tx, claim, id, end).await?;
    if ended {
        tx.commit().await?;
    }
    Ok(ended)
}

/// Start `account`'s oldest queued checks that fit under its cap, in `tx`, under its lock. Says
/// which started.
pub async fn promote(tx: &mut PgConnection, account: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    lock_account(tx, account).await?;
    let limits = limits(tx, account).await?;
    let in_flight: i64 = sqlx::query_scalar(
        "select count(*) from export_checks where owner_id = $1 and state = 'started'",
    )
    .bind(account)
    .fetch_one(&mut *tx)
    .await?;
    let room = i64::from(limits.in_flight_cap) - in_flight;
    if room <= 0 {
        return Ok(Vec::new());
    }
    let queued: Vec<(Uuid, String)> = sqlx::query_as(
        "select id, via from export_checks
         where owner_id = $1 and state = 'queued' and deadline > now()
         order by created_at, id limit $2 for update skip locked",
    )
    .bind(account)
    .bind(room)
    .fetch_all(&mut *tx)
    .await?;
    let mut started = Vec::with_capacity(queued.len());
    for (id, via) in queued {
        let via = match via.as_str() {
            "batch" => Via::Batch,
            "mcp" => Via::Mcp,
            "cli" => Via::Cli,
            _ => Via::Rest,
        };
        let job = insert_job(tx, id, via).await?;
        let path = if via == Via::Batch {
            Path::Batch
        } else {
            Path::Lane
        };
        sqlx::query(
            "update export_checks set state = 'started', job_id = $2, deadline = null, path = $3,
                    updated_at = now()
             where id = $1 and state = 'queued'",
        )
        .bind(id)
        .bind(job)
        .bind(path.as_str())
        .execute(&mut *tx)
        .await?;
        started.push(id);
    }
    Ok(started)
}

/// Start every queued check that now fits, for each account with one: what a check's end did not
/// start (a cap that was raised, an end in a transaction that rolled back). Says how many started.
pub async fn promote_all(pool: &PgPool) -> anyhow::Result<u64> {
    let accounts: Vec<Uuid> = sqlx::query_scalar(
        "select distinct owner_id from export_checks where state = 'queued' and deadline > now()",
    )
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for account in accounts {
        let mut tx = pool.begin().await?;
        n += promote(&mut tx, account).await?.len() as u64;
        tx.commit().await?;
    }
    Ok(n)
}

/// End every queued check whose deadline passed with `in_flight_cap`, naming its account's cap.
/// A check that a promotion started meanwhile is not queued any more and is left alone. Says how
/// many ended.
pub async fn expire_queued(pool: &PgPool) -> anyhow::Result<u64> {
    let ended: Vec<(Uuid, i32)> = sqlx::query_as(
        "with expired as (
             update export_checks c set state = 'ended', outcome = 'in_flight_cap',
                    code = 'in_flight_cap', deadline = null, ended_at = now(), updated_at = now()
             where c.state = 'queued' and c.deadline <= now()
             returning c.id, c.owner_id)
         select e.id, coalesce(a.in_flight_cap, $1) from expired e
         left join export_check_accounts a on a.account_id = e.owner_id",
    )
    .bind(DEFAULT_IN_FLIGHT_CAP)
    .fetch_all(pool)
    .await?;
    for (id, cap) in &ended {
        let r = Refusal::in_flight_cap(*cap);
        sqlx::query(
            "update export_checks set reason = $2, next_step = $3, detail = $4 where id = $1",
        )
        .bind(id)
        .bind(&r.message)
        .bind(&r.next_step)
        .bind(json!({"in_flight_cap": cap}))
        .execute(pool)
        .await?;
    }
    Ok(ended.len() as u64)
}

/// Open the run of check `id` under `claim`: a `runs` row of kind `export` for its job, whose
/// directory and step pods are `qed-run-<id>` (the reaper keeps them while it runs). A run an
/// earlier claim left is abandoned first. `None` when the claim lost its job.
pub async fn open_run(
    pool: &PgPool,
    claim: Claim<'_>,
    check: &Check,
    subject_sha256: &str,
) -> anyhow::Result<Option<Uuid>> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(None);
    }
    let held: Option<Option<Uuid>> = sqlx::query_scalar(
        "select run_id from export_checks where id = $1 and job_id = $2 and state = 'started'
         for update",
    )
    .bind(check.id)
    .bind(claim.job)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(earlier) = held else {
        return Ok(None);
    };
    if let Some(earlier) = earlier {
        abandon_run(&mut tx, earlier).await?;
    }
    let r = &check.request;
    let run: Uuid = sqlx::query_scalar(
        "insert into runs (id, candidate_id, job_id, kind, environment_id, subject_sha256,
                           owner_id, visibility)
         values (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7) returning id",
    )
    .bind(r.candidate)
    .bind(claim.job)
    .bind(crate::export_check::RUN_KIND)
    .bind(&r.environment)
    .bind(subject_sha256)
    .bind(check.owner)
    .bind(r.visibility.as_str())
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("update export_checks set run_id = $2, updated_at = now() where id = $1")
        .bind(check.id)
        .bind(run)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(run))
}

async fn abandon_run(tx: &mut PgConnection, run: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update runs set state = 'abandoned', finished_at = now(), updated_at = now()
         where id = $1 and state in ('running', 'suspended')",
    )
    .bind(run)
    .execute(tx)
    .await?;
    Ok(())
}

/// Record check `id`'s sealed attestation `a` as the verification of its run `run`, append it to
/// the log, finish the run and end the check as `end` says, all in one transaction under `claim`.
/// `None`, and nothing written, when the claim lost its job.
pub async fn record(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    run: Uuid,
    a: &crate::attestation::Attestation,
    end: &End,
) -> anyhow::Result<Option<Uuid>> {
    use crate::attestation::Subject;
    anyhow::ensure!(
        a.check_seal(),
        "the attestation of check {id} is not sealed"
    );
    let Subject::Export(subject) = &a.subject else {
        anyhow::bail!("the attestation of check {id} is not of the kind export");
    };
    let mut tx = pool.begin().await?;
    if !jobs::lock_running(&mut tx, claim.job, claim.worker, claim.locked_at).await? {
        return Ok(None);
    }
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "select owner_id, candidate_id from export_checks
         where id = $1 and job_id = $2 and state = 'started' and run_id = $3",
    )
    .bind(id)
    .bind(claim.job)
    .bind(run)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((owner, candidate)) = row else {
        return Ok(None);
    };
    let kernels: Vec<Value> = a
        .steps
        .iter()
        .filter(|s| {
            matches!(
                s.kind,
                crate::run::StepKind::Kernel | crate::run::StepKind::Compare
            )
        })
        .map(|s| {
            json!({"name": s.name, "verdict": s.verdict.as_str(), "counts": s.counts,
                "version": s.outputs.get("version"), "from": s.outputs.get("from"),
                "seconds": s.wall_ms / 1000})
        })
        .collect();
    let stats = json!({
        "wall_ms": a.steps.iter().map(|s| s.wall_ms).sum::<u64>(),
        "cpu_ms": a.steps.iter().map(|s| s.cpu_ms).sum::<u64>(),
        "peak_memory_bytes": a.steps.iter().map(|s| s.peak_memory_bytes).max().unwrap_or(0),
        "declarations": a.evidence.declarations.count,
    });
    let subject_sha256 = a.subject.digest()?;
    let vid: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, environment_id, verifier_version, started_at,
                                    finished_at, result, reason, kernels, stats, attestation,
                                    attestation_sha256, kind, runner, subject_sha256, run_id,
                                    visibility, owner_id)
         values ($1, $2, $3, $4::timestamptz, $5::timestamptz, $6, $7, $8, $9, $10, $11, $12, $13,
                 $14, $15, $16, $17)
         returning id",
    )
    .bind(candidate)
    .bind(&a.environment.id)
    .bind(&a.environment.verifier)
    .bind(&a.run.started_at)
    .bind(&a.run.finished_at)
    .bind(a.claim.result.as_str())
    .bind((!a.claim.reason.is_empty()).then(|| a.claim.reason.clone()))
    .bind(Value::Array(kernels))
    .bind(&stats)
    .bind(serde_json::to_value(a)?)
    .bind(&a.attestation_sha256)
    .bind(crate::export_check::RUN_KIND)
    .bind(&a.run.runner)
    .bind(&subject_sha256)
    .bind(run)
    .bind(subject.visibility.as_str())
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    super::record::append_log(&mut tx, vid, &a.attestation_sha256).await?;
    sqlx::query(
        "update runs set state = 'finished', result = $2, verification_id = $3,
                subject_sha256 = $4, finished_at = now(), updated_at = now()
         where id = $1 and state = 'running'",
    )
    .bind(run)
    .bind(a.claim.result.as_str())
    .bind(vid)
    .bind(&subject_sha256)
    .execute(&mut *tx)
    .await?;
    let end = End {
        run_id: Some(run),
        verification_id: Some(vid),
        ..end.clone()
    };
    if !end_claimed(&mut tx, claim, id, &end).await? {
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(vid))
}

/// End, as faults, the started checks whose job ended without ending them: a job that failed after
/// its last attempt, or one finished by hand. Each settles its reservation in full and starts the
/// account's queued checks. Says how many ended.
pub async fn end_lost(pool: &PgPool) -> anyhow::Result<u64> {
    let lost: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select c.id, c.owner_id from export_checks c join jobs j on j.id = c.job_id
         where c.state = 'started' and j.state in ('done', 'failed')",
    )
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for (id, owner) in lost {
        let mut tx = pool.begin().await?;
        let still: Option<Uuid> = sqlx::query_scalar(
            "select c.id from export_checks c join jobs j on j.id = c.job_id
             where c.id = $1 and c.state = 'started' and j.state in ('done', 'failed')
             for update of c",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if still.is_none() {
            continue;
        }
        settle_in(&mut tx, id, None).await?;
        let run: Option<Uuid> =
            sqlx::query_scalar("select run_id from export_checks where id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if let Some(run) = run {
            abandon_run(&mut tx, run).await?;
        }
        sqlx::query(
            "update export_checks set state = 'ended', outcome = 'fault', code = 'fault',
                    reason = 'QED could not finish the check: its worker stopped too often or failed',
                    next_step = 'Send it again. A check that faults is no verdict.',
                    ended_at = now(), updated_at = now()
             where id = $1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        promote(&mut tx, owner).await?;
        tx.commit().await?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests;
