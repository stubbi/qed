//! Sources, projects, builds, counts and the health of the queue.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::LISTED;

fn listed() -> Vec<String> {
    LISTED.iter().map(|s| s.to_string()).collect()
}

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
    pub fixture_verifications: i64,
}

/// The counts the home page and `/status` show.
pub async fn counts(pool: &PgPool) -> Result<Counts, sqlx::Error> {
    sqlx::query_as(
        "select
            (select count(*) from theorems where status = 'verified') as verified,
            (select count(*) from theorems where status = 'conditional') as conditional,
            (select count(distinct project_id) from theorems where status = any($1)) as projects,
            (select count(distinct p.source_id) from theorems t join projects p on p.id = t.project_id
              where t.status = any($1)) as sources,
            (select count(*) from verifications) as verifications,
            (select count(*) from log_entries) as log_entries,
            (select count(*) from candidates where state in ('new', 'queued', 'running')) as pending_candidates,
            (select count(*) from verifications where attestation->>'fixture' = 'true') as fixture_verifications",
    )
    .bind(listed())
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
      (select count(*) from theorems t join projects p on p.id = t.project_id
        where p.source_id = s.id and t.status = any($1)) as theorems,
      (select count(*) from projects p where p.source_id = s.id) as projects,
      (select count(*) from candidates c where c.source_id = s.id) as candidates,
      (select count(*) from candidates c where c.source_id = s.id and c.state in ('new', 'queued', 'running')) as candidates_pending,
      (select count(*) from candidates c where c.source_id = s.id and c.state = 'verified') as candidates_verified,
      (select count(*) from candidates c where c.source_id = s.id and c.state in ('failed', 'fault')) as candidates_failed,
      (select max(t.last_verified_at) from theorems t join projects p on p.id = t.project_id
        where p.source_id = s.id and t.status = any($1)) as last_verified_at
    from sources s";

/// Every source, those with listed theorems first.
pub async fn sources(pool: &PgPool) -> Result<Vec<Source>, sqlx::Error> {
    let sql = format!("select * from ({SOURCE_SELECT}) x order by theorems desc, name");
    sqlx::query_as(&sql).bind(listed()).fetch_all(pool).await
}

/// One source.
pub async fn source(pool: &PgPool, id: &str) -> Result<Option<Source>, sqlx::Error> {
    let sql = format!("{SOURCE_SELECT} where s.id = $2");
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(id)
        .fetch_optional(pool)
        .await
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
           (select count(*) from theorems t where t.project_id = p.id and t.status = any($1)) as theorems,
           (select count(*) from theorems t where t.project_id = p.id and t.status = 'conditional') as conditional,
           (select min(t.first_verified_at) from theorems t where t.project_id = p.id and t.status = any($1)) as first_verified_at,
           (select max(t.last_verified_at) from theorems t where t.project_id = p.id and t.status = any($1)) as last_verified_at,
           (select b.commit from builds b where b.project_id = p.id order by b.created_at desc limit 1) as latest_commit,
           (select b.toolchain from builds b where b.project_id = p.id order by b.created_at desc limit 1) as latest_toolchain
    from projects p join sources s on s.id = p.source_id";

/// Projects with at least one listed theorem, largest first, optionally of one source.
pub async fn projects(pool: &PgPool, source: Option<&str>) -> Result<Vec<Project>, sqlx::Error> {
    let sql = format!(
        "select * from ({PROJECT_SELECT} where ($2::text is null or p.source_id = $2)) x
         where theorems > 0 order by theorems desc, name"
    );
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(source)
        .fetch_all(pool)
        .await
}

/// One project by slug, whether or not it has listed theorems.
pub async fn project(pool: &PgPool, slug: &str) -> Result<Option<Project>, sqlx::Error> {
    let sql = format!("{PROJECT_SELECT} where p.slug = $2");
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(slug)
        .fetch_optional(pool)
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
         where b.project_id = $1 order by b.created_at desc limit $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// A build by commit (or a prefix of at least 7 hex digits).
pub async fn build(
    pool: &PgPool,
    project_id: Uuid,
    commit: &str,
) -> Result<Option<Build>, sqlx::Error> {
    sqlx::query_as(
        "select b.id, b.commit, b.toolchain, b.environment_id, b.manifest_sha256, b.created_at, e.packages, e.image_digest
         from builds b left join environments e on e.id = b.environment_id
         where b.project_id = $1 and (b.commit = $2 or (length($2) >= 7 and b.commit like $2 || '%'))
         order by b.created_at desc limit 1",
    )
    .bind(project_id)
    .bind(commit)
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
    pub declarations: i64,
    pub log_seq: Option<i64>,
}

/// The runs of one build, newest first.
pub async fn build_runs(pool: &PgPool, build_id: Uuid) -> Result<Vec<BuildRun>, sqlx::Error> {
    sqlx::query_as(
        "select v.id, v.result, v.reason, v.started_at, v.finished_at, v.kernels,
                (select count(*) from declarations d where d.verification_id = v.id) as declarations,
                le.seq as log_seq
         from verifications v left join log_entries le on le.verification_id = v.id
         where v.build_id = $1 order by v.finished_at desc",
    )
    .bind(build_id)
    .fetch_all(pool)
    .await
}

/// Listed theorems per field, for the field index.
pub async fn field_counts(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "select f, count(*) from theorems t, unnest(t.fields) f where t.status = any($1)
         group by f order by f",
    )
    .bind(listed())
    .fetch_all(pool)
    .await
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
        sqlx::query_as("select state, count(*) from candidates group by state order by state")
            .fetch_all(pool)
            .await?;
    let last_verification: Option<DateTime<Utc>> =
        sqlx::query_scalar("select max(finished_at) from verifications")
            .fetch_one(pool)
            .await?;
    let verifications_last_day: i64 = sqlx::query_scalar(
        "select count(*) from verifications where finished_at > now() - interval '1 day'",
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
