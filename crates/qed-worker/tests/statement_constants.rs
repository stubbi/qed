//! The statement constants job fills only what stored data says exactly: a declaration with the
//! same statement hash, or the run's stored export whose statement hash matches. Needs
//! `DATABASE_URL`; skipped without it.

use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_verify::export::{Export, Limits, hx};
use qed_worker::backfill;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

/// `theorem t : P := p` and `theorem u : P := p`: each statement mentions `P`; `p` is the proof's.
const EXPORT: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"P"}}
{"in":2,"str":{"pre":0,"str":"p"}}
{"in":3,"str":{"pre":0,"str":"u"}}
{"in":4,"str":{"pre":0,"str":"t"}}
{"il":1,"succ":0}
{"ie":0,"sort":0}
{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":1,"us":[]}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"ie":2,"const":{"name":2,"us":[]}}
{"thm":{"name":4,"levelParams":[],"type":1,"value":2,"all":[4]}}
{"thm":{"name":3,"levelParams":[],"type":1,"value":2,"all":[3]}}
"#;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        4,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

/// A run whose attestation lists one project export, stored or not.
async fn run(pool: &PgPool, export_sha: &str, stored: bool) -> Uuid {
    let att = json!({"evidence": {"exports": [
        {"role": "project", "sha256": export_sha, "bytes": 1, "format_version": "3.1.0", "declarations": 4, "stored": stored}
    ]}});
    sqlx::query_scalar(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('test', now(), now(), 'pass', $1, $2) returning id",
    )
    .bind(att)
    .bind(Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A listed theorem whose latest declaration is `name` in run `vid`, recorded before QED kept
/// statement constants (none) or with `constants`.
async fn theorem(
    pool: &PgPool,
    project: Uuid,
    vid: Uuid,
    name: &str,
    statement_sha256: &str,
    constants: Option<Vec<String>>,
) -> Uuid {
    let did: Uuid = sqlx::query_scalar(
        "insert into declarations (verification_id, name, kind, type_text, type_sha256, statement_sha256, uses, statement_constants)
         values ($1, $2, 'theorem', 'P', 'ab', $3, '{P,p}', $4) returning id",
    )
    .bind(vid)
    .bind(name)
    .bind(statement_sha256)
    .bind(constants)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into theorems (project_id, name, slug, status, latest_declaration_id, latest_verification_id, first_verified_at, last_verified_at)
         values ($1, $2, $3, 'verified', $4, $5, now(), now())",
    )
    .bind(project)
    .bind(name)
    .bind(format!("p/{name}/{}", Uuid::new_v4().simple()))
    .bind(did)
    .bind(vid)
    .execute(pool)
    .await
    .unwrap();
    did
}

async fn constants(pool: &PgPool, did: Uuid) -> Option<Vec<String>> {
    sqlx::query_scalar("select statement_constants from declarations where id = $1")
        .bind(did)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn fills_only_what_stored_data_says_exactly() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let blobs = LocalBlobStore::new(dir.path());
    let sha = blobs.put(EXPORT.as_bytes().to_vec()).await.unwrap();
    let e = Export::parse(EXPORT.as_bytes(), Limits::default()).unwrap();
    let t_stmt = hx(&e.statement_hash(e.index_of("t").unwrap()));
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    let project: Uuid = sqlx::query_scalar(
        "insert into projects (slug, name, source_id) values ('p', 'p', 's') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let stored = run(&pool, &sha, true).await;
    let not_stored = run(&pool, &sha, false).await;
    // From the stored export, whose statement hash for `t` matches.
    let a = theorem(&pool, project, stored, "t", &t_stmt, None).await;
    // In the stored export too, but recorded with another statement hash: left alone.
    let b = theorem(&pool, project, stored, "u", &"0".repeat(64), None).await;
    // Its run kept no export, and no other declaration has its statement: left alone.
    let c = theorem(&pool, project, not_stored, "v", &"1".repeat(64), None).await;
    // Its run kept no export, but another declaration with the same statement hash has them.
    let peer = "2".repeat(64);
    let d = theorem(&pool, project, not_stored, "w", &peer, None).await;
    let _with = theorem(
        &pool,
        project,
        not_stored,
        "x",
        &peer,
        Some(vec!["Q".into()]),
    )
    .await;
    // An empty list is recorded: it is copied as it is, never taken for missing.
    let empty = "3".repeat(64);
    let f = theorem(&pool, project, not_stored, "y", &empty, None).await;
    let _with_empty = theorem(&pool, project, not_stored, "z", &empty, Some(vec![])).await;

    // Two theorems per batch: the chain walks them all, and running it again changes nothing.
    let mut after = None;
    let mut total = backfill::Batch::default();
    let mut batches = 0;
    loop {
        let b = backfill::fill_batch(&pool, &blobs, after, 2).await.unwrap();
        let Some(last) = b.last else { break };
        after = Some(last);
        total.seen += b.seen;
        total.by_statement += b.by_statement;
        total.by_export += b.by_export;
        batches += 1;
    }
    assert!(batches >= 3, "{batches} batches");
    assert_eq!(
        (
            total.seen,
            total.by_statement,
            total.by_export,
            total.left()
        ),
        (5, 2, 1, 2)
    );
    assert_eq!(constants(&pool, a).await, Some(vec!["P".to_string()]));
    assert_eq!(constants(&pool, b).await, None);
    assert_eq!(constants(&pool, c).await, None);
    assert_eq!(constants(&pool, d).await, Some(vec!["Q".to_string()]));
    assert_eq!(constants(&pool, f).await, Some(vec![]));

    let again = backfill::fill_batch(&pool, &blobs, None, 100)
        .await
        .unwrap();
    assert_eq!((again.seen, again.by_statement, again.by_export), (2, 0, 0));
}
