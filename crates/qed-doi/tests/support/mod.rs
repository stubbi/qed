//! Fixtures and a scratch Postgres schema for the integration tests.
// Each test file uses a different part of this module.
#![allow(dead_code)]

use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use qed_doi::{
    Agent, Author, EntryKind, EntryRecord, EntryRef, EntryStatus, NameKind, Paper, Reference, Work,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

pub const PREFIX: &str = "10.82995";
pub const COMMIT: &str = "fc4f59e577feb1a4956671bc04ac18aaaf8cd842";
pub const STATEMENT_SHA: &str = "5f4283d1c85cdc6a21b62107e815b11a5a265633222d72c9e1ade580ed370f75";

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 18, 42, 0).unwrap()
}

pub fn theorem_entry() -> EntryRef {
    EntryRef {
        kind: EntryKind::Theorem,
        id: Uuid::parse_str("8b0e3c52-6a1f-4c7e-9d2a-1f6b5c4d3e2a").unwrap(),
        subject: STATEMENT_SHA.into(),
    }
}

pub fn project_entry() -> EntryRef {
    EntryRef {
        kind: EntryKind::ProjectVersion,
        id: Uuid::parse_str("0303f991-de6c-43fd-acca-ac06c584c5d1").unwrap(),
        subject: COMMIT.into(),
    }
}

pub fn work() -> Work {
    Work {
        name: "Mathlib".into(),
        url_at_commit: format!("https://github.com/leanprover-community/mathlib4/tree/{COMMIT}"),
        commit: COMMIT.into(),
        authors: vec![Author {
            name: "Mathlib contributors".into(),
            kind: Some(NameKind::Organisation),
        }],
    }
}

pub fn theorem_record() -> EntryRecord {
    EntryRecord {
        status: EntryStatus::Verified,
        name: "Nat.exists_infinite_primes".into(),
        statement: Some(
            "theorem Nat.exists_infinite_primes (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p".into(),
        ),
        extra_axioms: vec![],
        work: work(),
        first_verified: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        fields: vec!["mathematics/number-theory".into()],
        papers: vec![
            Paper::Arxiv("2308.07915v2".into()),
            Paper::Doi("https://doi.org/10.4007/annals.2014.179.3.7".into()),
        ],
        references: vec![Reference::Url(
            "https://leanprover-community.github.io/mathlib4_docs/".into(),
        )],
        part_of: Some(format!("{PREFIX}/qed.2612.p0j3c")),
        formalized_by: None,
    }
}

pub fn project_record() -> EntryRecord {
    EntryRecord {
        status: EntryStatus::Verified,
        name: "Mathlib".into(),
        statement: None,
        extra_axioms: vec![],
        work: work(),
        first_verified: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        fields: vec![],
        papers: vec![],
        references: vec![],
        part_of: None,
        formalized_by: None,
    }
}

pub fn agent() -> Agent {
    Agent {
        name: "qed-formalizer".into(),
        model: "claude-opus-5-5".into(),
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
