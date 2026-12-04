//! Ingest adapters: where candidates come from.
//!
//! Every source is one [`SourceAdapter`]. An adapter reads its source (a checkout, a feed, a list of
//! release tags) without running anything from it, and returns candidates with the spec of the run
//! that would verify them, what the source claims about them (kept as provenance, never as a
//! verdict), and, for catalogues, their structure. Adding a source is adding one adapter; see
//! `docs/verification.md`, "Sources".

pub mod catalogue;
pub mod environments;
pub mod erdos;
pub mod fetch;
pub mod git_repo;
pub mod lean_text;
pub mod palomar;
pub mod report;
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
    /// Who the repository credits, as the source records it (`{"authors": [...]}`); shown as the
    /// repository's credit, never checked.
    pub credit: Option<Value>,
    /// The repository's licence (an SPDX identifier), recorded on its project when the project has
    /// none yet.
    pub licence: Option<String>,
    /// The cost class of its runs (`S`, `M`, `L`, `XL`), when the adapter knows better than the
    /// default.
    pub cost_class: Option<&'static str>,
}

impl Found {
    /// A candidate with no credit, licence or cost class of its own.
    pub fn new(external_id: String, spec: Spec, provenance: Value) -> Found {
        Found {
            external_id,
            spec,
            environment: None,
            provenance,
            skip: None,
            project: None,
            credit: None,
            licence: None,
            cost_class: None,
        }
    }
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
    /// What the source lists that cannot become a candidate at all (no commit, a path outside the
    /// repository), with the reason. Not stored; a dry run counts it.
    pub refused: Vec<(String, String)>,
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
        if let Some(c) = &f.credit {
            payload["credit"] = c.clone();
        }
        // Store the disposition with the inputs so an authoritative withdrawal cannot be
        // observed as a runnable project with the implicit comparator fallback.
        if let Some(why) = &f.skip {
            payload["skip"] = Value::String(why.clone());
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
    store_only: bool,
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
    let n = if store_only {
        0
    } else {
        crate::sweep::enqueue_verify(pool, &ids, "ingest", 100, None).await?
    };
    // A retry after a partial store or enqueue must rediscover the same inputs.
    qed_core::db::registry::set_cursor(pool, &source, &d.cursor).await?;
    guard.commit().await?;
    Ok(n)
}
