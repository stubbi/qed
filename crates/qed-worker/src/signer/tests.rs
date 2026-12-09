//! Database fixtures use the actual signer role and fake Rekor with verifiable Merkle proofs.

use super::*;
use qed_core::{
    log::{Entry, MAX_INCLUSION_SUFFIX, verify_head},
    rekor::{AnchoredEntry, MemoryLog},
};
use sqlx::postgres::PgPoolOptions;
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

async fn as_signer(pool: &PgPool) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            (*pool.connect_options())
                .clone()
                .options([("role", "qed_signer_access")]),
        )
        .await
        .unwrap()
}

// Build a fixture using Entry::next and ordinary verification/log rows, in bounded inserts.
// The owner performs the fixture writes; the signer only has its production access role.
async fn append(pool: &PgPool, count: usize) -> anyhow::Result<()> {
    let mut previous = dblog::latest_entry(pool).await?;
    for offset in (0..count).step_by(512) {
        let mut ids = Vec::new();
        let mut seq = Vec::new();
        let mut prev = Vec::new();
        let mut att = Vec::new();
        let mut digest = Vec::new();
        for _ in offset..count.min(offset + 512) {
            let next = previous.as_ref().map_or(1, |e| e.seq + 1);
            let entry = Entry::next(previous.as_ref(), &format!("{next:064x}"));
            ids.push(Uuid::new_v4());
            seq.push(entry.seq as i64);
            prev.push(entry.prev.clone());
            att.push(entry.attestation_sha256.clone());
            digest.push(entry.entry_sha256.clone());
            previous = Some(entry);
        }
        let mut tx = pool.begin().await?;
        sqlx::query(
            "insert into verifications(id,verifier_version,started_at,finished_at,result,attestation,attestation_sha256)
             select id,'fixture',now(),now(),'pass','{}',sha from unnest($1::uuid[],$2::text[]) as f(id,sha)",
        )
        .bind(&ids).bind(&att).execute(&mut *tx).await?;
        sqlx::query(
            "insert into log_entries(seq,prev,verification_id,attestation_sha256,entry_sha256)
             select seq,prev,id,att,digest from unnest($1::bigint[],$2::text[],$3::uuid[],$4::text[],$5::text[]) as f(seq,prev,id,att,digest)",
        )
        .bind(&seq).bind(&prev).bind(&ids).bind(&att).bind(&digest).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn head_seqs(pool: &PgPool) -> anyhow::Result<Vec<i64>> {
    Ok(sqlx::query_scalar("select seq from log_heads order by seq")
        .fetch_all(pool)
        .await?)
}
async fn anchor_seqs(pool: &PgPool) -> anyhow::Result<Vec<i64>> {
    Ok(
        sqlx::query_scalar("select seq from log_head_anchors order by seq")
            .fetch_all(pool)
            .await?,
    )
}

#[tokio::test]
async fn signs_bounded_intervals_and_checks_every_anchor() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let memory = MemoryLog::default();
    let span = MAX_INCLUSION_SUFFIX as i64;
    append(&pool, (2 * span + 17) as usize).await?;
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        Some((2 * span + 17) as u64)
    );
    let expected = vec![span, 2 * span, 2 * span + 17];
    assert_eq!(head_seqs(&pool).await?, expected);
    assert_eq!(anchor_seqs(&pool).await?, expected);
    let latest = dblog::latest_head(&pool).await?.unwrap();
    assert!(verify_head(&key.verifying_key(), &latest));
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        None
    );
    assert_eq!(anchor_seqs(&pool).await?, expected);
    Ok(())
}

#[tokio::test]
async fn bounded_backlog_resumes_without_skipping_heads_or_anchors() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let memory = MemoryLog::default();
    let span = MAX_INCLUSION_SUFFIX as i64;
    let full = 8 * span + 1;
    append(&pool, full as usize).await?;
    assert_eq!(
        sign_and_anchor_with(&signer, &key, None).await?,
        Some((8 * span) as u64)
    );
    let first = (1..=8).map(|i| i * span).collect::<Vec<_>>();
    assert_eq!(head_seqs(&pool).await?, first);
    assert!(anchor_seqs(&pool).await?.is_empty());
    // Simulate a restarted signer with the same key. The ninth signed head stays queued.
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        Some(full as u64)
    );
    assert_eq!(anchor_seqs(&pool).await?, first);
    let mut all = first;
    all.push(full);
    assert_eq!(head_seqs(&pool).await?, all);
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        None
    );
    assert_eq!(anchor_seqs(&pool).await?, all);
    Ok(())
}

#[tokio::test]
async fn invalid_later_entry_never_signs_an_earlier_checkpoint() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let memory = MemoryLog::default();
    let count = MAX_INCLUSION_SUFFIX + 17;
    append(&pool, count).await?;
    // Test the link and checksum of the final row, after an otherwise planned checkpoint.
    sqlx::query("update log_entries set prev = $1 where seq = $2")
        .bind("f".repeat(64))
        .bind(count as i64)
        .execute(&pool)
        .await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&memory))
            .await
            .is_err()
    );
    assert!(head_seqs(&pool).await?.is_empty());
    assert!(anchor_seqs(&pool).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn gaps_and_rewritten_old_prefix_fail_closed() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    append(&pool, 3).await?;
    let memory = MemoryLog::default();
    sign_and_anchor_with(&signer, &key, Some(&memory)).await?;
    append(&pool, 3).await?;
    // An older prefix is still validated even when the previous head already exists.
    sqlx::query("update log_entries set attestation_sha256=$1 where seq=1")
        .bind("f".repeat(64))
        .execute(&pool)
        .await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&memory))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![3]);
    sqlx::query("update log_entries set attestation_sha256=$1 where seq=1")
        .bind(format!("{:064x}", 1))
        .execute(&pool)
        .await?;
    sqlx::query("delete from log_entries where seq=4")
        .execute(&pool)
        .await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&memory))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![3]);
    assert_eq!(anchor_seqs(&pool).await?, vec![3]);
    Ok(())
}

#[tokio::test]
async fn forged_older_unanchored_head_prevents_new_signatures() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    append(&pool, 2).await?;
    let latest = dblog::latest_entry(&pool).await?.unwrap();
    dblog::insert_head(&pool, &key.sign_head(latest.seq, &latest.entry_sha256)).await?;
    sqlx::query(
        "insert into log_heads(seq,head,key_id,signature)
       select seq,entry_sha256,$1,'AA==' from log_entries where seq=1",
    )
    .bind(key.key_id())
    .execute(&pool)
    .await?;
    append(&pool, 1).await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&MemoryLog::default()))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![1, 2]);
    assert!(anchor_seqs(&pool).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn wrong_published_key_never_signs() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let mut wrong = publish_key(&LogSigner::generate().verifying_key())?;
    wrong.key_id = key.key_id();
    dblog::publish_key(&pool, &wrong).await?;
    append(&pool, 1).await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&MemoryLog::default()))
            .await
            .is_err()
    );
    assert!(head_seqs(&pool).await?.is_empty());
    assert!(anchor_seqs(&pool).await?.is_empty());
    Ok(())
}

struct FailSecond {
    inner: MemoryLog,
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl TransparencyLog for FailSecond {
    async fn submit(&self, proposed: &serde_json::Value) -> anyhow::Result<AnchoredEntry> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 1 {
            // Preserve the fake log's real Merkle proof, but return the wrong UUID.
            let mut bad = self.inner.submit(proposed).await?;
            bad.uuid = "bad".into();
            Ok(bad)
        } else {
            self.inner.submit(proposed).await
        }
    }
}

#[tokio::test]
async fn bad_anchor_response_keeps_prior_anchor_and_all_signed_heads_for_retry()
-> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let memory = FailSecond {
        inner: MemoryLog::default(),
        calls: AtomicUsize::new(0),
    };
    let span = MAX_INCLUSION_SUFFIX as i64;
    append(&pool, (2 * span + 1) as usize).await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&memory))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![span, 2 * span, 2 * span + 1]);
    assert_eq!(anchor_seqs(&pool).await?, vec![span]);
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        None
    );
    assert_eq!(
        anchor_seqs(&pool).await?,
        vec![span, 2 * span, 2 * span + 1]
    );
    Ok(())
}

#[tokio::test]
async fn valid_chain_rewritten_under_latest_signature_is_not_signed() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    append(&pool, 3).await?;
    let memory = MemoryLog::default();
    sign_and_anchor_with(&signer, &key, Some(&memory)).await?;
    // A new independently consistent chain must still contain the old signed head.
    let mut previous = None;
    for seq in 1..=4 {
        let entry = Entry::next(previous.as_ref(), &format!("{:064x}", 100 + seq));
        if seq <= 3 {
            sqlx::query("update log_entries set prev=$1, attestation_sha256=$2, entry_sha256=$3 where seq=$4")
                .bind(&entry.prev).bind(&entry.attestation_sha256).bind(&entry.entry_sha256).bind(seq as i64)
                .execute(&pool).await?;
        }
        previous = Some(entry);
    }
    append(&pool, 1).await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&memory))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![3]);
    assert_eq!(anchor_seqs(&pool).await?, vec![3]);
    Ok(())
}

#[tokio::test]
async fn unanchored_head_beyond_batch_still_checked_before_any_signature() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    append(&pool, 11).await?;
    for entry in record_entries(&pool).await?.into_iter().take(10) {
        let mut h = key.sign_head(entry.seq, &entry.entry_sha256);
        if entry.seq == 9 {
            h.signature = "AA==".into();
        }
        dblog::insert_head(&pool, &h).await?;
    }
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&MemoryLog::default()))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, (1..=10).collect::<Vec<_>>());
    assert!(anchor_seqs(&pool).await?.is_empty());
    Ok(())
}

async fn record_entries(pool: &PgPool) -> anyhow::Result<Vec<Entry>> {
    qed_core::db::record::all_entries(pool).await
}

struct PendingRekor {
    entered: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl TransparencyLog for PendingRekor {
    async fn submit(&self, _proposed: &serde_json::Value) -> anyhow::Result<AnchoredEntry> {
        self.entered.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn cancelled_anchor_pass_releases_session_lock_and_remaining_work() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = Arc::new(LogSigner::generate());
    append(&pool, 2).await?;
    let waiting = Arc::new(PendingRekor {
        entered: tokio::sync::Notify::new(),
    });
    let task = tokio::spawn({
        let signer = signer.clone();
        let key = key.clone();
        let waiting = waiting.clone();
        async move { sign_and_anchor_with(&signer, &key, Some(waiting.as_ref())).await }
    });
    tokio::time::timeout(Duration::from_secs(5), waiting.entered.notified()).await?;
    assert_eq!(head_seqs(&pool).await?, vec![2]);
    // The competing signer cannot create a new plan while the first holds its
    // session lock. Appending entries remains independent of signing.
    append(&pool, 1).await?;
    assert!(sign_and_anchor_with(&signer, &key, None).await.is_err());
    assert_eq!(head_seqs(&pool).await?, vec![2]);
    let reserved: i64 = sqlx::query_scalar("select count(*) from log_rekor_attempts")
        .fetch_one(&signer)
        .await?;
    assert_eq!(reserved, 1); // committed before the fake provider began waiting
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let memory = MemoryLog::default();
    // close_on_drop cleans the held session asynchronously; prove it is never
    // returned to a pool connection that keeps the lock.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match sign_and_anchor_with(&signer, &key, Some(&memory)).await {
                Ok(result) => {
                    assert_eq!(result, Some(3));
                    break;
                }
                Err(error) => {
                    assert!(error.to_string().contains("another signer"));
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
    })
    .await?;
    assert_eq!(head_seqs(&pool).await?, vec![2, 3]);
    assert_eq!(anchor_seqs(&pool).await?, vec![2, 3]);
    let reserved: i64 = sqlx::query_scalar("select count(*) from log_rekor_attempts")
        .fetch_one(&signer)
        .await?;
    assert_eq!(reserved, 3); // abandoned attempt remains counted across restart
    Ok(())
}

#[tokio::test]
async fn anchored_old_key_does_not_break_operator_rotated_latest_key() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let old = LogSigner::generate();
    let new = LogSigner::generate();
    let memory = MemoryLog::default();
    append(&pool, 1).await?;
    sign_and_anchor_with(&signer, &old, Some(&memory)).await?;
    append(&pool, 1).await?;
    // No automatic rotation: the old latest must still be verified.
    assert!(
        sign_and_anchor_with(&signer, &new, Some(&memory))
            .await
            .is_err()
    );
    assert_eq!(head_seqs(&pool).await?, vec![1]);
    let tail = dblog::latest_entry(&pool).await?.unwrap();
    dblog::insert_head(&pool, &new.sign_head(tail.seq, &tail.entry_sha256)).await?;
    append(&pool, 1).await?;
    assert_eq!(
        sign_and_anchor_with(&signer, &new, Some(&memory)).await?,
        Some(3)
    );
    assert_eq!(head_seqs(&pool).await?, vec![1, 2, 3]);
    assert_eq!(anchor_seqs(&pool).await?, vec![1, 2, 3]);
    Ok(())
}

#[tokio::test]
async fn failed_checkpoint_insert_rolls_back_entire_signature_batch() -> anyhow::Result<()> {
    let Some(pool) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let span = MAX_INCLUSION_SUFFIX as i64;
    append(&pool, (2 * span + 1) as usize).await?;
    sqlx::query(&format!(
        "alter table log_heads add constraint fixture_refuse_second check (seq <> {})",
        2 * span
    ))
    .execute(&pool)
    .await?;
    // The first insert was valid, but the second must roll back all of them.
    assert!(sign_and_anchor_with(&signer, &key, None).await.is_err());
    assert!(head_seqs(&pool).await?.is_empty());
    assert!(anchor_seqs(&pool).await?.is_empty());
    let keys = sqlx::query_scalar::<_, i64>("select count(*) from signing_keys")
        .fetch_one(&pool)
        .await?;
    assert_eq!(keys, 0);
    sqlx::query("alter table log_heads drop constraint fixture_refuse_second")
        .execute(&pool)
        .await?;
    let memory = MemoryLog::default();
    sign_and_anchor_with(&signer, &key, Some(&memory)).await?;
    assert_eq!(head_seqs(&pool).await?, vec![span, 2 * span, 2 * span + 1]);
    assert_eq!(anchor_seqs(&pool).await?, head_seqs(&pool).await?);
    Ok(())
}

/// Measure the actual bounded signer against real PostgreSQL and the in-memory
/// Merkle log. Run explicitly on a disposable local database; never contact Rekor.
#[tokio::test]
#[ignore = "local synthetic 100,000-entry throughput measurement"]
async fn benchmark_bounded_signer_100k() -> anyhow::Result<()> {
    use std::time::Instant;
    let pool = crate::testing::pool()
        .await
        .ok_or_else(|| anyhow::anyhow!("benchmark needs a disposable DATABASE_URL"))?;
    let signer = as_signer(&pool).await;
    let key = LogSigner::generate();
    let memory = MemoryLog::default();
    append(&pool, 1_000).await?;
    let time = Instant::now();
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        Some(1_000)
    );
    println!(
        "initial_entries=1000 heads=1 anchors=1 pass_ms={:.3}",
        time.elapsed().as_secs_f64() * 1000.0
    );

    let time = Instant::now();
    append(&pool, 99_000).await?;
    println!(
        "fixture_append_entries=99000 ms={:.3}",
        time.elapsed().as_secs_f64() * 1000.0
    );
    let mut expected = 1_000;
    let mut head_count = 1;
    for pass in 1..=4 {
        // This disposable fixture simulates the ordinary hour between passes.
        // The timed operation still uses the actual durable reservation gate.
        sqlx::query(
            "update log_rekor_attempts set attempted_at=clock_timestamp()-interval '2 hours'",
        )
        .execute(&pool)
        .await?;
        expected =
            (expected + (plan::CHECKPOINTS_PER_PASS * MAX_INCLUSION_SUFFIX) as u64).min(100_000);
        let time = Instant::now();
        assert_eq!(
            sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
            Some(expected)
        );
        let elapsed = time.elapsed();
        let heads = head_seqs(&pool).await?;
        assert_eq!(anchor_seqs(&pool).await?, heads);
        let new = heads.len() - head_count;
        assert!(new <= plan::CHECKPOINTS_PER_PASS);
        println!(
            "entries=100000 backlog_pass={pass} new_heads={new} new_anchors={new} signed_seq={expected} pass_ms={:.3}",
            elapsed.as_secs_f64() * 1000.0
        );
        head_count = heads.len();
    }
    assert_eq!(expected, 100_000);
    let time = Instant::now();
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        None
    );
    println!(
        "entries=100000 no_op_pass_ms={:.3}",
        time.elapsed().as_secs_f64() * 1000.0
    );
    append(&pool, 10).await?;
    let time = Instant::now();
    assert_eq!(
        sign_and_anchor_with(&signer, &key, Some(&memory)).await?,
        Some(100_010)
    );
    println!(
        "entries=100010 incremental_head=1 anchor=1 pass_ms={:.3}",
        time.elapsed().as_secs_f64() * 1000.0
    );
    let heads = head_seqs(&pool).await?;
    assert_eq!(heads.len(), 27);
    assert_eq!(anchor_seqs(&pool).await?, heads);
    assert!(
        heads
            .windows(2)
            .all(|w| w[1] - w[0] <= MAX_INCLUSION_SUFFIX as i64)
    );
    let latest = dblog::latest_head(&pool).await?.unwrap();
    assert!(verify_head(&key.verifying_key(), &latest));
    Ok(())
}

#[path = "rate_tests.rs"]
mod rate_tests;
