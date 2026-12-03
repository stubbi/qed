//! Statement constants of theorems recorded before QED kept them: the daily job copies them only
//! from a declaration of a project run with the same statement hash, never twice, and queues one
//! successor per job; the sweep picks the candidates whose theorems still have none; and a theorem
//! always carries its latest declaration's constants. Needs `DATABASE_URL`; skipped without it.

use qed_worker::{backfill, sweep};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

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

/// A run of `kind` (`project` or `pair`, or `private` for a private project run) of a verified
/// candidate.
async fn run(pool: &PgPool, kind: &str) -> (Uuid, Uuid) {
    let (kind, visibility) = match kind {
        "private" => ("project", "private"),
        k => (k, "public"),
    };
    let c: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('s', $1, 'build', '{}', 'verified') returning id",
    )
    .bind(Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into environments (id, toolchain) values ('env-a', 'lean-a') on conflict do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    let v: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, verifier_version, started_at, finished_at, result, attestation, attestation_sha256, kind, visibility, environment_id)
         values ($1, 'test', now(), now(), 'pass', '{}', $2, $3, $4, 'env-a') returning id",
    )
    .bind(c)
    .bind(Uuid::new_v4().to_string())
    .bind(kind)
    .bind(visibility)
    .fetch_one(pool)
    .await
    .unwrap();
    (c, v)
}

async fn declaration(pool: &PgPool, vid: Uuid, stmt: &str, constants: Option<Vec<String>>) -> Uuid {
    sqlx::query_scalar(
        "insert into declarations (verification_id, name, kind, type_text, type_sha256, statement_sha256, axioms, uses, statement_constants)
         values ($1, $2, 'theorem', 'P', 'ab', $3, '{propext}', '{P,p}', $4) returning id",
    )
    .bind(vid)
    .bind(format!("n{}", Uuid::new_v4().simple()))
    .bind(stmt)
    .bind(constants)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A listed theorem whose latest declaration is `did`.
async fn theorem(pool: &PgPool, project: Uuid, did: Uuid, vid: Uuid) -> Uuid {
    let name = format!("t{}", Uuid::new_v4().simple());
    sqlx::query_scalar(
        "insert into theorems (project_id, name, slug, status, latest_declaration_id, latest_verification_id, first_verified_at, last_verified_at)
         values ($1, $2, $3, 'verified', $4, $5, now(), now()) returning id",
    )
    .bind(project)
    .bind(&name)
    .bind(format!("p/{name}"))
    .bind(did)
    .bind(vid)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn on_theorem(pool: &PgPool, tid: Uuid) -> (Option<Vec<String>>, Option<Vec<String>>) {
    sqlx::query_as("select statement_constants, axioms from theorems where id = $1")
        .bind(tid)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn statement_constants_are_copied_only_where_exact() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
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
    let (old_c, old) = run(&pool, "project").await;
    let (_, new) = run(&pool, "project").await;
    let (pair_c, pair) = run(&pool, "pair").await;

    // A theorem carries its latest declaration's constants and axioms (the trigger of 3080).
    let d = declaration(&pool, new, &"9".repeat(64), Some(vec!["Q".into()])).await;
    let recorded = theorem(&pool, project, d, new).await;
    assert_eq!(
        on_theorem(&pool, recorded).await,
        (
            Some(vec!["Q".to_string()]),
            Some(vec!["propext".to_string()])
        )
    );

    // Recorded before 3080, with a peer of a project run: filled.
    let peer = "2".repeat(64);
    let a = theorem(
        &pool,
        project,
        declaration(&pool, old, &peer, None).await,
        old,
    )
    .await;
    declaration(&pool, new, &peer, Some(vec!["R".into()])).await;
    // A peer of a pair run only: left alone (a pair records the statement its page shows).
    let pair_only = "3".repeat(64);
    let b = theorem(
        &pool,
        project,
        declaration(&pool, old, &pair_only, None).await,
        old,
    )
    .await;
    declaration(&pool, pair, &pair_only, Some(vec!["S".into()])).await;
    // A peer of a private run only: left alone, so a private run never shows through.
    let private_only = "6".repeat(64);
    let (_, private) = run(&pool, "private").await;
    let g = theorem(
        &pool,
        project,
        declaration(&pool, old, &private_only, None).await,
        old,
    )
    .await;
    declaration(&pool, private, &private_only, Some(vec!["T".into()])).await;
    // No peer at all: left alone, for the sweep.
    let c = theorem(
        &pool,
        project,
        declaration(&pool, old, &"4".repeat(64), None).await,
        old,
    )
    .await;
    // A peer that mentions no constant: an empty list, copied as it is.
    let empty = "5".repeat(64);
    let e = theorem(
        &pool,
        project,
        declaration(&pool, old, &empty, None).await,
        old,
    )
    .await;
    declaration(&pool, new, &empty, Some(vec![])).await;
    // A pair's theorem recorded before 3080, with a project-run peer of the same statement hash:
    // left alone. Its hash is the solution's statement, which can name a def whose value the
    // page shows; the peer's constants would be the def's name.
    let pair_target = "8".repeat(64);
    let h = theorem(
        &pool,
        project,
        declaration(&pool, pair, &pair_target, None).await,
        pair,
    )
    .await;
    declaration(&pool, new, &pair_target, Some(vec!["H".into()])).await;
    // A theorem of a private project, with a peer: left alone, and never swept.
    let hidden: Uuid = sqlx::query_scalar(
        "insert into projects (slug, name, source_id, visibility) values ('q', 'q', 's', 'private') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let hidden_stmt = "a".repeat(64);
    let (hidden_c, hidden_run) = run(&pool, "project").await;
    let k = theorem(
        &pool,
        hidden,
        declaration(&pool, hidden_run, &hidden_stmt, None).await,
        hidden_run,
    )
    .await;
    declaration(&pool, new, &hidden_stmt, Some(vec!["K".into()])).await;

    // Two theorems per batch: the walk covers all of them.
    let (mut after, mut seen, mut filled, mut batches) = (None, 0, 0, 0);
    loop {
        let x = backfill::fill_batch(&pool, after, 2).await.unwrap();
        let Some(last) = x.last else { break };
        (after, seen, filled, batches) =
            (Some(last), seen + x.seen, filled + x.filled, batches + 1);
    }
    assert!(batches >= 2, "{batches} batches");
    assert_eq!((seen, filled), (6, 2));
    assert_eq!(on_theorem(&pool, h).await.0, None, "a pair's theorem");
    assert_eq!(
        on_theorem(&pool, k).await.0,
        None,
        "a private project's theorem"
    );
    assert_eq!(on_theorem(&pool, a).await.0, Some(vec!["R".to_string()]));
    assert_eq!(on_theorem(&pool, b).await.0, None);
    assert_eq!(on_theorem(&pool, c).await.0, None);
    assert_eq!(on_theorem(&pool, g).await.0, None);
    assert_eq!(on_theorem(&pool, e).await.0, Some(vec![]));
    let fixed: Option<Vec<String>> = sqlx::query_scalar(
        "select d.statement_constants from declarations d join theorems t on t.latest_declaration_id = d.id where t.id = $1",
    )
    .bind(a)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        fixed,
        Some(vec!["R".to_string()]),
        "the declaration is filled too"
    );

    // A second walk changes nothing.
    let again = backfill::fill_batch(&pool, None, 100).await.unwrap();
    assert_eq!((again.seen, again.filled), (4, 0));

    // The sweep re-runs the candidates behind what is left, each once: a candidate whose re-run
    // did not list a stale theorem again is not picked a second time.
    let (other_c, other) = run(&pool, "project").await;
    theorem(
        &pool,
        project,
        declaration(&pool, other, &"7".repeat(64), None).await,
        other,
    )
    .await;
    let served = ["lean-a".to_string()];
    let pick = |n: i64| {
        let pool = pool.clone();
        let served = served.clone();
        async move {
            let mut ids = sweep::constants_candidates(&pool, n, &served)
                .await
                .unwrap();
            ids.sort();
            ids
        }
    };
    // The pair's candidate is re-run like any other: its run records the constants its page
    // shows. The private project's is not.
    let mut want = vec![old_c, other_c, pair_c];
    want.sort();
    assert_eq!(pick(10).await, want);
    assert!(!want.contains(&hidden_c));
    // A toolchain no environment of this worker serves: its candidates would only be skipped.
    assert!(
        sweep::constants_candidates(&pool, 10, &["lean-b".to_string()])
            .await
            .unwrap()
            .is_empty()
    );
    let first = pick(1).await;
    assert_eq!(first.len(), 1);
    let rerun = |c: Uuid, result: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "insert into verifications (candidate_id, verifier_version, started_at, finished_at, result, attestation, attestation_sha256, kind, environment_id)
                 values ($1, 'test', now(), now() + interval '1 minute', $2, '{}', $3, 'project', 'env-a')",
            )
            .bind(c)
            .bind(result)
            .bind(Uuid::new_v4().to_string())
            .execute(&pool)
            .await
            .unwrap();
            let state = if result == "pass" { "verified" } else { result };
            sqlx::query("update candidates set state = $2 where id = $1")
                .bind(c)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    rerun(first[0], "pass").await;
    let left: Vec<Uuid> = want.iter().copied().filter(|c| *c != first[0]).collect();
    assert_eq!(
        pick(10).await,
        left,
        "a re-run that passed is not picked again"
    );
    // A re-run that faulted recorded nothing: the candidate is picked again, three times at most.
    for _ in 0..2 {
        rerun(left[0], "fault").await;
        assert_eq!(pick(10).await, left, "picked again after a fault");
    }
    rerun(left[0], "fault").await;
    assert_eq!(
        pick(10).await,
        left[1..],
        "three faults: left to an operator"
    );

    // A job queues one successor, however often it runs.
    let current = Uuid::new_v4();
    for _ in 0..2 {
        let mut tx = pool.begin().await.unwrap();
        backfill::enqueue_next(&mut tx, current, a, 1, 2)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let (n, payload): (i64, serde_json::Value) = sqlx::query_as(
        "select count(*), min(payload::text)::jsonb from jobs where idempotency_key = $1",
    )
    .bind(format!("{}:after:{current}", backfill::KIND))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (n, payload),
        (1, json!({"after": a, "filled": 1, "left": 2}))
    );
}
