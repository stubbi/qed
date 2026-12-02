//! Sources, projects, environments, candidates, provenance and catalogue items.

use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

pub async fn upsert_source(
    pool: &PgPool,
    id: &str,
    name: &str,
    kind: &str,
    url: Option<&str>,
    licence: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into sources (id, name, kind, url, licence) values ($1, $2, $3, $4, $5)
         on conflict (id) do update set name = excluded.name, kind = excluded.kind, url = excluded.url, licence = excluded.licence",
    )
    .bind(id)
    .bind(name)
    .bind(kind)
    .bind(url)
    .bind(licence)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn upsert_project(
    pool: &PgPool,
    slug: &str,
    source_id: &str,
    name: &str,
    repo_url: Option<&str>,
) -> anyhow::Result<Uuid> {
    let r = sqlx::query(
        "insert into projects (slug, source_id, name, repo_url) values ($1, $2, $3, $4)
         on conflict (slug) do update set name = excluded.name, repo_url = coalesce(excluded.repo_url, projects.repo_url)
         returning id",
    )
    .bind(slug)
    .bind(source_id)
    .bind(name)
    .bind(repo_url)
    .fetch_one(pool)
    .await?;
    Ok(r.try_get("id")?)
}

/// An environment and its measured kernel profile.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentRow<'a> {
    pub id: &'a str,
    pub toolchain: &'a str,
    pub packages: &'a Value,
    pub image_digest: Option<&'a str>,
    pub kernels: &'a Value,
    pub kernel_profile: &'a str,
    pub reference_sha256: &'a str,
}

/// Record an environment and its measured kernel profile.
pub async fn upsert_environment(pool: &PgPool, e: &EnvironmentRow<'_>) -> anyhow::Result<()> {
    sqlx::query(
        "insert into environments (id, toolchain, packages, image_digest, kernels, kernel_profile, reference_sha256)
         values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (id) do update set kernels = excluded.kernels, kernel_profile = excluded.kernel_profile,
             reference_sha256 = excluded.reference_sha256, image_digest = coalesce(excluded.image_digest, environments.image_digest)",
    )
    .bind(e.id)
    .bind(e.toolchain)
    .bind(e.packages)
    .bind(e.image_digest)
    .bind(e.kernels)
    .bind(e.kernel_profile)
    .bind(e.reference_sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// Store the result of an environment replay (its digest, result and roots) on the environment's
/// row. Returns false when no such environment is recorded yet.
pub async fn set_environment_replay(
    pool: &PgPool,
    id: &str,
    replay: &Value,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update environments set profile = jsonb_set(profile, '{replay}', $2) where id = $1",
    )
    .bind(id)
    .bind(replay)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What an adapter found: a candidate and what its source says about it.
#[derive(Debug, Clone)]
pub struct NewCandidate {
    pub source_id: String,
    pub external_id: String,
    pub kind: String,
    pub project_id: Option<Uuid>,
    /// The verification spec (see `qed_verify::spec::Spec`), plus whatever the adapter keeps.
    pub payload: Value,
    /// What the source claims (authors, models, its own verdict): provenance, never a verdict.
    pub provenance: Value,
}

/// Insert or update a candidate. A candidate whose payload changed is `new` again (its inputs
/// changed, so earlier runs do not cover it); an unchanged one keeps its state. Returns the id and
/// whether it needs a run.
pub async fn upsert_candidate(pool: &PgPool, c: &NewCandidate) -> anyhow::Result<(Uuid, bool)> {
    let mut tx = pool.begin().await?;
    let existing = sqlx::query("select id, payload, state from candidates where source_id = $1 and external_id = $2 for update")
        .bind(&c.source_id)
        .bind(&c.external_id)
        .fetch_optional(&mut *tx)
        .await?;
    let (id, needs_run) = match existing {
        Some(r) => {
            let id: Uuid = r.try_get("id")?;
            let payload: Value = r.try_get("payload")?;
            let state: String = r.try_get("state")?;
            if payload != c.payload {
                sqlx::query("update candidates set payload = $2, state = 'new', reason = null, updated_at = now() where id = $1")
                    .bind(id)
                    .bind(&c.payload)
                    .execute(&mut *tx)
                    .await?;
                (id, true)
            } else {
                (id, state == "new")
            }
        }
        None => {
            let r = sqlx::query(
                "insert into candidates (source_id, external_id, kind, project_id, payload) values ($1, $2, $3, $4, $5) returning id",
            )
            .bind(&c.source_id)
            .bind(&c.external_id)
            .bind(&c.kind)
            .bind(c.project_id)
            .bind(&c.payload)
            .fetch_one(&mut *tx)
            .await?;
            (r.try_get("id")?, true)
        }
    };
    sqlx::query(
        "insert into provenance (candidate_id, source_id, claim) values ($1, $2, $3)
         on conflict (candidate_id, source_id) do update set claim = excluded.claim, fetched_at = now()",
    )
    .bind(id)
    .bind(&c.source_id)
    .bind(&c.provenance)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, needs_run))
}

/// Move a candidate along its lifecycle: new → queued → running → verified / failed / fault.
pub async fn set_candidate_state<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    state: &str,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query("update candidates set state = $2, reason = $3, updated_at = now() where id = $1")
        .bind(id)
        .bind(state)
        .bind(reason)
        .execute(exec)
        .await?;
    Ok(())
}

pub async fn candidate(
    pool: &PgPool,
    id: Uuid,
) -> anyhow::Result<(String, String, String, Option<Uuid>, Value, String)> {
    let r = sqlx::query("select source_id, external_id, kind, project_id, payload, state from candidates where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    Ok((
        r.try_get("source_id")?,
        r.try_get("external_id")?,
        r.try_get("kind")?,
        r.try_get("project_id")?,
        r.try_get("payload")?,
        r.try_get("state")?,
    ))
}

/// An entry of a source's catalogue: a problem, a section, a statement. It is a description, never a
/// verdict.
#[derive(Debug, Clone, Copy)]
pub struct CatalogueRow<'a> {
    pub external_id: &'a str,
    pub kind: &'a str,
    pub parent: Option<&'a str>,
    pub title: Option<&'a str>,
    pub data: &'a Value,
    pub content_sha256: Option<&'a str>,
}

pub async fn upsert_catalogue_item(
    pool: &PgPool,
    source_id: &str,
    c: &CatalogueRow<'_>,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into catalogue_items (source_id, external_id, kind, parent_external_id, title, data, content_sha256)
         values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (source_id, external_id) do update set kind = excluded.kind, parent_external_id = excluded.parent_external_id,
             title = excluded.title, data = excluded.data, content_sha256 = excluded.content_sha256, updated_at = now()",
    )
    .bind(source_id)
    .bind(c.external_id)
    .bind(c.kind)
    .bind(c.parent)
    .bind(c.title)
    .bind(c.data)
    .bind(c.content_sha256)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn cursor(pool: &PgPool, source_id: &str) -> anyhow::Result<Value> {
    let r = sqlx::query("select cursor from source_cursors where source_id = $1")
        .bind(source_id)
        .fetch_optional(pool)
        .await?;
    Ok(match r {
        Some(r) => r.try_get("cursor")?,
        None => Value::Object(Default::default()),
    })
}

pub async fn set_cursor(pool: &PgPool, source_id: &str, cursor: &Value) -> anyhow::Result<()> {
    sqlx::query(
        "insert into source_cursors (source_id, cursor) values ($1, $2)
         on conflict (source_id) do update set cursor = excluded.cursor, updated_at = now()",
    )
    .bind(source_id)
    .bind(cursor)
    .execute(pool)
    .await?;
    Ok(())
}
