//! Counts of the registry, the repositories behind owners' pages, and the health of the queue.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// Counts for the home page, read from the database.
#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct Counts {
    pub verified: i64,
    pub conditional: i64,
    pub verifications: i64,
    pub log_entries: i64,
    pub pending_candidates: i64,
    /// True when any verification in the database is a development fixture.
    pub has_fixtures: bool,
    /// When the summary views behind these counts were computed.
    pub counted_at: Option<DateTime<Utc>>,
}

/// The counts the home page and the status JSON show. Listed theorems, verifications
/// and candidates come from the summary views; the log size is read live.
pub async fn counts(pool: &PgPool) -> Result<Counts, sqlx::Error> {
    sqlx::query_as(
        "select
            coalesce((select sum(verified) from web_project_stats), 0)::bigint as verified,
            coalesce((select sum(conditional) from web_project_stats), 0)::bigint as conditional,
            coalesce((select verifications from web_registry_stats), 0) as verifications,
            coalesce((select max(seq) from log_entries), 0) as log_entries,
            coalesce((select sum(candidates) from web_candidate_stats where state in ('new', 'queued', 'running')), 0)::bigint
              as pending_candidates,
            exists (select 1 from verifications where attestation->>'fixture' = 'true') as has_fixtures,
            (select refreshed_at from web_registry_stats) as counted_at",
    )
    .fetch_one(pool)
    .await
}

/// Verified results for the hero. Development fixtures are never proof evidence.
/// Production refuses fixture databases, so its count uses the existing summary.
pub async fn verified_results(pool: &PgPool, counts: &Counts) -> Result<i64, sqlx::Error> {
    if !counts.has_fixtures {
        return Ok(counts.verified);
    }
    sqlx::query_scalar(
        "select count(*) from theorems t
         join projects p on p.id = t.project_id
         join verifications v on v.id = t.latest_verification_id
         where t.status = 'verified' and t.visibility = 'public' and p.visibility = 'public'
           and v.visibility = 'public' and v.attestation->>'fixture' is distinct from 'true'",
    )
    .fetch_one(pool)
    .await
}

/// A project with its listed theorems and latest build, as an owner's page counts them.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Project {
    pub id: Uuid,
    pub slug: String,
    /// The address its pages are built from ([`crate::address`]).
    pub address: String,
    pub name: String,
    pub source_id: String,
    pub source_name: String,
    pub repo_url: Option<String>,
    pub homepage: Option<String>,
    pub licence: Option<String>,
    pub description: Option<String>,
    pub fields: Vec<String>,
    pub theorems: i64,
    pub conditional: i64,
    pub first_verified_at: Option<DateTime<Utc>>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub latest_commit: Option<String>,
    pub latest_toolchain: Option<String>,
}

pub(crate) const PROJECT_SELECT: &str = "
    select p.id, p.slug, p.address, p.name, p.source_id, s.name as source_name, p.repo_url, p.homepage, p.licence,
           p.description, p.fields,
           coalesce(ps.verified + ps.conditional, 0)::bigint as theorems,
           coalesce(ps.conditional, 0)::bigint as conditional,
           ps.first_verified_at, ps.last_verified_at,
           (select b.commit from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_commit,
           (select b.toolchain from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_toolchain
    from projects p join sources s on s.id = p.source_id and p.visibility = 'public'
    left join web_project_stats ps on ps.project_id = p.id";

/// The public project `id`.
pub async fn project(pool: &PgPool, id: Uuid) -> Result<Option<Project>, sqlx::Error> {
    sqlx::query_as(&format!("{PROJECT_SELECT} where p.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// The id of the public project at `address`, read through `projects_address`.
pub async fn project_at(pool: &PgPool, address: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("select id from projects where address = $1 and visibility = 'public'")
        .bind(address)
        .fetch_optional(pool)
        .await
}

/// The public projects whose pages QED indexes, as a query with the keyset bounds
/// `$1 <= address < $3` (`$3` null for no upper bound) and the row limit `$2`. A project page is
/// indexed when it lists a theorem: a public one with a listed status. The scan walks
/// `projects_address` in order and tests each project with one probe of
/// `web_theorems_project_name`, so a page costs in proportion to its size.
const INDEXED_ADDRESSES: &str = "
    select p.address from projects p
    where p.visibility = 'public' and p.address >= $1 and (p.address < $3 or $3 is null)
      and exists (select 1 from theorems t
                  where t.project_id = p.id and t.visibility = 'public'
                    and t.status in ('verified', 'conditional'))
    order by p.address limit $2";

/// The addresses of the project pages QED indexes, from `from` up to but not including `to`, at
/// most `limit`, in address order: the project sitemap shards.
pub async fn indexed_addresses(
    pool: &PgPool,
    from: &str,
    to: Option<&str>,
    limit: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(INDEXED_ADDRESSES)
        .bind(from)
        .bind(limit)
        .bind(to)
        .fetch_all(pool)
        .await
}

/// The first address of each project sitemap shard of `size` projects, for the sitemap index.
pub async fn indexed_address_bounds(pool: &PgPool, size: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "select address from (
             select address, row_number() over (order by address) as n
             from ({INDEXED_ADDRESSES}) a
         ) x where n % $4 = 1 order by address"
    ))
    .bind("")
    .bind(i64::MAX)
    .bind(None::<&str>)
    .bind(size.max(1))
    .fetch_all(pool)
    .await
}

/// The addresses of the public Lake projects in the repository of project `id`, itself
/// included, in order: the repository's own project, then its directories (`repo_key`
/// `{repository}//{dir}`). Empty for a project without a repository key. Reads
/// `web_projects_repository`.
pub async fn repository_projects(pool: &PgPool, id: Uuid) -> Result<Vec<String>, sqlx::Error> {
    let mut found: Vec<String> = sqlx::query_scalar(REPOSITORY_PROJECTS_SQL)
        .bind(id)
        .fetch_all(pool)
        .await?;
    found.sort();
    Ok(found)
}

const REPOSITORY_PROJECTS_SQL: &str = "
    select p.address from projects me
    join projects p on split_part(p.repo_key, '//', 1) = split_part(me.repo_key, '//', 1)
    where me.id = $1 and me.repo_key is not null and p.repo_key is not null
      and p.visibility = 'public'";

/// The plan of [`repository_projects`] for project `id`, as JSON text, for the performance tests.
pub async fn plan_repository_projects(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
) -> Result<String, sqlx::Error> {
    let plan = sqlx::query_scalar::<_, serde_json::Value>(&format!(
        "explain (format json) {REPOSITORY_PROJECTS_SQL}"
    ))
    .bind(id)
    .fetch_one(conn)
    .await?;
    Ok(plan.to_string())
}

/// The public project slug that `slug` names in any letter case, so that `Mathlib` finds `mathlib`.
pub async fn project_any_case(pool: &PgPool, slug: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select slug from projects where lower(slug) = lower($1) and visibility = 'public'
         order by slug = $1 desc limit 1",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// Up to `n` project slugs that look like `slug`, closest first.
pub async fn project_suggestions(
    pool: &PgPool,
    slug: &str,
    n: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select slug from projects
         where visibility = 'public'
           and (public.similarity(slug, $1) > 0.2 or public.similarity(lower(name), lower($1)) > 0.2)
         order by greatest(public.similarity(slug, $1), public.similarity(lower(name), lower($1))) desc, slug
         limit $2",
    )
    .bind(slug)
    .bind(n)
    .fetch_all(pool)
    .await
}

/// Listed theorems per field and top-level field, for `/api/v1/fields`.
pub async fn field_counts(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    super::stats::fields(pool).await
}

/// The queue and the workers, for `/api/v1/status`.
#[derive(Debug, Clone, Serialize)]
pub struct QueueHealth {
    pub jobs: Vec<(String, String, i64)>,
    pub oldest_queued: Option<DateTime<Utc>>,
    pub workers: Vec<(String, DateTime<Utc>)>,
    pub failed_last_day: i64,
    pub candidates: Vec<(String, i64)>,
    pub last_verification: Option<DateTime<Utc>>,
    pub verifications_last_day: i64,
    pub last_head_at: Option<DateTime<Utc>>,
    /// Queued verify jobs of each cost class that has one, by when they can be claimed.
    pub verify: Vec<VerifyClass>,
    /// The verify jobs among them that a person waits for.
    pub interactive: InteractiveReady,
    /// Runs of every visibility, by how they ended.
    pub runs: Runs,
    pub worker_starts: WorkerStarts,
}

/// The queued verify jobs of one cost class.
#[derive(Debug, Clone, PartialEq, Eq, FromRow, Serialize)]
pub struct VerifyClass {
    pub cost_class: String,
    /// Due now: their `run_after` has passed.
    pub ready: i64,
    /// Put back while the library replay of their environment was pending (ADR 0048): a row in
    /// `library_replay_holds` whose `until` is still the job's `run_after`. QED holds no new job
    /// (ADR 0058), and a worker that starts makes these due.
    pub held: i64,
    /// Due later for another reason: the backoff after a fault, a failed attempt or a wait for room.
    pub delayed: i64,
    /// Since when the oldest ready job has been due: its `run_after`, or its creation if later, as
    /// the worker's queue metrics count it.
    pub oldest_ready_since: Option<DateTime<Utc>>,
}

/// The verify jobs due now that a person waits for: those at a priority below zero
/// ([`crate::db::jobs::INTERACTIVE_PRIORITY`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, FromRow, Serialize)]
pub struct InteractiveReady {
    pub ready: i64,
    /// As [`VerifyClass::oldest_ready_since`].
    pub oldest_ready_since: Option<DateTime<Utc>>,
}

/// Runs by how they ended. A private run's verdict is not counted on its own, so the counts say
/// nothing of how a private batch went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RunCounts {
    /// Runs of every visibility that ended with a pass, a fail or a fault.
    pub ended: i64,
    /// Public runs that passed.
    pub public_pass: i64,
    /// Public runs that failed.
    pub public_fail: i64,
    /// Runs of every visibility that ended with a fault: a check that could not run.
    pub fault: i64,
    /// Cut off without a result: the worker stopped, lost the job's lease or put the job back.
    pub abandoned: i64,
}

/// Runs of every visibility. Counts and times only: a private run is never named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Runs {
    pub last_hour: RunCounts,
    pub last_day: RunCounts,
    /// Runs under way now.
    pub running: i64,
    /// When the last run of any visibility ended with a pass, a fail or a fault.
    pub last_finished_at: Option<DateTime<Utc>>,
}

/// The most worker start times the status lists.
pub const WORKER_STARTS_SHOWN: usize = 100;

/// Worker processes that started, as far as the last day's claims show. No table records a start,
/// so each worker ID counts from its first claim in the last day that still names it: every worker
/// process takes a new ID, and a job keeps the ID of the worker that completed it or runs it now.
/// Only the last day's claims are read, so a worker running since before the day counts in
/// `last_day` too. A claim put back, taken over or held again loses the ID, so a worker whose every
/// claim went that way is missed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkerStarts {
    pub last_hour: i64,
    pub last_day: i64,
    /// The first claim in the last day of each worker counted in `last_day`, newest first, at most
    /// [`WORKER_STARTS_SHOWN`].
    pub first_seen: Vec<DateTime<Utc>>,
}

/// Queued verify jobs by cost class. A job is held while the hold set its `run_after` (the
/// worker's replay loop did until ADR 0058); a job claimed or put back since keeps the row but not
/// the hold.
const VERIFY_SQL: &str = "select j.cost_class,
            count(*) filter (where j.run_after <= now()) as ready,
            count(*) filter (where j.run_after > now() and h.job_id is not null) as held,
            count(*) filter (where j.run_after > now() and h.job_id is null) as delayed,
            min(greatest(j.created_at, j.run_after)) filter (where j.run_after <= now())
                as oldest_ready_since
     from jobs j
     left join library_replay_holds h on h.job_id = j.id and h.until = j.run_after
     where j.state = 'queued' and j.kind = 'verify'
     group by j.cost_class order by j.cost_class";

/// The interactive verify jobs due now, along `jobs_interactive_ready` (migration 0441): its cost
/// follows these few jobs and not the batch backlog.
const INTERACTIVE_SQL: &str = "select count(*) as ready,
            min(greatest(created_at, run_after)) as oldest_ready_since
     from jobs
     where state = 'queued' and kind = 'verify' and priority < 0 and run_after <= now()";

/// Runs that ended in the last day, by result, from `runs_finished`, with the runs under way and
/// the end of the last run with a result. A publication has no run of its own, so nothing is
/// counted twice.
const RUNS_SQL: &str = "select
            count(*) filter (where state = 'finished'
                             and finished_at > now() - interval '1 hour') as ended_hour,
            count(*) filter (where state = 'finished' and result = 'pass' and visibility = 'public'
                             and finished_at > now() - interval '1 hour') as public_pass_hour,
            count(*) filter (where state = 'finished' and result = 'fail' and visibility = 'public'
                             and finished_at > now() - interval '1 hour') as public_fail_hour,
            count(*) filter (where state = 'finished' and result = 'fault'
                             and finished_at > now() - interval '1 hour') as fault_hour,
            count(*) filter (where state = 'abandoned'
                             and finished_at > now() - interval '1 hour') as abandoned_hour,
            count(*) filter (where state = 'finished') as ended_day,
            count(*) filter (where state = 'finished' and result = 'pass'
                             and visibility = 'public') as public_pass_day,
            count(*) filter (where state = 'finished' and result = 'fail'
                             and visibility = 'public') as public_fail_day,
            count(*) filter (where state = 'finished' and result = 'fault') as fault_day,
            count(*) filter (where state = 'abandoned') as abandoned_day,
            (select count(*) from runs where state = 'running') as running,
            (select max(finished_at) from runs where state = 'finished') as last_finished_at
     from runs where finished_at > now() - interval '1 day'";

#[derive(FromRow)]
struct RunRow {
    ended_hour: i64,
    public_pass_hour: i64,
    public_fail_hour: i64,
    fault_hour: i64,
    abandoned_hour: i64,
    ended_day: i64,
    public_pass_day: i64,
    public_fail_day: i64,
    fault_day: i64,
    abandoned_day: i64,
    running: i64,
    last_finished_at: Option<DateTime<Utc>>,
}

/// Each worker ID with a claim in the last day: its first and last claim in the day that still
/// name it, and whether the first is within the last hour. One scan of `jobs` that keeps only the
/// last day's claims, as the list of workers read it before, serves the workers and the starts.
const WORKERS_SQL: &str =
    "select locked_by, min(locked_at) as first_seen, max(locked_at) as last_seen,
            min(locked_at) > now() - interval '1 hour' as started_last_hour
     from jobs where locked_by is not null and locked_at > now() - interval '1 day'
     group by locked_by
     order by last_seen desc, locked_by";

#[derive(FromRow)]
struct SeenWorker {
    locked_by: String,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    started_last_hour: bool,
}

/// The workers that held jobs in the last day, last claim first, at most 20, and the starts.
fn workers_and_starts(seen: &[SeenWorker]) -> (Vec<(String, DateTime<Utc>)>, WorkerStarts) {
    let workers = seen
        .iter()
        .take(20)
        .map(|w| (w.locked_by.clone(), w.last_seen))
        .collect();
    let mut first_seen: Vec<DateTime<Utc>> = seen.iter().map(|w| w.first_seen).collect();
    first_seen.sort_unstable_by(|a, b| b.cmp(a));
    let starts = WorkerStarts {
        last_hour: seen.iter().filter(|w| w.started_last_hour).count() as i64,
        last_day: first_seen.len() as i64,
        first_seen: first_seen.into_iter().take(WORKER_STARTS_SHOWN).collect(),
    };
    (workers, starts)
}

/// Queue state: jobs by kind and state, the oldest queued job, the workers that hold jobs, the
/// verify jobs by readiness, the runs by result and the worker starts.
pub async fn queue(pool: &PgPool) -> Result<QueueHealth, sqlx::Error> {
    let jobs: Vec<(String, String, i64)> = sqlx::query_as(
        "select kind, state, count(*) from jobs group by kind, state order by kind, state",
    )
    .fetch_all(pool)
    .await?;
    let oldest_queued: Option<DateTime<Utc>> =
        sqlx::query_scalar("select min(run_after) from jobs where state = 'queued'")
            .fetch_one(pool)
            .await?;
    let seen: Vec<SeenWorker> = sqlx::query_as(WORKERS_SQL).fetch_all(pool).await?;
    let (workers, worker_starts) = workers_and_starts(&seen);
    let verify: Vec<VerifyClass> = sqlx::query_as(VERIFY_SQL).fetch_all(pool).await?;
    let interactive: InteractiveReady = sqlx::query_as(INTERACTIVE_SQL).fetch_one(pool).await?;
    let r: RunRow = sqlx::query_as(RUNS_SQL).fetch_one(pool).await?;
    let runs = Runs {
        last_hour: RunCounts {
            ended: r.ended_hour,
            public_pass: r.public_pass_hour,
            public_fail: r.public_fail_hour,
            fault: r.fault_hour,
            abandoned: r.abandoned_hour,
        },
        last_day: RunCounts {
            ended: r.ended_day,
            public_pass: r.public_pass_day,
            public_fail: r.public_fail_day,
            fault: r.fault_day,
            abandoned: r.abandoned_day,
        },
        running: r.running,
        last_finished_at: r.last_finished_at,
    };
    let failed_last_day: i64 = sqlx::query_scalar(
        "select count(*) from jobs where state = 'failed' and updated_at > now() - interval '1 day'",
    )
    .fetch_one(pool)
    .await?;
    let candidates: Vec<(String, i64)> =
        sqlx::query_as(
            "select state, count(*) from candidates where visibility = 'public' group by state order by state",
        )
            .fetch_all(pool)
            .await?;
    let last_verification: Option<DateTime<Utc>> = sqlx::query_scalar(
        "select max(finished_at) from verifications where visibility = 'public' and kind is distinct from 'export'",
    )
    .fetch_one(pool)
    .await?;
    let verifications_last_day: i64 = sqlx::query_scalar(
        "select count(*) from verifications where visibility = 'public' and kind is distinct from 'export' and finished_at > now() - interval '1 day'",
    )
    .fetch_one(pool)
    .await?;
    let last_head_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("select max(created_at) from log_heads")
            .fetch_one(pool)
            .await?;
    Ok(QueueHealth {
        jobs,
        oldest_queued,
        workers,
        failed_last_day,
        candidates,
        last_verification,
        verifications_last_day,
        last_head_at,
        verify,
        interactive,
        runs,
        worker_starts,
    })
}

#[cfg(test)]
mod tests;
