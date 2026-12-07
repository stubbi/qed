//! `qed-worker sign`: the log signer as a process of its own, against Postgres.
#![cfg(unix)]

use std::process::Stdio;
use std::time::Duration;

use qed_core::db::{self, record};
use qed_core::log::LogSigner;
use sqlx::PgPool;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(20);

fn sign(url: &str, key: Option<&str>) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qed-worker"));
    cmd.arg("sign")
        .env_clear()
        .env("DATABASE_URL", url)
        .env("QED_REKOR_URL", "memory")
        .env("QED_HEAD_INTERVAL_SECS", "1")
        .env("RUST_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(key) = key {
        cmd.env("QED_LOG_KEY", key);
    }
    cmd.spawn().unwrap()
}

#[tokio::test]
async fn sign_refuses_to_start_without_a_key() {
    // The key is checked before the database is reached, so no database is needed here.
    let out = timeout(
        WAIT,
        sign("postgres://nobody@127.0.0.1:1/none", None).wait_with_output(),
    )
    .await
    .expect("sign without a key did not stop")
    .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("qed-worker sign needs a key"), "{stderr}");
}

/// Append log entries `from..to`, each for a verification of its own.
async fn append(pool: &PgPool, from: u32, to: u32) {
    for i in from..to {
        let mut tx = pool.begin().await.unwrap();
        append_in(&mut tx, i).await;
        tx.commit().await.unwrap();
    }
}

/// Append the log entry of a new verification, numbered `i`, inside `tx`.
async fn append_in(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, i: u32) {
    let id: Uuid = sqlx::query_scalar(
        "insert into verifications
             (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
         values ('fixture', now(), now(), 'pass', '{}', $1) returning id",
    )
    .bind(format!("{i:064x}"))
    .fetch_one(&mut **tx)
    .await
    .unwrap();
    record::append_log(tx, id, &format!("{i:064x}"))
        .await
        .unwrap();
}

async fn heads(pool: &PgPool) -> (i64, i64) {
    sqlx::query_as(
        "select coalesce(max(h.seq), 0), (select count(*) from log_head_anchors) from log_heads h",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn sign_signs_and_anchors_each_new_head_refuses_a_forged_one_and_stops_on_sigterm() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let admin = db::connect(&url, 2, 10_000).await.unwrap();
    db::create_trgm(&admin).await.unwrap();
    let schema = format!("signer_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-csearch_path%3D{schema},public");
    let pool = db::connect(&url, 4, 10_000).await.unwrap();
    db::migrate(&pool).await.unwrap();
    // The worker appends entries and the signer signs them, each as its access role, as in
    // production (migrations/0401_access_roles.sql).
    let worker = db::connect(
        &format!("{url}&options=-crole%3Dqed_worker_access"),
        2,
        10_000,
    )
    .await
    .unwrap();
    append(&worker, 0, 2).await;

    let key = LogSigner::generate().seed_base64();
    let child = sign(
        &format!("{url}&options=-crole%3Dqed_signer_access"),
        Some(&key),
    );
    // The latest signed sequence and the number of anchored heads.
    let wait_for = |want: (i64, i64)| {
        let pool = pool.clone();
        async move {
            timeout(WAIT, async {
                while heads(&pool).await != want {
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("expected (head seq, anchors) {want:?}"));
        }
    };
    wait_for((2, 1)).await;
    // A head that moves is signed again on the next interval, and that head is anchored too.
    append(&worker, 2, 3).await;
    wait_for((3, 2)).await;

    // The owner's credential can store a head; the worker's no longer can. Here entry 4 and a head at seq 4 with
    // that entry's true digest but no valid signature arrive in one transaction, so the signer
    // never sees the entry without it. The signer neither anchors that head nor signs past it.
    let mut tx = pool.begin().await.unwrap();
    append_in(&mut tx, 3).await;
    sqlx::query(
        "insert into log_heads (seq, head, key_id, signature)
         select 4, entry_sha256, 'ed25519:0', 'AA==' from log_entries where seq = 4",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sleep(Duration::from_secs(3)).await;
    assert_eq!(heads(&pool).await, (4, 2));

    let pid = child.id().unwrap() as libc::pid_t;
    // SAFETY: the child is ours and has not been reaped.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let out = timeout(WAIT, child.wait_with_output())
        .await
        .expect("sign did not stop on SIGTERM")
        .unwrap();
    assert!(out.status.success(), "{}", out.status);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr
            .contains("the last signed head (seq 4) is not an entry of the chain signed with key"),
        "{stderr}"
    );

    worker.close().await;
    pool.close().await;
    sqlx::query(&format!("drop schema {schema} cascade"))
        .execute(&admin)
        .await
        .unwrap();
}
