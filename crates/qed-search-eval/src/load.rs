//! Load a corpus into an empty QED database, as the worker would list it after one passing run of
//! each library: a project, a build and a verification per library, a declaration and a listed
//! theorem per theorem, the search vector `read::search::SEARCH_VECTOR_SQL` writes, the shape
//! index, and the summary views search reads (`web_usage_stats`, `web_search_words`).
//!
//! Every verification it writes is a benchmark fixture and says so in its attestation. The
//! database is for the benchmark only: loading refuses one that already lists theorems.

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::corpus::Theorem;

/// Rows per insert.
const BATCH: usize = 5000;

/// The environment of the corpus.
pub const ENVIRONMENT: &str = "v4.36.0-54500a67";

/// What loading took.
#[derive(Debug, Default, Clone)]
pub struct Loaded {
    pub theorems: usize,
    pub shapes: usize,
    pub seconds: f64,
}

fn sha256_hex(parts: &[&str]) -> String {
    hex::encode(Sha256::digest(parts.join("\n").as_bytes()))
}

/// `read::search::SEARCH_VECTOR_SQL` over the columns of an `unnest`: the name text, the title,
/// the docstring and the statement.
pub fn search_vector_of_columns() -> String {
    qed_core::read::search::SEARCH_VECTOR_SQL
        .replace("$4", "u.type_text")
        .replace("$3", "u.doc")
        .replace("$2", "u.title")
        .replace("$1", "u.name_text")
}

/// Apply the migrations and load `theorems`, then compute the shape index and the summary views.
pub async fn load(pool: &PgPool, theorems: &[Theorem]) -> anyhow::Result<Loaded> {
    let started = Instant::now();
    sqlx::migrate!("../../migrations")
        .run(pool)
        .await
        .context("applying migrations")?;
    let listed: i64 = sqlx::query_scalar("select count(*) from theorems")
        .fetch_one(pool)
        .await?;
    if listed > 0 {
        bail!("the database already lists {listed} theorems; the benchmark loads an empty one");
    }
    let mut by_library: BTreeMap<&str, Vec<&Theorem>> = BTreeMap::new();
    for t in theorems {
        by_library.entry(&t.library).or_default().push(t);
    }
    let at = sqlx::types::chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")?
        .with_timezone(&sqlx::types::chrono::Utc);
    sqlx::query(
        "insert into sources (id, name, kind, description, config)
         values ('search-eval', 'Search benchmark', 'library',
                 'Declarations loaded by qed-search-eval to measure search. Not verified by QED.',
                 '{\"fixture\": true}')",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into environments (id, toolchain, packages, kernels)
         values ($1, 'leanprover/lean4:v4.36.0', '{}', '[]')",
    )
    .bind(ENVIRONMENT)
    .execute(pool)
    .await?;
    let vector = search_vector_of_columns();
    let mut out = Loaded::default();
    for (library, rows) in by_library {
        let slug = format!("eval-{}", library.to_lowercase());
        let project: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name, licence, description, fields)
             values ($1, 'search-eval', $2, 'Apache-2.0', 'A library loaded by the search benchmark.', '{mathematics}')
             returning id",
        )
        .bind(&slug)
        .bind(library)
        .fetch_one(pool)
        .await?;
        let build: Uuid = sqlx::query_scalar(
            "insert into builds (project_id, commit, environment_id, toolchain, manifest_sha256, created_at)
             values ($1, $2, $3, 'leanprover/lean4:v4.36.0', $4, $5) returning id",
        )
        .bind(project)
        .bind(sha256_hex(&["commit", library])[..40].to_string())
        .bind(ENVIRONMENT)
        .bind(sha256_hex(&["manifest", library]))
        .bind(at)
        .fetch_one(pool)
        .await?;
        let attestation = serde_json::json!({"fixture": "qed-search-eval", "library": library});
        let verification: Uuid = sqlx::query_scalar(
            "insert into verifications (build_id, environment_id, verifier_version, started_at, finished_at, result,
                                        kernels, stats, attestation, attestation_sha256, created_at)
             values ($1, $2, 'qed-search-eval', $3, $3, 'pass', '[]', '{}', $4, $5, $3) returning id",
        )
        .bind(build)
        .bind(ENVIRONMENT)
        .bind(at)
        .bind(&attestation)
        .bind(sha256_hex(&["attestation", library]))
        .fetch_one(pool)
        .await?;
        for chunk in rows.chunks(BATCH) {
            insert(pool, project, &slug, verification, chunk, at, &vector).await?;
            out.theorems += chunk.len();
        }
    }
    loop {
        let n = qed_core::read::shapes::index_pending(pool, BATCH as i64).await?;
        if n == 0 {
            break;
        }
        out.shapes += n;
    }
    qed_core::read::stats::refresh_slow(pool).await?;
    qed_core::read::stats::refresh(pool).await?;
    sqlx::query("vacuum analyze").execute(pool).await?;
    out.seconds = started.elapsed().as_secs_f64();
    Ok(out)
}

async fn insert(
    pool: &PgPool,
    project: Uuid,
    slug: &str,
    verification: Uuid,
    rows: &[&Theorem],
    at: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>,
    vector: &str,
) -> anyhow::Result<()> {
    let col = |f: &dyn Fn(&Theorem) -> String| rows.iter().map(|t| f(t)).collect::<Vec<_>>();
    let names = col(&|t| t.name.clone());
    let modules = col(&|t| t.module.clone());
    let lines: Vec<Option<i32>> = rows.iter().map(|t| t.line).collect();
    let types = col(&|t| t.type_text.clone());
    let type_shas = col(&|t| sha256_hex(&["type", &t.type_text]));
    let statement_shas = col(&|t| sha256_hex(&["statement", &t.type_text]));
    let docs: Vec<Option<String>> = rows.iter().map(|t| t.docstring.clone()).collect();
    let uses: Vec<serde_json::Value> = rows.iter().map(|t| serde_json::json!(t.uses)).collect();
    let mut tx = pool.begin().await?;
    let ids: Vec<(String, Uuid)> = sqlx::query_as(
        "insert into declarations (verification_id, name, kind, module, line, type_text, type_sha256, statement_sha256,
                                   docstring, uses)
         select $1, u.name, 'theorem', u.module, u.line, u.type_text, u.type_sha256, u.stmt, u.doc,
                array(select jsonb_array_elements_text(u.uses))
         from unnest($2::text[], $3::text[], $4::int[], $5::text[], $6::text[], $7::text[], $8::text[], $9::jsonb[])
              as u(name, module, line, type_text, type_sha256, stmt, doc, uses)
         returning name, id",
    )
    .bind(verification)
    .bind(&names)
    .bind(&modules)
    .bind(&lines)
    .bind(&types)
    .bind(&type_shas)
    .bind(&statement_shas)
    .bind(&docs)
    .bind(&uses)
    .fetch_all(&mut *tx)
    .await?;
    let id_of: std::collections::HashMap<String, Uuid> = ids.into_iter().collect();
    let decls: Vec<Uuid> = names.iter().map(|n| id_of[n]).collect();
    let slugs: Vec<String> = names.iter().map(|n| format!("{slug}/{n}")).collect();
    let titles: Vec<Option<String>> = rows
        .iter()
        .map(|t| qed_core::read::search::title_of(t.docstring.as_deref()).map(String::from))
        .collect();
    let name_texts: Vec<String> = names
        .iter()
        .map(|n| qed_core::read::search::name_text(n))
        .collect();
    sqlx::query(&format!(
        "insert into theorems (project_id, name, slug, title, fields, latest_declaration_id, latest_verification_id,
                               status, statement_sha256, first_verified_at, last_verified_at, search)
         select $1, u.name, u.slug, u.title, '{{mathematics}}', u.decl, $2, 'verified', u.stmt, $3, $3, {vector}
         from unnest($4::text[], $5::text[], $6::text[], $7::uuid[], $8::text[], $9::text[], $10::text[], $11::text[])
              as u(name, slug, title, decl, stmt, name_text, doc, type_text)"
    ))
    .bind(project)
    .bind(verification)
    .bind(at)
    .bind(&names)
    .bind(&slugs)
    .bind(&titles)
    .bind(&decls)
    .bind(&statement_shas)
    .bind(&name_texts)
    .bind(&docs)
    .bind(&types)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_search_vector_reads_the_unnest_columns() {
        let v = super::search_vector_of_columns();
        for c in ["u.name_text", "u.title", "u.doc", "u.type_text"] {
            assert!(v.contains(c), "{v}");
        }
        assert!(!v.contains('$'), "{v}");
    }
}
