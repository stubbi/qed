//! Sources, projects, builds, counts and the health of the queue.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::DECLARATIONS;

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
    /// The result of the build's newest public run, where the query reads it.
    #[sqlx(default)]
    pub result: Option<String>,
    /// When that run finished.
    #[sqlx(default)]
    pub checked_at: Option<DateTime<Utc>>,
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

/// What a commit names among a project's public builds.
#[derive(Debug, Clone)]
pub enum BuildMatch {
    /// No build.
    None,
    /// One build.
    One(Box<Build>),
    /// Builds at several commits that start with the digits given, newest first; `more` when QED
    /// read [`MATCHES`] builds and there may be others.
    Commits { builds: Vec<Build>, more: bool },
    /// One commit built with several toolchains: its builds, newest first.
    Toolchains(Vec<Build>),
}

/// The most builds [`find_build`] reads for one commit or prefix.
pub const MATCHES: i64 = 10;

/// The build a commit names. A full commit names the builds at that commit; 7 or more hexadecimal
/// digits in either letter case name the builds whose commit starts with them; anything else
/// matches only a commit spelled exactly so, so a `%` or `_` is never a wildcard. `toolchain`, as
/// `leanprover/lean4:v4.36.0` or `v4.36.0`, keeps the builds made with it. When the digits fit
/// several commits, or the commit was built with several toolchains, QED says so and does not
/// choose. Each build carries its newest public run's result and date, for a reader who chooses.
pub async fn find_build(
    pool: &PgPool,
    project_id: Uuid,
    commit: &str,
    toolchain: Option<&str>,
) -> Result<BuildMatch, sqlx::Error> {
    // No commit or toolchain holds a NUL, and Postgres refuses one in text.
    if commit.contains('\0') || toolchain.is_some_and(|t| t.contains('\0')) {
        return Ok(BuildMatch::None);
    }
    let hex = commit.len() >= 7 && commit.bytes().all(|c| c.is_ascii_hexdigit());
    let prefix = hex.then(|| format!("{}%", commit.to_ascii_lowercase()));
    let rows: Vec<Build> = sqlx::query_as(
        "select b.id, b.commit, b.toolchain, b.environment_id, b.manifest_sha256, b.created_at, e.packages, e.image_digest,
                r.result, r.finished_at as checked_at
         from builds b left join environments e on e.id = b.environment_id
         left join lateral (select v.result, v.finished_at from verifications v
                            where v.build_id = b.id and v.visibility = 'public'
                            order by v.finished_at desc, v.id desc limit 1) r on true
         where b.project_id = $1 and b.visibility = 'public'
           and (b.commit = $2 or b.commit like $3)
           and ($4::text is null or b.toolchain = $4 or split_part(b.toolchain, ':', 2) = $4)
         order by b.commit = $2 desc, b.created_at desc, b.id desc limit $5",
    )
    .bind(project_id)
    .bind(commit)
    .bind(prefix)
    .bind(toolchain)
    .bind(MATCHES)
    .fetch_all(pool)
    .await?;
    let more = rows.len() as i64 >= MATCHES;
    // A commit spelled in full is never also a prefix of another one QED should offer.
    let exact = rows.iter().any(|b| b.commit == commit);
    let mut rows: Vec<Build> = rows
        .into_iter()
        .filter(|b| !exact || b.commit == commit)
        .collect();
    let commits = rows
        .iter()
        .map(|b| b.commit.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    Ok(match (commits, rows.len()) {
        (0, _) => BuildMatch::None,
        (1, 1) => BuildMatch::One(Box::new(rows.remove(0))),
        (1, _) => BuildMatch::Toolchains(rows),
        _ => BuildMatch::Commits {
            builds: rows,
            more: more && !exact,
        },
    })
}

/// The build a project-version DOI names (ADR 0002): of the public builds at `commit`, the first
/// with a passing QED run, which is the one the DOI was reserved for. A build made later, with
/// another toolchain, never becomes its target. Its toolchain, or `None` when no such build is
/// public.
pub async fn doi_build_toolchain(
    pool: &PgPool,
    project_id: Uuid,
    commit: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select b.toolchain from builds b
         join verifications v on v.build_id = b.id and v.result = 'pass' and v.runner = 'qed'
                             and v.visibility = 'public'
         where b.project_id = $1 and b.commit = $2 and b.visibility = 'public'
         group by b.id, b.toolchain order by min(v.finished_at), b.id limit 1",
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
    /// The environment the run used: its own, or the build's for a run that names none.
    pub environment_id: Option<String>,
    pub verifier_version: String,
    pub declarations: i64,
    pub log_seq: Option<i64>,
    /// True for a development fixture.
    pub fixture: bool,
}

/// The public runs of one build, newest first, after the run `after` (its finish time and id): at
/// most `limit`, or every one with `None`.
pub async fn build_runs(
    pool: &PgPool,
    build_id: Uuid,
    after: Option<(DateTime<Utc>, Uuid)>,
    limit: Option<i64>,
) -> Result<Vec<BuildRun>, sqlx::Error> {
    // A condition that holds when the key is null would keep a generic plan from starting at it.
    let after_run = if after.is_some() {
        "and (v.finished_at, v.id) < ($3, $4)"
    } else {
        ""
    };
    let sql = format!(
        "select v.id, v.result, v.reason, v.started_at, v.finished_at, v.kernels,
                coalesce(v.environment_id, b.environment_id) as environment_id, v.verifier_version,
                {DECLARATIONS} as declarations,
                le.seq as log_seq, (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture
         from verifications v
         join builds b on b.id = v.build_id
         left join log_entries le on le.verification_id = v.id
         where v.build_id = $1 and v.visibility = 'public' {after_run}
         order by v.finished_at desc, v.id desc
         limit $2"
    );
    let mut q = sqlx::query_as(&sql).bind(build_id).bind(limit);
    if let Some((at, id)) = after {
        q = q.bind(at).bind(id);
    }
    q.fetch_all(pool).await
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
