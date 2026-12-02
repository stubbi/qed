//! Fixtures and a scratch Postgres schema for the integration tests.
// Each test file uses a different part of this module.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use qed_review::{InputSource, Prose, ProseKind, ReviewError, ReviewInputs, Subject};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 18, 42, 0).unwrap()
}

pub fn subject() -> Subject {
    Subject {
        theorem_id: Uuid::parse_str("8b0e3c52-6a1f-4c7e-9d2a-1f6b5c4d3e2a").unwrap(),
        statement_sha256: "5f4283d1c85cdc6a21b62107e815b11a5a265633222d72c9e1ade580ed370f75".into(),
    }
}

pub fn inputs() -> ReviewInputs {
    ReviewInputs {
        statement: "theorem Foo.main (n : ℕ) (h : 2 < n) : ∃ p, n ≤ p ∧ Nat.Prime p".into(),
        definitions: vec![],
        notation: vec![],
        prose: vec![Prose {
            kind: ProseKind::Paper,
            locator: "arXiv:2308.07915, Theorem 1".into(),
            text: "For every natural number n there is a prime p with n ≤ p.".into(),
        }],
    }
}

/// A valid "no" for `inputs()`.
pub const NO: &str = r#"{"faithful":"no","summary":"The statement assumes 2 < n; the paper claims it for every n.","issues":[{"kind":"extra_hypothesis","explanation":"The hypothesis h excludes n = 0, 1 and 2.","quotes":[{"source":"statement","text":"(h : 2 < n)"},{"source":"prose","text":"For every natural number n"}]}],"confidence":"high"}"#;

/// A valid "yes" for `inputs()`.
pub const YES: &str = r#"{"faithful":"yes","summary":"For n > 2 the claims coincide, and the case n ≤ 2 is immediate.","issues":[],"confidence":"low"}"#;

/// Inputs by subject; a subject missing from the map has no theorem.
#[derive(Default)]
pub struct Source {
    pub inputs: Mutex<Vec<(Subject, ReviewInputs)>>,
}

impl Source {
    pub fn with(subject: Subject, inputs: ReviewInputs) -> Source {
        Source {
            inputs: Mutex::new(vec![(subject, inputs)]),
        }
    }
}

#[async_trait]
impl InputSource for Source {
    async fn inputs(&self, subject: &Subject) -> Result<Option<ReviewInputs>, ReviewError> {
        Ok(self
            .inputs
            .lock()
            .unwrap()
            .iter()
            .find(|(s, _)| s == subject)
            .map(|(_, i)| i.clone()))
    }
}

/// A pool whose connections use a fresh schema with every migration applied, or `None` when
/// `DATABASE_URL` is not set. Drop the schema with `drop_schema` at the end of the test.
pub async fn database() -> Option<(PgPool, String)> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping the Postgres part of this test");
        return None;
    };
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("connect to DATABASE_URL");
    // In public, so that every test schema finds the operator classes of 0001. Tests run in
    // parallel, and two concurrent `create extension` collide without the lock.
    let mut tx = admin.begin().await.expect("begin");
    sqlx::query("select pg_advisory_xact_lock(7340)")
        .execute(&mut *tx)
        .await
        .expect("lock");
    sqlx::query("create extension if not exists pg_trgm with schema public")
        .execute(&mut *tx)
        .await
        .expect("create pg_trgm");
    tx.commit().await.expect("commit");
    let schema = format!("trust_test_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .expect("create schema");
    admin.close().await;
    let search_path = format!("set search_path to {schema}, public");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            let search_path = search_path.clone();
            Box::pin(async move {
                sqlx::query(&search_path).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .expect("connect with the test schema");
    for path in migrations() {
        let sql = std::fs::read_to_string(&path).expect("read migration");
        sqlx::raw_sql(&sql)
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
    Some((pool, schema))
}

pub async fn drop_schema(pool: PgPool, schema: &str) {
    sqlx::query(&format!("drop schema {schema} cascade"))
        .execute(&pool)
        .await
        .expect("drop schema");
    pool.close().await;
}

/// Every migration of the workspace, in the order sqlx applies them.
pub fn migrations() -> Vec<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("read migrations")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    paths.sort();
    paths
}
