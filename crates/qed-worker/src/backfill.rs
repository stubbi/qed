//! Statement constants for theorems recorded before QED kept them (`migrations/3080`).
//!
//! `mentions:` searches `declarations.statement_constants`, which runs write from the exported
//! type. A declaration recorded earlier has none, so `mentions:` never lists its theorem. This job
//! fills them from stored data, and only where the result is exact:
//!
//! 1. **By statement hash.** `statement_sha256` covers the sorted names of every constant the type
//!    mentions (docs/verification.md, "Hashes"), so a declaration with recorded constants and the
//!    same statement hash has exactly the same ones.
//! 2. **From the stored export.** A run keeps its export when it is small enough
//!    (`QED_KEEP_EXPORTS_UP_TO`). The job parses it with the verifier's own parser, reads the
//!    constants of the declaration's type, and writes them only when the statement hash it computes
//!    from that export equals the recorded one.
//!
//! Anything else stays unrecorded until a run records it again: no constants are guessed from the
//! printed statement or from `uses`, which mixes in the proof. The site counts what is left
//! (`web_statement_constants_stats`) and says so with every `mentions:` search.
//!
//! The job reads only data QED wrote and holds no verdict. It walks the theorems in id order, a
//! batch per job; each job queues the next with its cursor, so a stopped chain resumes where it
//! was, and a batch that runs twice changes nothing it already filled. Only theorems' latest
//! declarations are filled: searches read nothing else.

use std::collections::BTreeMap;

use qed_core::blob::BlobStore;
use qed_core::db::jobs::{self, NewJob};
use qed_verify::export::{Export, Limits, hx};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::App;

/// The job's kind in the queue.
pub const KIND: &str = "statement_constants";

/// Theorems per job.
const BATCH: i64 = 500;

/// What one batch did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Batch {
    /// The last theorem the batch looked at: where the next one starts. None when there was
    /// nothing left to look at.
    pub last: Option<Uuid>,
    /// Theorems whose latest declaration had no constants.
    pub seen: usize,
    /// Filled from a declaration with the same statement hash.
    pub by_statement: usize,
    /// Filled from the run's stored export.
    pub by_export: usize,
}

impl Batch {
    pub fn left(&self) -> usize {
        self.seen - self.by_statement - self.by_export
    }
}

/// Queue the first job of the chain. Its idempotency key makes this happen once per database.
pub async fn schedule(pool: &PgPool) -> anyhow::Result<bool> {
    let mut j = NewJob::new(KIND, json!({"filled": 0, "left": 0}));
    j.idempotency_key = Some(format!("{KIND}:v1:start"));
    j.cost_class = "M";
    j.priority = 400;
    Ok(jobs::enqueue_new(pool, j).await?.1)
}

/// Run one job: fill a batch, queue the next with the cursor and the running totals, complete.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    let after: Option<Uuid> = job.payload["after"].as_str().and_then(|s| s.parse().ok());
    let b = fill_batch(&app.pool, app.blobs.as_ref(), after, BATCH).await?;
    let filled =
        job.payload["filled"].as_u64().unwrap_or(0) + (b.by_statement + b.by_export) as u64;
    let left = job.payload["left"].as_u64().unwrap_or(0) + b.left() as u64;
    tracing::info!(
        seen = b.seen,
        by_statement = b.by_statement,
        by_export = b.by_export,
        left = b.left(),
        filled_so_far = filled,
        left_so_far = left,
        "statement constants filled"
    );
    if let Some(last) = b.last {
        let mut j = NewJob::new(KIND, json!({"after": last, "filled": filled, "left": left}));
        j.idempotency_key = Some(format!("{KIND}:v1:after:{last}"));
        j.cost_class = "M";
        j.priority = 400;
        jobs::enqueue_new(&app.pool, j).await?;
    }
    jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Missing {
    theorem_id: Uuid,
    id: Uuid,
    verification_id: Uuid,
    name: String,
    statement_sha256: Option<String>,
}

/// Fill the statement constants of up to `limit` theorems after `after` (in id order) whose
/// latest declaration has none.
pub async fn fill_batch(
    pool: &PgPool,
    blobs: &dyn BlobStore,
    after: Option<Uuid>,
    limit: i64,
) -> anyhow::Result<Batch> {
    let missing: Vec<Missing> = sqlx::query_as(
        "select t.id as theorem_id, d.id, d.verification_id, d.name, d.statement_sha256
         from theorems t join declarations d on d.id = t.latest_declaration_id
         where ($1::uuid is null or t.id > $1) and d.statement_constants is null
         order by t.id limit $2",
    )
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut b = Batch {
        last: missing.last().map(|m| m.theorem_id),
        seen: missing.len(),
        ..Default::default()
    };
    if missing.is_empty() {
        return Ok(b);
    }
    let ids: Vec<Uuid> = missing.iter().map(|m| m.id).collect();
    // 1. The same statement hash, recorded with its constants elsewhere.
    b.by_statement = sqlx::query(
        "update declarations d set statement_constants = s.statement_constants
         from (select distinct on (x.statement_sha256) x.statement_sha256, x.statement_constants
               from declarations x
               where x.statement_sha256 in (select statement_sha256 from declarations where id = any($1))
                 and x.statement_constants is not null
               order by x.statement_sha256, x.id) s
         where d.id = any($1) and d.statement_constants is null and d.statement_sha256 <> ''
           and d.statement_sha256 = s.statement_sha256",
    )
    .bind(&ids)
    .execute(pool)
    .await?
    .rows_affected() as usize;
    // 2. The run's stored export, for what is left.
    let still: Vec<Uuid> = sqlx::query_scalar(
        "select id from declarations where id = any($1) and statement_constants is null",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut by_run: BTreeMap<Uuid, Vec<&Missing>> = BTreeMap::new();
    for m in missing.iter().filter(|m| still.contains(&m.id)) {
        by_run.entry(m.verification_id).or_default().push(m);
    }
    for (vid, decls) in by_run {
        b.by_export += from_export(pool, blobs, vid, &decls).await?;
    }
    Ok(b)
}

/// The stored exports of a run, from its attestation: the project's, or a pair's solution (the
/// export that declares the theorem a pair lists).
async fn stored_exports(pool: &PgPool, vid: Uuid) -> anyhow::Result<Vec<String>> {
    let exports: Option<Value> = sqlx::query_scalar(
        "select attestation->'evidence'->'exports' from verifications where id = $1",
    )
    .bind(vid)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(exports
        .as_ref()
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|e| {
                    e["stored"].as_bool() == Some(true)
                        && matches!(e["role"].as_str(), Some("project" | "solution"))
                })
                .filter_map(|e| e["sha256"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default())
}

/// Fill what a run's stored export can say exactly. Returns how many it filled. A run whose
/// export is not stored, cannot be read, or gives another statement hash fills nothing: its
/// theorems wait for a new run.
async fn from_export(
    pool: &PgPool,
    blobs: &dyn BlobStore,
    vid: Uuid,
    decls: &[&Missing],
) -> anyhow::Result<usize> {
    let mut filled = 0;
    let mut open: Vec<&Missing> = decls.to_vec();
    for sha in stored_exports(pool, vid).await? {
        if open.is_empty() {
            break;
        }
        let export = match blobs.get(&sha).await {
            Ok(bytes) => match Export::parse(bytes.as_slice(), Limits::default()) {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(run = %vid, export = %sha, error = %e, "a stored export does not parse");
                    continue;
                }
            },
            Err(e) => {
                tracing::warn!(run = %vid, export = %sha, error = %format!("{e:#}"), "a stored export cannot be read");
                continue;
            }
        };
        let mut rest = Vec::new();
        for m in open {
            let exact = export.index_of(&m.name).filter(|&i| {
                m.statement_sha256.as_deref() == Some(hx(&export.statement_hash(i)).as_str())
            });
            let Some(i) = exact else {
                rest.push(m);
                continue;
            };
            filled += sqlx::query(
                "update declarations set statement_constants = $2 where id = $1 and statement_constants is null",
            )
            .bind(m.id)
            .bind(export.statement_constants(i))
            .execute(pool)
            .await?
            .rows_affected() as usize;
        }
        open = rest;
    }
    if !open.is_empty() {
        tracing::info!(run = %vid, declarations = open.len(), "no stored export gives these statement constants exactly");
    }
    Ok(filled)
}
