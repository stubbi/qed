//! The fault sweep and refusals (`qed_core::refusal`): a candidate whose current inputs the input
//! policy refused is not run again under the verifier that refused them, and runs once more under
//! another. Every other fault is tried again once per sweep, as before. Needs `DATABASE_URL`;
//! skipped without it.

use qed_core::db::refusals;
use qed_core::db::registry::CandidateInput;
use qed_core::refusal::INPUT_POLICY;
use qed_worker::sweep::retry_faults_under;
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

/// Every verify job done, and every candidate back in `fault`: the state the next sweep finds
/// after each run faulted again.
async fn faulted_again(pool: &PgPool) {
    sqlx::query("update jobs set state = 'done' where kind = 'verify'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("update candidates set state = 'fault'")
        .execute(pool)
        .await
        .unwrap();
}

async fn runs_of(pool: &PgPool, candidate: Uuid) -> i64 {
    sqlx::query_scalar(
        "select count(*) from jobs where kind = 'verify' and payload->>'candidate' = $1",
    )
    .bind(candidate.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn refuse(pool: &PgPool, candidate: Uuid, generation: i64, verifier: &str) {
    let verification: Uuid = sqlx::query_scalar(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('test', now(), now(), 'fault', '{}', md5(random()::text)) returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let input = CandidateInput {
        id: candidate,
        generation,
    };
    refusals::record(&mut tx, input, verification, INPUT_POLICY, verifier)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A project that pins ProofWidgets is refused by the dependency scan. Under the verifier that
/// refused it, no sweep runs it again, while a candidate whose kernel ran out of memory is tried
/// again by every sweep. A new verifier runs it once more; refused again, it waits for the next
/// one. New inputs are no longer the refused ones.
#[tokio::test]
async fn the_fault_sweep_runs_a_refused_candidate_once_per_verifier() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL is not set: skipping");
        return;
    };
    sqlx::query("insert into sources (id, name, kind) values ('t', 'T', 'submissions')")
        .execute(&pool)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for name in ["pins-proofwidgets", "out-of-memory"] {
        let id: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, state)
             values ('t', $1, 'build', 'fault') returning id",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        ids.push(id);
    }
    let (refused, oom) = (ids[0], ids[1]);
    let (first, second) = ("a".repeat(64), "b".repeat(64));
    refuse(&pool, refused, 0, &first).await;

    for sweep in ["sweep-1", "sweep-2"] {
        assert_eq!(
            retry_faults_under(&pool, sweep, 200, Some(&first))
                .await
                .unwrap(),
            1,
            "{sweep}"
        );
        faulted_again(&pool).await;
    }
    assert_eq!(
        runs_of(&pool, refused).await,
        0,
        "refused under this verifier"
    );
    assert_eq!(
        runs_of(&pool, oom).await,
        2,
        "any other fault, once per sweep"
    );

    assert_eq!(
        retry_faults_under(&pool, "sweep-3", 200, Some(&second))
            .await
            .unwrap(),
        2
    );
    assert_eq!(runs_of(&pool, refused).await, 1, "once more under another");
    faulted_again(&pool).await;
    refuse(&pool, refused, 0, &second).await;
    assert_eq!(
        retry_faults_under(&pool, "sweep-4", 200, Some(&second))
            .await
            .unwrap(),
        1
    );
    assert_eq!(runs_of(&pool, refused).await, 1, "refused again: it waits");
    faulted_again(&pool).await;

    // Without a verifier to compare with, nothing is left out.
    assert_eq!(
        qed_worker::sweep::retry_faults(&pool, "sweep-5", 200)
            .await
            .unwrap(),
        2
    );
    faulted_again(&pool).await;
    sqlx::query("update candidates set input_generation = input_generation + 1 where id = $1")
        .bind(refused)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        retry_faults_under(&pool, "sweep-6", 200, Some(&second))
            .await
            .unwrap(),
        2,
        "new inputs are not the refused ones"
    );
}
