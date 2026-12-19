//! Counts of the registry, the repositories behind owners' pages, and the health of the queue.

use std::collections::HashMap;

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
    select p.id, p.slug, p.name, p.source_id, s.name as source_name, p.repo_url, p.homepage, p.licence,
           p.description, p.fields,
           coalesce(ps.verified + ps.conditional, 0)::bigint as theorems,
           coalesce(ps.conditional, 0)::bigint as conditional,
           ps.first_verified_at, ps.last_verified_at,
           (select b.commit from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_commit,
           (select b.toolchain from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_toolchain
    from projects p join sources s on s.id = p.source_id and p.visibility = 'public'
    left join web_project_stats ps on ps.project_id = p.id";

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
           and (similarity(slug, $1) > 0.2 or similarity(lower(name), lower($1)) > 0.2)
         order by greatest(similarity(slug, $1), similarity(lower(name), lower($1))) desc, slug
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
    /// Put back while the library replay of their environment is pending: a row in
    /// `library_replay_holds` whose `until` is still the job's `run_after`.
    pub held: i64,
    /// Due later for another reason: the backoff after a fault, a failed attempt or a wait for room.
    pub delayed: i64,
    /// Since when the oldest ready job has been due: its `run_after`, or its creation if later, as
    /// the worker's queue metrics count it.
    pub oldest_ready_since: Option<DateTime<Utc>>,
}

/// Runs by how they ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RunCounts {
    pub pass: i64,
    pub fail: i64,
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

/// Worker processes that started, as far as the job queue shows. No table records a start, so
/// each worker ID counts from its first claim that still names it: every worker process takes a
/// new ID, and a job keeps the ID of the worker that completed it or runs it now. A claim put back,
/// taken over or held again loses the ID, so a worker whose every claim went that way is missed,
/// and the counts are a lower bound.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkerStarts {
    pub last_hour: i64,
    pub last_day: i64,
    /// The first claim of each worker counted in `last_day`, newest first, at most
    /// [`WORKER_STARTS_SHOWN`].
    pub first_seen: Vec<DateTime<Utc>>,
}

/// Queued verify jobs by cost class. A job is held while the hold set its `run_after`
/// (`db::library_replay::hold_job`); a job claimed or put back since keeps the row but not the hold.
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

/// Runs that ended in the last day, by result, from `runs_finished`, with the runs under way and
/// the end of the last run with a result. A publication has no run of its own, so nothing is
/// counted twice.
const RUNS_SQL: &str = "select
            count(*) filter (where state = 'finished' and result = 'pass'
                             and finished_at > now() - interval '1 hour') as pass_hour,
            count(*) filter (where state = 'finished' and result = 'fail'
                             and finished_at > now() - interval '1 hour') as fail_hour,
            count(*) filter (where state = 'finished' and result = 'fault'
                             and finished_at > now() - interval '1 hour') as fault_hour,
            count(*) filter (where state = 'abandoned'
                             and finished_at > now() - interval '1 hour') as abandoned_hour,
            count(*) filter (where state = 'finished' and result = 'pass') as pass_day,
            count(*) filter (where state = 'finished' and result = 'fail') as fail_day,
            count(*) filter (where state = 'finished' and result = 'fault') as fault_day,
            count(*) filter (where state = 'abandoned') as abandoned_day,
            (select count(*) from runs where state = 'running') as running,
            (select max(finished_at) from runs where state = 'finished') as last_finished_at
     from runs where finished_at > now() - interval '1 day'";

#[derive(FromRow)]
struct RunRow {
    pass_hour: i64,
    fail_hour: i64,
    fault_hour: i64,
    abandoned_hour: i64,
    pass_day: i64,
    fail_day: i64,
    fault_day: i64,
    abandoned_day: i64,
    running: i64,
    last_finished_at: Option<DateTime<Utc>>,
}

/// Each worker ID seen in the last day: its first and last claim that still name it, and whether
/// the first is within the last hour or day. One scan of `jobs` serves the list of workers and the
/// starts.
const WORKERS_SQL: &str = "select locked_by, first_seen, last_seen,
            first_seen > now() - interval '1 hour' as started_last_hour,
            first_seen > now() - interval '1 day' as started_last_day
     from (select locked_by, min(locked_at) as first_seen, max(locked_at) as last_seen
           from jobs where locked_by is not null and locked_at is not null
           group by locked_by) w
     where last_seen > now() - interval '1 day'
     order by last_seen desc, locked_by";

#[derive(FromRow)]
struct SeenWorker {
    locked_by: String,
    first_seen: DateTime<Utc>,
    last_seen: DateTime<Utc>,
    started_last_hour: bool,
    started_last_day: bool,
}

/// The workers that held jobs in the last day, last claim first, at most 20, and the starts.
fn workers_and_starts(seen: &[SeenWorker]) -> (Vec<(String, DateTime<Utc>)>, WorkerStarts) {
    let workers = seen
        .iter()
        .take(20)
        .map(|w| (w.locked_by.clone(), w.last_seen))
        .collect();
    let mut first_seen: Vec<DateTime<Utc>> = seen
        .iter()
        .filter(|w| w.started_last_day)
        .map(|w| w.first_seen)
        .collect();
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
    let r: RunRow = sqlx::query_as(RUNS_SQL).fetch_one(pool).await?;
    let runs = Runs {
        last_hour: RunCounts {
            pass: r.pass_hour,
            fail: r.fail_hour,
            fault: r.fault_hour,
            abandoned: r.abandoned_hour,
        },
        last_day: RunCounts {
            pass: r.pass_day,
            fail: r.fail_day,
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
        "select max(finished_at) from verifications where visibility = 'public'",
    )
    .fetch_one(pool)
    .await?;
    let verifications_last_day: i64 = sqlx::query_scalar(
        "select count(*) from verifications where visibility = 'public' and finished_at > now() - interval '1 day'",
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
        runs,
        worker_starts,
    })
}

/// For each environment of `$1`: the environment image that its last run to end with a result in
/// the last day mounted, from that run's attestation. A run mounts the image the worker pins for
/// its environment now.
const LAST_IMAGE_SQL: &str = "select e.environment_id,
            v.attestation #>> '{environment,images,environment}' as image
     from unnest($1::text[]) as e(environment_id)
     cross join lateral (
        select r.verification_id from runs r
        where r.environment_id = e.environment_id and r.state = 'finished'
          and r.finished_at > now() - interval '1 day' and r.verification_id is not null
        order by r.finished_at desc limit 1) r
     join verifications v on v.id = r.verification_id";

/// Verify jobs held for a library replay now, by environment, as [`VERIFY_SQL`] counts them held.
const HELD_SQL: &str = "select h.environment_id, count(*) as held
     from library_replay_holds h join jobs j on j.id = h.job_id and j.run_after = h.until
     where j.state = 'queued' and j.kind = 'verify' and j.run_after > now()
     group by h.environment_id";

/// What tells whether the worker still uses a library image: replay rows are never removed, so
/// the status lists images the worker pinned once and pins no more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayUse {
    /// Environment → the digest of the image its last run in the last day mounted.
    pub last_image: HashMap<String, String>,
    /// Environment → verify jobs held for a library replay now.
    pub held: HashMap<String, i64>,
}

/// One library replay as the status lists it, for [`ReplayUse::in_use`].
#[derive(Debug, Clone, Copy)]
pub struct ListedReplay<'a> {
    pub environment: &'a str,
    pub image_sha256: &'a str,
    /// When a root under the image's current key last changed.
    pub updated_at: DateTime<Utc>,
}

impl ReplayUse {
    /// Whether the worker still uses each replay's image: the last run of its environment in the
    /// last day mounted it, or verify jobs of the environment are held for a replay and this is the
    /// environment's image whose roots changed last (a pending replay changes them; held jobs
    /// never run, so no run mounts its image). An image the worker no longer pins is neither.
    pub fn in_use(&self, replays: &[ListedReplay<'_>]) -> Vec<bool> {
        replays
            .iter()
            .map(|r| {
                let mounted =
                    self.last_image.get(r.environment).map(String::as_str) == Some(r.image_sha256);
                let holds = self.held.get(r.environment).is_some_and(|n| *n > 0)
                    && !replays.iter().any(|o| {
                        o.environment == r.environment
                            && (o.updated_at, o.image_sha256) > (r.updated_at, r.image_sha256)
                    });
                mounted || holds
            })
            .collect()
    }
}

/// What [`ReplayUse`] needs for the replays of `environments`.
pub async fn replay_use(pool: &PgPool, environments: &[String]) -> Result<ReplayUse, sqlx::Error> {
    let images: Vec<(String, Option<String>)> = sqlx::query_as(LAST_IMAGE_SQL)
        .bind(environments)
        .fetch_all(pool)
        .await?;
    let held: Vec<(String, i64)> = sqlx::query_as(HELD_SQL).fetch_all(pool).await?;
    Ok(ReplayUse {
        last_image: images
            .into_iter()
            .filter_map(|(env, image)| {
                let digest = crate::library_replay::image_sha256(image.as_deref()?)?;
                Some((env, digest.to_string()))
            })
            .collect(),
        held: held.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests;
