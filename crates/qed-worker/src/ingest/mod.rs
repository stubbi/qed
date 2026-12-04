//! Ingest adapters: where candidates come from.
//!
//! Every source is one [`SourceAdapter`]. An adapter reads its source (a checkout, a feed, a list of
//! release tags) without running anything from it, and returns candidates with the spec of the run
//! that would verify them, what the source claims about them (kept as provenance, never as a
//! verdict), and, for catalogues, their structure. Adding a source is adding one adapter; see
//! `docs/verification.md`, "Sources".

pub mod catalogue;
pub mod comparator_config;
pub mod git_repo;
pub mod lean_text;
pub mod reservoir;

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
    /// Set when QED cannot check it in any environment it has (an import it does not provide, say);
    /// the candidate is stored as `skipped` with this reason and never run.
    pub skip: Option<String>,
    /// The project its theorems are listed under, when it is not the discovery's one (each package
    /// of an index, each submitted repository).
    pub project: Option<ProjectInfo>,
}

#[derive(Debug, Clone)]
pub struct CatalogueItem {
    pub external_id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub title: Option<String>,
    pub data: Value,
    pub content_sha256: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub project: Option<ProjectInfo>,
    pub candidates: Vec<Found>,
    pub catalogue: Vec<CatalogueItem>,
    pub cursor: Value,
}

#[async_trait]
pub trait SourceAdapter: Send + Sync {
    fn info(&self) -> SourceInfo;
    /// Read the source from `cursor` on, at most `limit` candidates.
    async fn discover(&self, cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery>;
}

/// Store a discovery: the source, its project, its catalogue items and its candidates (new or
/// changed ones become `new`; candidates the environments cannot check become `skipped`).
/// Returns the ids of candidates that need a run.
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
    for c in &d.catalogue {
        let row = registry::CatalogueRow {
            external_id: &c.external_id,
            kind: &c.kind,
            parent: c.parent.as_deref(),
            title: c.title.as_deref(),
            data: &c.data,
            content_sha256: c.content_sha256.as_deref(),
        };
        registry::upsert_catalogue_item(pool, &info.id, &row).await?;
    }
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
        if let Some(why) = &f.skip {
            registry::set_candidate_state(pool, id, "skipped", Some(why)).await?;
        } else if needs {
            todo.push(id);
        }
    }
    registry::set_cursor(pool, &info.id, &d.cursor).await?;
    Ok(todo)
}
