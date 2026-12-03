//! Sources, projects, builds, counts and the health of the queue.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// Counts for the home page, read from the database.
#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct Counts {
    pub verified: i64,
    pub conditional: i64,
    pub projects: i64,
    pub sources: i64,
    pub verifications: i64,
    pub log_entries: i64,
    pub pending_candidates: i64,
    /// True when any verification in the database is a development fixture.
    pub has_fixtures: bool,
    /// When the summary views behind these counts were computed.
    pub counted_at: Option<DateTime<Utc>>,
}

/// The counts the home page and `/status` show. Listed theorems, projects, sources, verifications
/// and candidates come from the summary views; the log size is read live.
pub async fn counts(pool: &PgPool) -> Result<Counts, sqlx::Error> {
    sqlx::query_as(
        "select
            coalesce((select sum(verified) from web_project_stats), 0)::bigint as verified,
            coalesce((select sum(conditional) from web_project_stats), 0)::bigint as conditional,
            (select count(*) from web_project_stats) as projects,
            (select count(distinct p.source_id) from web_project_stats s join projects p on p.id = s.project_id) as sources,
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

/// A source with its listed theorems and its candidates by state.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: Option<String>,
    pub licence: Option<String>,
    pub description: Option<String>,
    pub theorems: i64,
    pub projects: i64,
    pub candidates: i64,
    pub candidates_pending: i64,
    pub candidates_verified: i64,
    pub candidates_failed: i64,
    pub last_verified_at: Option<DateTime<Utc>>,
}

const SOURCE_SELECT: &str = "
    select s.id, s.name, s.kind, s.url, s.licence, s.description,
      coalesce((select sum(ps.verified + ps.conditional) from web_project_stats ps
                join projects p on p.id = ps.project_id where p.source_id = s.id), 0)::bigint as theorems,
      (select count(*) from projects p where p.source_id = s.id and p.visibility = 'public') as projects,
      coalesce((select sum(c.candidates) from web_candidate_stats c where c.source_id = s.id), 0)::bigint as candidates,
      coalesce((select sum(c.candidates) from web_candidate_stats c
                where c.source_id = s.id and c.state in ('new', 'queued', 'running')), 0)::bigint as candidates_pending,
      coalesce((select sum(c.candidates) from web_candidate_stats c
                where c.source_id = s.id and c.state = 'verified'), 0)::bigint as candidates_verified,
      coalesce((select sum(c.candidates) from web_candidate_stats c
                where c.source_id = s.id and c.state in ('failed', 'fault')), 0)::bigint as candidates_failed,
      (select max(ps.last_verified_at) from web_project_stats ps
        join projects p on p.id = ps.project_id where p.source_id = s.id) as last_verified_at
    from sources s";

/// Every source, those with listed theorems first.
pub async fn sources(pool: &PgPool) -> Result<Vec<Source>, sqlx::Error> {
    let sql = format!("select * from ({SOURCE_SELECT}) x order by theorems desc, name");
    sqlx::query_as(&sql).fetch_all(pool).await
}

/// One source.
pub async fn source(pool: &PgPool, id: &str) -> Result<Option<Source>, sqlx::Error> {
    let sql = format!("{SOURCE_SELECT} where s.id = $1");
    sqlx::query_as(&sql).bind(id).fetch_optional(pool).await
}

/// A project with its listed theorems and latest build.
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

const PROJECT_SELECT: &str = "
    select p.id, p.slug, p.name, p.source_id, s.name as source_name, p.repo_url, p.homepage, p.licence,
           p.description, p.fields,
           coalesce(ps.verified + ps.conditional, 0)::bigint as theorems,
           coalesce(ps.conditional, 0)::bigint as conditional,
           ps.first_verified_at, ps.last_verified_at,
           (select b.commit from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_commit,
           (select b.toolchain from builds b where b.project_id = p.id and b.visibility = 'public' order by b.created_at desc limit 1) as latest_toolchain
    from projects p join sources s on s.id = p.source_id and p.visibility = 'public'
    left join web_project_stats ps on ps.project_id = p.id";

/// Projects with at least one listed theorem, largest first, optionally of one source.
pub async fn projects(pool: &PgPool, source: Option<&str>) -> Result<Vec<Project>, sqlx::Error> {
    let sql = format!(
        "select * from ({PROJECT_SELECT} where ($1::text is null or p.source_id = $1)) x
         where theorems > 0 order by theorems desc, name"
    );
    sqlx::query_as(&sql).bind(source).fetch_all(pool).await
}

/// One project by slug, whether or not it has listed theorems.
pub async fn project(pool: &PgPool, slug: &str) -> Result<Option<Project>, sqlx::Error> {
    let sql = format!("{PROJECT_SELECT} where p.slug = $1");
    sqlx::query_as(&sql).bind(slug).fetch_optional(pool).await
}

/// A project by slug in any letter case, so that `Mathlib` finds `mathlib`.
pub async fn project_any_case(pool: &PgPool, slug: &str) -> Result<Option<Project>, sqlx::Error> {
    if let Some(p) = project(pool, slug).await? {
        return Ok(Some(p));
    }
    let exact: Option<String> = sqlx::query_scalar(
        "select slug from projects where lower(slug) = lower($1) and visibility = 'public' limit 1",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await?;
    match exact {
        Some(s) => project(pool, &s).await,
        None => Ok(None),
    }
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

/// A build of a project at one commit, with its verifications.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Build {
    pub id: Uuid,
    pub commit: String,
    pub toolchain: String,
    pub environment_id: Option<String>,
    pub manifest_sha256: Option<String>,
    pub created_at: DateTime<Utc>,
    pub packages: Option<serde_json::Value>,
    pub image_digest: Option<String>,
}

/// The builds of a project, newest first.
pub async fn builds(
    pool: &PgPool,
    project_id: Uuid,
    limit: i64,
) -> Result<Vec<Build>, sqlx::Error> {
    sqlx::query_as(
        "select b.id, b.commit, b.toolchain, b.environment_id, b.manifest_sha256, b.created_at, e.packages, e.image_digest
         from builds b left join environments e on e.id = b.environment_id
         where b.project_id = $1 and b.visibility = 'public' order by b.created_at desc limit $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// A build by commit, or by the first 7 or more hexadecimal digits of one, in either letter case.
/// When a prefix fits several builds, the newest answers. Anything else matches only a commit
/// spelled exactly so: a `%` or `_` is never a wildcard.
pub async fn build(
    pool: &PgPool,
    project_id: Uuid,
    commit: &str,
) -> Result<Option<Build>, sqlx::Error> {
    let hex = commit.len() >= 7 && commit.bytes().all(|c| c.is_ascii_hexdigit());
    let prefix = hex.then(|| format!("{}%", commit.to_ascii_lowercase()));
    sqlx::query_as(
        "select b.id, b.commit, b.toolchain, b.environment_id, b.manifest_sha256, b.created_at, e.packages, e.image_digest
         from builds b left join environments e on e.id = b.environment_id
         where b.project_id = $1 and b.visibility = 'public'
           and (b.commit = $2 or b.commit like $3)
         order by b.created_at desc limit 1",
    )
    .bind(project_id)
    .bind(commit)
    .bind(prefix)
    .fetch_optional(pool)
    .await
}

/// Verifications of a build.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct BuildRun {
    pub id: Uuid,
    pub result: String,
    pub reason: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub kernels: serde_json::Value,
    /// The declarations the run recorded; `None` when the caller did not ask to count them.
    pub declarations: Option<i64>,
    pub log_seq: Option<i64>,
    /// True for a development fixture.
    pub fixture: bool,
}

/// The public runs of one build, newest first: at most `limit`, or every one with `None`. A run of
/// Mathlib records hundreds of thousands of declarations, so they are counted only when `count`
/// says so.
pub async fn build_runs(
    pool: &PgPool,
    build_id: Uuid,
    limit: Option<i64>,
    count: bool,
) -> Result<Vec<BuildRun>, sqlx::Error> {
    sqlx::query_as(
        "select v.id, v.result, v.reason, v.started_at, v.finished_at, v.kernels,
                case when $3 then (select count(*) from declarations d where d.verification_id = v.id)
                end as declarations,
                le.seq as log_seq, (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture
         from verifications v left join log_entries le on le.verification_id = v.id
         where v.build_id = $1 and v.visibility = 'public' order by v.finished_at desc, v.id desc
         limit $2",
    )
    .bind(build_id)
    .bind(limit)
    .bind(count)
    .fetch_all(pool)
    .await
}

/// How many public runs a build has.
pub async fn build_run_count(pool: &PgPool, build_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "select count(*) from verifications where build_id = $1 and visibility = 'public'",
    )
    .bind(build_id)
    .fetch_one(pool)
    .await
}

/// Listed theorems per field and top-level field, for the field index.
pub async fn field_counts(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    super::stats::fields(pool).await
}

/// The queue and the workers, for `/status`.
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
