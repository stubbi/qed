//! Theorems: lists, the theorem page, its runs, dependencies, dependents and related statements.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::LISTED;

/// One row of a theorem list.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremRow {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub title: Option<String>,
    pub status: String,
    pub fields: Vec<String>,
    pub first_verified_at: Option<DateTime<Utc>>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub project_slug: String,
    pub project_name: String,
    pub type_text: Option<String>,
    pub module: Option<String>,
    pub axioms: Option<Vec<String>>,
    pub kernels: Option<serde_json::Value>,
    pub verification_id: Option<Uuid>,
}

pub(crate) const ROW_SELECT: &str = "
    select t.id, t.slug, t.name, t.title, t.status, t.fields, t.first_verified_at, t.last_verified_at,
           p.slug as project_slug, p.name as project_name,
           d.type_text, d.module, d.axioms,
           v.kernels, v.id as verification_id
    from theorems t
    join projects p on p.id = t.project_id
    left join declarations d on d.id = t.latest_declaration_id
    left join verifications v on v.id = t.latest_verification_id";

fn listed() -> Vec<String> {
    LISTED.iter().map(|s| s.to_string()).collect()
}

/// The most recently verified listed theorems.
pub async fn latest(pool: &PgPool, limit: i64) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "{ROW_SELECT} where t.status = any($1) order by t.last_verified_at desc nulls last, t.id limit $2"
    );
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// The most recently verified listed theorems, in one project or all (feeds).
pub async fn recent(
    pool: &PgPool,
    project: Option<Uuid>,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "{ROW_SELECT} where t.status = any($1) and ($2::uuid is null or t.project_id = $2)
         order by t.last_verified_at desc nulls last, t.id limit $3"
    );
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(project)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// A project's listed theorems by name, after `after` (keyset), optionally in one namespace.
pub async fn by_project(
    pool: &PgPool,
    project_id: Uuid,
    namespace: Option<&str>,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "{ROW_SELECT} where t.project_id = $1 and t.status = any($2)
           and ($3::text is null or left(t.name, length($3) + 1) = $3 || '.')
           and ($4::text is null or t.name > $4)
         order by t.name limit $5"
    );
    sqlx::query_as(&sql)
        .bind(project_id)
        .bind(listed())
        .bind(namespace)
        .bind(after)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// Listed theorems in any of the given fields, newest first, with offset paging.
pub async fn by_fields(
    pool: &PgPool,
    fields: &[String],
    limit: i64,
    offset: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "{ROW_SELECT} where t.status = any($1) and t.fields && $2
         order by t.last_verified_at desc nulls last, t.id limit $3 offset $4"
    );
    sqlx::query_as(&sql)
        .bind(listed())
        .bind(fields)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
}

/// Count of listed theorems in any of the given fields.
pub async fn count_by_fields(pool: &PgPool, fields: &[String]) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select count(*) from theorems where status = any($1) and fields && $2")
        .bind(listed())
        .bind(fields)
        .fetch_one(pool)
        .await
}

/// Every listed theorem's slug and date, for sitemaps, in pages of `limit` after an id.
#[derive(Debug, Clone, FromRow)]
pub struct SitemapRow {
    pub id: Uuid,
    pub slug: String,
    pub last_verified_at: Option<DateTime<Utc>>,
}

/// One sitemap's worth of listed theorems: the `page`-th block of `size`, ordered by id.
pub async fn sitemap_page(
    pool: &PgPool,
    page: i64,
    size: i64,
) -> Result<Vec<SitemapRow>, sqlx::Error> {
    sqlx::query_as(
        "select id, slug, last_verified_at from theorems where status = any($1)
         order by id limit $2 offset $3",
    )
    .bind(listed())
    .bind(size)
    .bind(page * size)
    .fetch_all(pool)
    .await
}

/// The theorem page: the theorem, its project and source, its latest declaration and run.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremDetail {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub title: Option<String>,
    pub status: String,
    pub fields: Vec<String>,
    pub first_verified_at: Option<DateTime<Utc>>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub project_id: Uuid,
    pub project_slug: String,
    pub project_name: String,
    pub project_repo_url: Option<String>,
    pub project_homepage: Option<String>,
    pub project_licence: Option<String>,
    pub project_description: Option<String>,
    pub source_id: String,
    pub source_name: String,
    pub source_url: Option<String>,
    pub source_licence: Option<String>,
    pub declaration_id: Option<Uuid>,
    pub kind: Option<String>,
    pub module: Option<String>,
    pub file: Option<String>,
    pub line: Option<i32>,
    pub type_text: Option<String>,
    pub type_sha256: Option<String>,
    pub value_sha256: Option<String>,
    pub axioms: Option<Vec<String>>,
    pub docstring: Option<String>,
    pub uses: Option<Vec<String>>,
    pub verification_id: Option<Uuid>,
    pub verification_result: Option<String>,
    pub verification_reason: Option<String>,
    pub verifier_version: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub kernels: Option<serde_json::Value>,
    pub stats: Option<serde_json::Value>,
    pub attestation_sha256: Option<String>,
    pub fixture: Option<bool>,
    pub build_commit: Option<String>,
    pub environment_id: Option<String>,
    pub toolchain: Option<String>,
    pub packages: Option<serde_json::Value>,
    pub image_digest: Option<String>,
    pub log_seq: Option<i64>,
    pub candidate_id: Option<Uuid>,
    pub candidate_kind: Option<String>,
    /// For a pair from a catalogue: where the catalogue keeps it (`{"repo", "commit"}`).
    pub candidate_upstream: Option<serde_json::Value>,
    /// The catalogue's id of the problem, for a pair.
    pub candidate_problem: Option<String>,
    /// True when the pair's files were submitted to QED and are served by the API.
    pub candidate_has_files: Option<bool>,
}

/// Load a theorem by its slug (`project/Lean.Name`), whatever its status.
pub async fn detail(pool: &PgPool, slug: &str) -> Result<Option<TheoremDetail>, sqlx::Error> {
    sqlx::query_as(
        "select t.id, t.slug, t.name, t.title, t.status, t.fields, t.first_verified_at, t.last_verified_at,
                p.id as project_id, p.slug as project_slug, p.name as project_name, p.repo_url as project_repo_url,
                p.homepage as project_homepage, p.licence as project_licence, p.description as project_description,
                s.id as source_id, s.name as source_name, s.url as source_url, s.licence as source_licence,
                d.id as declaration_id, d.kind, d.module, d.file, d.line, d.type_text, d.type_sha256, d.value_sha256,
                d.axioms, d.docstring, d.uses,
                v.id as verification_id, v.result as verification_result, v.reason as verification_reason,
                v.verifier_version, v.started_at, v.finished_at, v.kernels, v.stats, v.attestation_sha256,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
                b.commit as build_commit,
                coalesce(v.environment_id, b.environment_id) as environment_id,
                coalesce(e.toolchain, b.toolchain) as toolchain, e.packages, e.image_digest,
                le.seq as log_seq,
                c.id as candidate_id, c.kind as candidate_kind, c.payload->'upstream' as candidate_upstream,
                c.payload->>'problem' as candidate_problem, (c.payload ? 'files') as candidate_has_files
         from theorems t
         join projects p on p.id = t.project_id
         join sources s on s.id = p.source_id
         left join declarations d on d.id = t.latest_declaration_id
         left join verifications v on v.id = t.latest_verification_id
         left join builds b on b.id = v.build_id
         left join environments e on e.id = coalesce(v.environment_id, b.environment_id)
         left join log_entries le on le.verification_id = v.id
         left join candidates c on c.id = v.candidate_id
         where t.slug = $1",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// One verification run that produced (or tried to produce) this theorem.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremRun {
    pub verification_id: Uuid,
    pub result: String,
    pub reason: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub kernels: serde_json::Value,
    pub verifier_version: String,
    pub environment_id: Option<String>,
    pub toolchain: Option<String>,
    pub commit: Option<String>,
    pub log_seq: Option<i64>,
    pub type_sha256: Option<String>,
    pub fixture: bool,
}

/// Every run with a declaration of this name in this project, and the theorem's latest run,
/// newest first.
pub async fn runs(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    latest: Option<Uuid>,
) -> Result<Vec<TheoremRun>, sqlx::Error> {
    sqlx::query_as(
        "select v.id as verification_id, v.result, v.reason, v.started_at, v.finished_at, v.kernels,
                v.verifier_version, coalesce(v.environment_id, b.environment_id) as environment_id,
                coalesce(e.toolchain, b.toolchain) as toolchain, b.commit, le.seq as log_seq,
                d.type_sha256,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture
         from verifications v
         left join builds b on b.id = v.build_id
         left join environments e on e.id = coalesce(v.environment_id, b.environment_id)
         left join log_entries le on le.verification_id = v.id
         left join declarations d on d.verification_id = v.id and d.name = $2
         where v.id = $3
            or exists (select 1 from declarations d2
                       where d2.verification_id = v.id and d2.name = $2
                         and (b.project_id = $1
                              or exists (select 1 from candidates c where c.id = v.candidate_id and c.project_id = $1)))
         order by v.finished_at desc
         limit 50",
    )
    .bind(project_id)
    .bind(name)
    .bind(latest)
    .fetch_all(pool)
    .await
}

/// A theorem another page links to.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremLink {
    pub slug: String,
    pub name: String,
    pub project_slug: String,
    pub status: String,
    pub type_text: Option<String>,
}

const LINK_SELECT: &str = "select t.slug, t.name, p.slug as project_slug, t.status, d.type_text
    from theorems t join projects p on p.id = t.project_id
    left join declarations d on d.id = t.latest_declaration_id";

/// Listed theorems with any of these names, those in `prefer` first. One per name.
pub async fn by_names(
    pool: &PgPool,
    names: &[String],
    prefer: Uuid,
) -> Result<Vec<TheoremLink>, sqlx::Error> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let sql =
        "select distinct on (t.name) t.slug, t.name, p.slug as project_slug, t.status, d.type_text
         from theorems t join projects p on p.id = t.project_id
         left join declarations d on d.id = t.latest_declaration_id
         where t.name = any($1) and t.status = any($2)
         order by t.name, (t.project_id = $3) desc, t.slug";
    sqlx::query_as(sql)
        .bind(names)
        .bind(listed())
        .bind(prefer)
        .fetch_all(pool)
        .await
}

/// Listed theorems whose latest declaration uses `name`.
pub async fn dependents(
    pool: &PgPool,
    name: &str,
    limit: i64,
) -> Result<(Vec<TheoremLink>, i64), sqlx::Error> {
    let sql = format!(
        "{LINK_SELECT} where d.uses @> array[$1]::text[] and t.status = any($2) and t.name <> $1
         order by t.name limit $3"
    );
    let rows = sqlx::query_as(&sql)
        .bind(name)
        .bind(listed())
        .bind(limit)
        .fetch_all(pool)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "select count(*) from theorems t join declarations d on d.id = t.latest_declaration_id
         where d.uses @> array[$1]::text[] and t.status = any($2) and t.name <> $1",
    )
    .bind(name)
    .bind(listed())
    .fetch_one(pool)
    .await?;
    Ok((rows, count))
}

/// Listed theorems in the same module, then theorems with similar names.
pub async fn related(
    pool: &PgPool,
    id: Uuid,
    name: &str,
    module: Option<&str>,
    limit: i64,
) -> Result<Vec<TheoremLink>, sqlx::Error> {
    let mut out: Vec<TheoremLink> = Vec::new();
    if let Some(module) = module {
        let sql = format!(
            "{LINK_SELECT} where d.module = $1 and t.id <> $2 and t.status = any($3)
             order by similarity(t.name, $4) desc, t.name limit $5"
        );
        out = sqlx::query_as(&sql)
            .bind(module)
            .bind(id)
            .bind(listed())
            .bind(name)
            .bind(limit)
            .fetch_all(pool)
            .await?;
    }
    if (out.len() as i64) < limit {
        let sql = format!(
            "{LINK_SELECT} where t.name % $1 and t.id <> $2 and t.status = any($3)
               and ($4::text is null or d.module is distinct from $4)
             order by similarity(t.name, $1) desc limit $5"
        );
        let more: Vec<TheoremLink> = sqlx::query_as(&sql)
            .bind(name)
            .bind(id)
            .bind(listed())
            .bind(module)
            .bind(limit - out.len() as i64)
            .fetch_all(pool)
            .await?;
        out.extend(more);
    }
    Ok(out)
}

/// Top-level namespaces of a project's listed theorems with counts.
pub async fn namespaces(
    pool: &PgPool,
    project_id: Uuid,
    limit: i64,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "select split_part(name, '.', 1) as ns, count(*) as n from theorems
         where project_id = $1 and status = any($2)
         group by 1 order by 2 desc, 1 limit $3",
    )
    .bind(project_id)
    .bind(listed())
    .bind(limit)
    .fetch_all(pool)
    .await
}
