//! How candidates are stored: one [`SourceAdapter`] per source, its [`Discovery`] stored by
//! [`store`] and queued by [`store_and_enqueue`].
//!
//! The worker stores candidates from two places: the repositories the operator declares
//! (`QED_PROJECTS`, [`crate::declared`]) and `submit-project`. Outside sources submit through the
//! verification-batch API (ADR 0017, ADR 0043).

pub mod git_repo;

use async_trait::async_trait;
use qed_verify::spec::Spec;
use serde_json::Value;

/// How a source describes itself in `sources`.
#[derive(Debug, Clone)]
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    /// `library`, `catalogue`, `feed`, `submissions` or `repository`.
    pub kind: String,
    pub url: Option<String>,
    pub licence: Option<String>,
}

/// The project a discovery's candidates are listed under: a repository's own, named from its host,
/// owner and repository, or one the operator registered (`docs/decisions/0004-project-names.md`).
pub use qed_core::project::ProjectClaim as ProjectInfo;

/// One thing to verify.
#[derive(Debug, Clone)]
pub struct Found {
    pub external_id: String,
    pub spec: Spec,
    /// Which environment it needs (`environments.id`), when the adapter knows.
    pub environment: Option<String>,
    pub provenance: Value,
    /// The project its theorems are listed under, when it is not the discovery's one (each
    /// submitted or declared repository).
    pub project: Option<ProjectInfo>,
    /// The repository's licence (an SPDX identifier), recorded on its project when the project has
    /// none yet.
    pub licence: Option<String>,
    /// The cost class of its runs (`S`, `M`, `L`, `XL`), when the adapter knows better than the
    /// default.
    pub cost_class: Option<&'static str>,
}

impl Found {
    /// A candidate with no licence or cost class of its own.
    pub fn new(external_id: String, spec: Spec, provenance: Value) -> Found {
        Found {
            external_id,
            spec,
            environment: None,
            provenance,
            project: None,
            licence: None,
            cost_class: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub project: Option<ProjectInfo>,
    pub candidates: Vec<Found>,
    pub cursor: Value,
}

#[async_trait]
pub trait SourceAdapter: Send + Sync {
    fn info(&self) -> SourceInfo;
    /// Read the source from `cursor` on, at most `limit` candidates.
    async fn discover(&self, cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery>;
}

/// Store a discovery: the source, its project and its candidates (new or changed ones become
/// `new`). Returns the ids of candidates that need a run.
pub async fn store(
    pool: &sqlx::PgPool,
    adapter: &dyn SourceAdapter,
    d: &Discovery,
) -> anyhow::Result<Vec<uuid::Uuid>> {
    use qed_core::db::registry;
    let info = adapter.info();
    registry::upsert_source(
        pool,
        &info.id,
        &info.name,
        &info.kind,
        info.url.as_deref(),
        info.licence.as_deref(),
    )
    .await?;
    // One connection per call, never held across the pool's other uses here.
    let project_id = match &d.project {
        Some(p) => Some(registry::ensure_project(&mut *pool.acquire().await?, &info.id, p).await?),
        None => None,
    };
    let mut todo = Vec::new();
    for f in &d.candidates {
        let kind = match f.spec {
            Spec::Pair(_) => "pair",
            Spec::Project(_) => "build",
            Spec::Source(_) => anyhow::bail!("adapters cannot enqueue private native revisions"),
        };
        let project_id = match &f.project {
            Some(p) => {
                Some(registry::ensure_project(&mut *pool.acquire().await?, &info.id, p).await?)
            }
            None => project_id,
        };
        let mut payload = serde_json::json!({"spec": f.spec});
        if let Some(e) = &f.environment {
            payload["environment"] = Value::String(e.clone());
        }
        let nc = registry::NewCandidate {
            source_id: info.id.clone(),
            external_id: f.external_id.clone(),
            kind: kind.into(),
            project_id,
            payload,
            provenance: f.provenance.clone(),
        };
        let (id, needs) = registry::upsert_candidate(pool, &nc).await?;
        if let Some(class) = f.cost_class {
            sqlx::query("update candidates set cost_class = $2 where id = $1 and cost_class <> $2")
                .bind(id)
                .bind(class)
                .execute(pool)
                .await?;
        }
        if let (Some(l), Some(pid)) = (&f.licence, project_id) {
            sqlx::query("update projects set licence = $2 where id = $1 and licence is null")
                .bind(pid)
                .bind(l)
                .execute(pool)
                .await?;
        }
        if needs {
            todo.push(id);
        }
    }
    Ok(todo)
}

/// Record the cursor after all requested work is durable. An interrupted enqueue
/// can retry the previous discovery with the same verification job keys.
pub async fn store_and_enqueue(
    pool: &sqlx::PgPool,
    adapter: &dyn SourceAdapter,
    cursor: &Value,
    d: &Discovery,
) -> anyhow::Result<usize> {
    let source = adapter.info().id;
    // Discovery can take minutes. Serialize only the database writes, and retry
    // from the newer cursor if another process recorded this source meanwhile.
    let mut guard = pool.begin().await?;
    let locked: bool =
        sqlx::query_scalar("select pg_try_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("ingest:{}", source))
            .fetch_one(&mut *guard)
            .await?;
    anyhow::ensure!(
        locked,
        "another ingest is storing {}; retry the command",
        source
    );
    anyhow::ensure!(
        qed_core::db::registry::cursor(pool, &source).await? == *cursor,
        "{} was ingested concurrently; retry from the updated cursor",
        source
    );
    let ids = store(pool, adapter, d).await?;
    let n = crate::sweep::enqueue_verify(pool, &ids, "ingest", 100, None).await?;
    // A retry after a partial store or enqueue must rediscover the same inputs.
    qed_core::db::registry::set_cursor(pool, &source, &d.cursor).await?;
    guard.commit().await?;
    Ok(n)
}
