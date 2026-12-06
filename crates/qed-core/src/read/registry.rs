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
}

/// Queue state: jobs by kind and state, the oldest queued job, the workers that hold jobs.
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
    let workers: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "select locked_by, max(locked_at) from jobs
         where locked_by is not null and locked_at > now() - interval '1 day'
         group by locked_by order by 2 desc limit 20",
    )
    .fetch_all(pool)
    .await?;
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
    })
}
