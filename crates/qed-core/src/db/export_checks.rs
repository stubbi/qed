//! Checks of submitted exports in Postgres: the intake's [`create`], the account's cap and queue,
//! the budget's reservations and charges, and the end of a check (ADR 0056, decisions 1, 4 and
//! 10; docs/verification.md, "Checks of submitted exports").
//!
//! **States.** A request the intake refused has no row. A check is `queued` while its account has
//! its cap of checks in flight; `started` while its job is in the queue or running; `ended` with
//! an `outcome`: `pass`, `fail` or `fault` once its run is sealed, `refused` when the reader or the
//! budget refused it before any run, `in_flight_cap` when it waited past its deadline for its
//! account's cap, `reused` when #325's table answered it. Every check is private until ADR 0056's
//! Work 9 makes pages for this kind, whatever the request asks.
//!
//! **The cap.** Only checks that try the lane count against an account's cap; a batch item starts
//! at once and waits its turn in the batch queue. Every decision about an account's checks in
//! flight (a new request, a promotion from the queue) holds that account's advisory lock
//! ([`lock_account`]) for its transaction, so two requests at once never both take the last place.
//! A check that ends promotes the account's oldest queued check in the same transaction; the
//! worker's housekeeping promotes and expires the rest ([`promote_all`], [`expire_queued`]).
//!
//! **Two waits.** A check that is not running waits either for its account's cap
//! ([`Wait::Cap`]: the account has its cap of checks in flight, all of them running) or for room
//! in QED's cluster ([`Wait::Room`]: its own job, or one of its account's checks in flight, waits
//! for a place). Only the first ends a check, with `in_flight_cap`, [`QUEUED_SECS`] after it began
//! to wait; while one of the account's checks in flight waits for room, a queued check's deadline
//! moves on. A check waits for room as long as the cluster is full, like any run, and ends with
//! `no_room` only when the cluster refused its kernels for longer than the worker's limit of
//! waiting for room (`QED_ROOM_WAIT_SECS`).
//!
//! **Fair places.** A check's job is ranked among its account's: its priority is its path's
//! ([`LANE_PRIORITY`], [`BATCH_PRIORITY`]) plus the number of the account's checks on that path in
//! flight before it. Claims take the lowest priority first, so when the cluster is full the
//! accounts take places in turn: every account's first check, then every account's second.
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
    Code, JOB_KIND, KernelTime, Path, QUEUED_SECS, Refusal, Request, Serving, Via, Visibility,
    Wait, budget, defects,
};

/// The priority of an account's first check in flight that tries the lane:
/// [`jobs::INTERACTIVE_PRIORITY`], ahead of batch items among check jobs. Its later checks in flight
/// rank after every account's first ([`LANE_RANKS`]).
pub const LANE_PRIORITY: i32 = jobs::INTERACTIVE_PRIORITY;

/// How many ranks lane checks have: a lane check's priority stays below 0, so the room counts it
/// as a check, not as batch work.
pub const LANE_RANKS: i32 = 100;

/// The priority of an account's first batch item in flight: after every check that tries the
/// lane. Its later items rank after every account's first, up to [`BATCH_RANKS`].
pub const BATCH_PRIORITY: i32 = 100;

/// How many ranks batch items have; an account's items past that rank share the last one.
pub const BATCH_RANKS: i32 = 1000;

/// The cost class of a check job: `S` for one whose kernels get 30 s each, `L` for one that opted
/// in to the step limit, so that a worker keeps places for the first that the second cannot take.
pub fn job_class(kernel_time: KernelTime) -> &'static str {
    match kernel_time {
        KernelTime::Check => "S",
        KernelTime::Batch => "L",
    }
}

/// The priority of a check job on `path` with `ahead` of its account's checks on that path in
/// flight before it.
pub fn job_priority(path: Path, ahead: i64) -> i32 {
    let (base, ranks) = match path {
        Path::Lane => (LANE_PRIORITY, LANE_RANKS),
        Path::Batch => (BATCH_PRIORITY, BATCH_RANKS),
    };
    base + i32::try_from(ahead.max(0))
        .unwrap_or(i32::MAX)
        .min(ranks - 1)
}

/// An account's checks in flight that count against its cap: those that try the lane. Along the
/// partial index `export_checks_in_flight`.
pub const IN_FLIGHT_SQL: &str = "select count(*) from export_checks
     where owner_id = $1 and state = 'started' and via <> 'batch'";

/// Whether an account has a check queued over its cap. Along the partial index
/// `export_checks_queued`.
pub const QUEUED_SQL: &str = "select exists (select 1 from export_checks
     where owner_id = $1 and state = 'queued')";

/// An account's batch items in flight, up to the last rank. Along the partial index
/// `export_checks_batch_started`.
pub const BATCH_IN_FLIGHT_SQL: &str = "select count(*) from (select 1 from export_checks
     where owner_id = $1 and state = 'started' and via = 'batch' limit $2) ahead";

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
    /// The new source would exceed this account's daily upload budget.
    #[error("the check source exceeds the daily upload budget")]
    UploadBudget { limit: u64, used: u64 },
    /// Intake could not confirm the source bytes. The entire attempt must roll back.
    #[error("the check source could not be stored")]
    SourceUnavailable,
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

/// An account's limits on checks of submitted exports, as the owner set them in
/// `account_limits` and `limit_plans` (`qed-worker limits`; docs/operations.md, "Limits per
/// account").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `export_checks_in_flight`: its checks in flight that try the lane (4 on the `default` plan).
    pub in_flight_cap: i32,
    /// `kernel_seconds_past_30s_per_month`: its budget for `kernel_time: "batch"` (0 on the
    /// `default` plan).
    pub kernel_budget_secs: i64,
}

/// `account`'s limits, read with `conn` as `account_limits::effective` reads them but uncached:
/// the cap and the budget are decided under the account's lock, and a limit the owner raised holds
/// at once.
pub async fn limits(conn: &mut PgConnection, account: Uuid) -> Result<Limits, sqlx::Error> {
    use super::account_limits::{Limit, load};
    let l = load(&mut *conn, account).await?;
    Ok(Limits {
        in_flight_cap: i32::try_from(l.get(Limit::ExportChecksInFlight)).unwrap_or(i32::MAX),
        kernel_budget_secs: l.get(Limit::KernelSecondsPast30sPerMonth),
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
/// 4. A batch item starts at once, at batch priority, and waits its turn in the batch queue: the
///    cap does not hold it back and it never ends with `in_flight_cap` (decisions 1 and 12).
/// 5. A check that tries the lane starts below the account's cap when none of its checks is
///    queued before it; otherwise it is `queued` for [`QUEUED_SECS`] of waiting for the cap.
///
/// The check is private whatever the request says: ADR 0056's Work 9 makes the pages of this
/// kind, and until then nothing of it is public. A refusal makes no row; it is counted by code
/// ([`crate::export_check::intake_refusals`]). The surfaces send its code, message and next step as
/// they are.
pub async fn create(
    pool: &PgPool,
    serving: &Serving,
    request: &Request,
) -> Result<Created, CreateError> {
    let mut tx = pool.begin().await?;
    let created = create_in(&mut tx, serving, request).await?;
    tx.commit().await?;
    Ok(created)
}

/// Intake binds the request key or batch item before it commits this transaction.
pub(super) async fn create_in(
    tx: &mut Transaction<'_, Postgres>,
    serving: &Serving,
    request: &Request,
) -> Result<Created, CreateError> {
    let created = create_private(tx, serving, request).await;
    if let Err(CreateError::Refused(r)) = &created {
        crate::export_check::note_intake_refusal(r.code);
    }
    created
}

async fn create_private(
    tx: &mut Transaction<'_, Postgres>,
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
    let request = &Request {
        visibility: Visibility::Private,
        ..request.clone()
    };
    let Some(identities) = environment_identities(tx, &request.environment).await? else {
        return Err(CreateError::Refused(Refusal::off(&request.environment)));
    };
    let ids: Vec<&str> = identities.iter().map(String::as_str).collect();
    if let Some(record) = defects::gate(defects::RECORDS, &ids) {
        return Err(CreateError::Refused(defects::refusal(
            record,
            &request.environment,
        )));
    }
    lock_account(tx, request.owner).await?;
    let limits = limits(tx, request.owner).await?;
    if request.via == Via::Batch && request.kernel_time == KernelTime::Batch {
        let left = budget_left(tx, request.owner, limits).await?;
        if left < budget::RESERVATION_SECS {
            return Err(CreateError::Refused(Refusal::kernel_budget(
                left,
                budget::renews_at(Utc::now()),
            )));
        }
    }
    let stored = serde_json::to_value(request)
        .map_err(|e| CreateError::Invalid(format!("the request does not serialize: {e}")))?;
    let id = Uuid::new_v4();
    if request.via == Via::Batch {
        let ahead: i64 = sqlx::query_scalar(BATCH_IN_FLIGHT_SQL)
            .bind(request.owner)
            .bind(i64::from(BATCH_RANKS))
            .fetch_one(&mut **tx)
            .await?;
        let job = insert_job(tx, id, request, Path::Batch, ahead).await?;
        insert_check(tx, id, request, &stored, "started", Some(job)).await?;
        return Ok(Created::Started {
            id,
            path: Path::Batch,
        });
    }
    let in_flight: i64 = sqlx::query_scalar(IN_FLIGHT_SQL)
        .bind(request.owner)
        .fetch_one(&mut **tx)
        .await?;
    let waiting: bool = sqlx::query_scalar(QUEUED_SQL)
        .bind(request.owner)
        .fetch_one(&mut **tx)
        .await?;
    let created = if !waiting && in_flight < i64::from(limits.in_flight_cap) {
        let job = insert_job(tx, id, request, Path::Lane, in_flight).await?;
        insert_check(tx, id, request, &stored, "started", Some(job)).await?;
        Created::Started {
            id,
            path: Path::Lane,
        }
    } else {
        insert_check(tx, id, request, &stored, "queued", None).await?;
        let deadline: DateTime<Utc> =
            sqlx::query_scalar("select deadline from export_checks where id = $1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        Created::Queued { id, deadline }
    };
    Ok(created)
}

/// Queue the job of check `check` on `path`, ranked after `ahead` of its account's checks on that
/// path, in the class its kernel time asks for, which its payload names too.
async fn insert_job(
    tx: &mut PgConnection,
    check: Uuid,
    request: &Request,
    path: Path,
    ahead: i64,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "insert into jobs (kind, payload, priority, idempotency_key, max_attempts, cost_class)
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(JOB_KIND)
    // The class again, so that the worker knows the place it took without asking.
    .bind(json!({"check": check, "class": job_class(request.kernel_time)}))
    .bind(job_priority(path, ahead))
    .bind(format!("{JOB_KIND}:{check}"))
    .bind(MAX_ATTEMPTS)
    .bind(job_class(request.kernel_time))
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
    /// For an ended check, what its outcome asks of the requester; for one that waits, what its
    /// wait does ([`Wait::next_step`]).
    pub next_step: Option<String>,
    /// What a check that is not running waits for: `cap`, its account's cap on checks in flight,
    /// or `room`, a place in QED's cluster. `None` while it runs and once it ended.
    pub wait: Option<Wait>,
    /// Until when a queued check waits for its account's cap. It moves on while the wait is for
    /// room.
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
        "select c.id, c.environment_id, c.state, c.path, c.outcome, c.code, c.reason, c.next_step,
                c.deadline, c.run_id, c.verification_id, c.detail, c.created_at, c.started_at,
                c.ended_at,
                case
                    when c.state = 'started' and j.state = 'queued' then 'room'
                    when c.state = 'queued' and exists (
                        select 1 from export_checks s join jobs sj on sj.id = s.job_id
                        where s.owner_id = c.owner_id and s.state = 'started'
                          and s.via <> 'batch' and sj.state = 'queued') then 'room'
                    when c.state = 'queued' then 'cap'
                end as wait
         from export_checks c left join jobs j on j.id = c.job_id
         where c.id = $1 and c.owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    row.map(|r| {
        let wait = r
            .try_get::<Option<String>, _>("wait")?
            .as_deref()
            .and_then(Wait::parse);
        let next_step: Option<String> = r.try_get("next_step")?;
        Ok(Status {
            id: r.try_get("id")?,
            environment: r.try_get("environment_id")?,
            state: r.try_get("state")?,
            path: r.try_get("path")?,
            outcome: r.try_get("outcome")?,
            code: r.try_get("code")?,
            reason: r.try_get("reason")?,
            next_step: next_step.or_else(|| wait.map(Wait::next_step)),
            wait,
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
/// advisory kernels' backlog reads it ([`counted_backlog`]). Says how long the check took from its
/// request to its counted result, by the database's clock; `None` when the claim lost its job.
pub async fn mark_counted(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
) -> anyhow::Result<Option<std::time::Duration>> {
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
        return Ok(None);
    }
    let took: Option<f64> = sqlx::query_scalar(
        "update export_checks set counted_at = coalesce(counted_at, statement_timestamp()),
                updated_at = statement_timestamp()
         where id = $1 and job_id = $2 and state = 'started'
         returning extract(epoch from counted_at - created_at)::float8",
    )
    .bind(id)
    .bind(claim.job)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(took.map(|s| std::time::Duration::from_secs_f64(s.max(0.0))))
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
    if !hold(tx, claim).await? {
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
/// which started. A queued check is never a batch item. A check past its deadline that fits starts
/// too: the deadline ends a wait, never a check that has its place.
pub async fn promote(tx: &mut PgConnection, account: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    lock_account(tx, account).await?;
    let limits = limits(tx, account).await?;
    let in_flight: i64 = sqlx::query_scalar(IN_FLIGHT_SQL)
        .bind(account)
        .fetch_one(&mut *tx)
        .await?;
    let room = i64::from(limits.in_flight_cap) - in_flight;
    if room <= 0 {
        return Ok(Vec::new());
    }
    let queued: Vec<(Uuid, Value)> = sqlx::query_as(
        "select id, request from export_checks
         where owner_id = $1 and state = 'queued'
         order by created_at, id limit $2 for update skip locked",
    )
    .bind(account)
    .bind(room)
    .fetch_all(&mut *tx)
    .await?;
    let mut started = Vec::with_capacity(queued.len());
    for (ahead, (id, request)) in (in_flight..).zip(queued) {
        let Ok(request) = serde_json::from_value::<Request>(request) else {
            continue;
        };
        let job = insert_job(tx, id, &request, Path::Lane, ahead).await?;
        sqlx::query(
            "update export_checks set state = 'started', job_id = $2, deadline = null, path = $3,
                    updated_at = statement_timestamp()
             where id = $1 and state = 'queued'",
        )
        .bind(id)
        .bind(job)
        .bind(Path::Lane.as_str())
        .execute(&mut *tx)
        .await?;
        started.push(id);
    }
    Ok(started)
}

/// Start every queued check that now fits, for each account with one: what a check's end did not
/// start (a cap that was raised, an end in a transaction that rolled back). Says how many started.
pub async fn promote_all(pool: &PgPool) -> anyhow::Result<u64> {
    let accounts: Vec<Uuid> =
        sqlx::query_scalar("select distinct owner_id from export_checks where state = 'queued'")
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

/// What [`expire_queued`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Expired {
    /// Queued checks that ended with `in_flight_cap`: their account had its cap of checks in
    /// flight, all of them running, for their whole wait.
    pub ended: u64,
    /// Queued checks past their deadline whose account has a check in flight that waits for room:
    /// their wait is the cluster's, and their deadline moved on by [`QUEUED_SECS`].
    pub moved: u64,
}

/// End the queued checks whose deadline passed while their account's cap held them, with
/// `in_flight_cap`, naming the cap. A queued check past its deadline whose account has a check in
/// flight that waits for room keeps waiting, with its deadline [`QUEUED_SECS`] on: a busy cluster
/// never ends a check with `in_flight_cap`. One that now fits is left to [`promote`]. Each account is
/// decided in one transaction under its lock, and an ended check's reason, next step and detail
/// are written with its state.
pub async fn expire_queued(pool: &PgPool) -> anyhow::Result<Expired> {
    let accounts: Vec<Uuid> = sqlx::query_scalar(
        "select distinct owner_id from export_checks
         where state = 'queued' and deadline <= statement_timestamp()",
    )
    .fetch_all(pool)
    .await?;
    let mut done = Expired::default();
    for account in accounts {
        let mut tx = pool.begin().await?;
        lock_account(&mut tx, account).await?;
        let limits = limits(&mut tx, account).await?;
        let (in_flight, waiting_for_room): (i64, i64) = sqlx::query_as(
            "select count(*), count(*) filter (where j.state is distinct from 'running')
             from export_checks c left join jobs j on j.id = c.job_id
             where c.owner_id = $1 and c.state = 'started' and c.via <> 'batch'",
        )
        .bind(account)
        .fetch_one(&mut *tx)
        .await?;
        if waiting_for_room > 0 {
            done.moved += sqlx::query(
                "update export_checks
                 set deadline = statement_timestamp() + make_interval(secs => $2),
                     updated_at = statement_timestamp()
                 where owner_id = $1 and state = 'queued' and deadline <= statement_timestamp()",
            )
            .bind(account)
            .bind(QUEUED_SECS as f64)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        } else if in_flight >= i64::from(limits.in_flight_cap) {
            let cap = limits.in_flight_cap;
            let r = Refusal::in_flight_cap(cap);
            done.ended += sqlx::query(
                "update export_checks set state = 'ended', outcome = 'in_flight_cap',
                        code = 'in_flight_cap', reason = $2, next_step = $3, detail = $4,
                        deadline = null, ended_at = statement_timestamp(),
                        updated_at = statement_timestamp()
                 where owner_id = $1 and state = 'queued' and deadline <= statement_timestamp()",
            )
            .bind(account)
            .bind(&r.message)
            .bind(&r.next_step)
            .bind(json!({"in_flight_cap": cap}))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
    }
    Ok(done)
}

/// How many checks are open, by what they wait for and their path, for the metrics: `running`
/// (their job runs), `room` (their job, or a check of their account ahead of them, waits for a
/// place in the cluster) and `cap` (their account's cap holds them).
pub async fn open_counts(pool: &PgPool) -> Result<Vec<(String, String, i64)>, sqlx::Error> {
    sqlx::query_as(OPEN_COUNTS_SQL).fetch_all(pool).await
}

/// [`open_counts`]: one row for each wait and path, summed.
const OPEN_COUNTS_SQL: &str = "select wait, path, sum(n)::bigint from (with started as (
             select c.owner_id, c.via, coalesce(c.path, 'lane') as path, j.state as job
             from export_checks c join jobs j on j.id = c.job_id
             where c.state = 'started'
         ), room_bound as (
             select distinct owner_id from started where job = 'queued' and via <> 'batch'
         )
         select 'running', path, count(*) from started where job = 'running' group by path
         union all
         select 'room', path, count(*) from started where job = 'queued' group by path
         union all
         select case when r.owner_id is null then 'cap' else 'room' end, 'lane', count(*)
         from export_checks q left join room_bound r on r.owner_id = q.owner_id
         where q.state = 'queued'
         group by 1) counts (wait, path, n)
     group by wait, path order by wait, path";

/// Put check `id`'s job back under `claim` because QED's cluster had no room for its kernels:
/// settle the attempt's reservation with what its kernels used (`used_ms`), abandon its run, and
/// let `jobs::wait_for_room_claimed` queue the job again after a backoff without using an attempt.
/// The check stays `started` and waits for room. `None` when the claim lost its job.
#[allow(clippy::too_many_arguments)]
pub async fn wait_for_room(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    used_ms: &[u64],
    why: &str,
    refused_secs: i64,
    limit_secs: i64,
) -> anyhow::Result<Option<jobs::RoomWait>> {
    if settle(pool, claim, id, used_ms).await?.is_none() {
        return Ok(None);
    }
    jobs::wait_for_room_claimed(
        pool,
        claim.job,
        claim.worker,
        claim.locked_at,
        why,
        refused_secs,
        limit_secs,
    )
    .await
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
    .bind(Visibility::Private.as_str())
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
    record_with_entries(pool, claim, id, run, a, end, None).await
}
pub struct Registration<'a> {
    pub serving: &'a Serving,
    pub imports: Vec<crate::registry_entries::Import>,
    pub entries: Vec<crate::registry_entries::Entry>,
}

/// A passing private export and its new module commit together under the same job lock.
/// Failed registration must not leave a successful check without the promised entries.
pub async fn record_with_entries(
    pool: &PgPool,
    claim: Claim<'_>,
    id: Uuid,
    run: Uuid,
    a: &crate::attestation::Attestation,
    end: &End,
    registration: Option<Registration<'_>>,
) -> anyhow::Result<Option<Uuid>> {
    use crate::attestation::Subject;
    anyhow::ensure!(
        a.check_seal(),
        "the attestation of check {id} is not sealed"
    );
    let Subject::Export(subject) = &a.subject else {
        anyhow::bail!("the attestation of check {id} is not of the kind export");
    };
    anyhow::ensure!(
        subject.visibility == Visibility::Private,
        "check {id} would record a public run; this kind is private until ADR 0056's Work 9"
    );
    let mut tx = pool.begin().await?;
    if !hold(&mut tx, claim).await? {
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
    // Bind every resident placement to this job and run before publishing the seal.
    // These updates commit atomically with the verification and log append.
    let mut leases = Vec::new();
    for step in &a.steps {
        if let Some(value) = step.outputs.get("slot") {
            #[derive(serde::Deserialize)]
            struct Placement {
                lease: Uuid,
                generation: i64,
                pod: String,
            }
            let p: Placement = serde_json::from_value(value.clone())?;
            leases.push(super::slot_leases::Named {
                lease: super::slot_leases::Lease {
                    id: p.lease,
                    generation: p.generation,
                },
                step: step.name.clone(),
                pod: p.pod,
            });
        }
    }
    super::slot_leases::record(
        &mut tx,
        &super::slot_leases::Claim {
            job: claim.job,
            worker: claim.worker.to_owned(),
            locked_at: claim.locked_at,
            run,
        },
        &leases,
    )
    .await?;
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
    .bind(Visibility::Private.as_str())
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
    if !subject.imports.is_empty() {
        anyhow::ensure!(
            registration.is_some() || a.claim.result != crate::run::RunResult::Pass,
            "passing imported pair requires registration"
        );
        super::registry_entries::record_sealed_imports(
            &mut tx,
            vid,
            owner,
            &a.environment.id,
            &subject.imports,
        )
        .await?;
    }
    if let Some(Registration {
        serving,
        entries,
        imports,
    }) = registration
    {
        use crate::registry_entries::{ExportChecks, Import, Limits};
        let mut library = Vec::new();
        let mut roots = std::collections::BTreeSet::new();
        for i in &imports {
            match i {
                Import::Library(name) => {
                    if !library.contains(name) {
                        library.push(name.clone())
                    }
                }
                Import::Registry(hash) => {
                    roots.insert(hash.as_str());
                }
            }
        }
        let expected: std::collections::BTreeSet<_> =
            subject.imports.iter().map(|i| i.hash.as_str()).collect();
        anyhow::ensure!(
            serving.serves(&a.environment.id)
                && library == subject.library_modules
                && roots == expected
                && expected.len() == subject.imports.len()
                && a.claim.result == crate::run::RunResult::Pass
                && !entries.is_empty(),
            "private registration requires a passing, enabled export with matching imports"
        );
        let gate = ExportChecks::parse(&a.environment.id).map_err(anyhow::Error::msg)?;
        let module = super::registry_entries::NewModule {
            verification_id: vid,
            lean_module: subject.module.clone(),
            namespace: subject.namespace.clone(),
            entries,
            imports,
        };
        super::registry_entries::record_module(&mut tx, &gate, &Limits::INITIAL, &module).await?;
    }
    tx.commit().await?;
    Ok(Some(vid))
}

/// How `jobs::wait_for_room_claimed` words the end of a job that waited for room past its limit.
/// Only its last error tells: the trigger `jobs_room_wait_ends` (migration 0006) sets a job's
/// `room_waits` back to 0 as the job fails.
const ROOM_ENDED_LIKE: &str = "QED cannot retry within its limit of % spent waiting for room%";

/// End, as faults, the started checks whose job ended without ending them: a job that failed after
/// its last attempt, or one finished by hand. Each settles its reservation in full and starts the
/// account's queued checks. Says how many ended.
pub async fn end_lost(pool: &PgPool) -> anyhow::Result<u64> {
    let lost: Vec<(Uuid, Uuid, bool)> = sqlx::query_as(
        "select c.id, c.owner_id,
                coalesce(j.state = 'failed' and j.last_error like $1, false)
         from export_checks c join jobs j on j.id = c.job_id
         where c.state = 'started' and j.state in ('done', 'failed')",
    )
    .bind(ROOM_ENDED_LIKE)
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for (id, owner, no_room) in lost {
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
        let (code, reason, next_step) = if no_room {
            (
                Code::NoRoom,
                "QED's cluster had no room for this check's kernels within its limit of waiting for \
                 room. Nothing was judged.",
                "Send it again later. A check that faults is no verdict.",
            )
        } else {
            (
                Code::Fault,
                "QED could not finish the check: its worker stopped too often or failed",
                "Send it again. A check that faults is no verdict.",
            )
        };
        sqlx::query(
            "update export_checks set state = 'ended', outcome = 'fault', code = $2, reason = $3,
                    next_step = $4, ended_at = now(), updated_at = now()
             where id = $1",
        )
        .bind(id)
        .bind(code.as_str())
        .bind(reason)
        .bind(next_step)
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
