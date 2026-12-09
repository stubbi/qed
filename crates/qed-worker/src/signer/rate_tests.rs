//! Real PostgreSQL signer-role rate tests. No HTTP Rekor client is used.
use super::*;

async fn reserve_sql(pool: &PgPool, seq: i64) -> Result<(bool, i64), sqlx::Error> {
    sqlx::query_as("select allowed, recent_attempts from log_rekor_reserve_attempt($1)")
        .bind(seq)
        .fetch_one(pool)
        .await
}

async fn role(pool: &PgPool, name: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone().options([("role", name)]))
        .await
        .unwrap()
}

async fn attempts(pool: &PgPool) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar("select count(*) from log_rekor_attempts")
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
async fn durable_attempt_budget_is_atomic_scoped_and_conservative() -> anyhow::Result<()> {
    let Some(admin) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = role(&admin, "qed_signer_access").await;
    let key = LogSigner::generate();
    append(&admin, 1).await?;
    sign_and_anchor_with(&signer, &key, None).await?;
    assert!(reserve_sql(&signer, 2).await.is_err());
    for other in ["qed_web_access", "qed_worker_access"] {
        let other = role(&admin, other).await;
        assert!(reserve_sql(&other, 1).await.is_err());
        assert!(attempts(&other).await.is_err());
    }
    for query in [
        "insert into log_rekor_attempts(head_seq) values(1)",
        "update log_rekor_attempts set attempted_at=now() - interval '2 hours'",
        "delete from log_rekor_attempts",
    ] {
        assert!(sqlx::query(query).execute(&signer).await.is_err());
    }
    // A repeatable-read caller may hold a stale count after the serialization lock.
    // The reservation API must reject such a transaction, not admit an extra request.
    let mut tx = signer.begin().await?;
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *tx)
        .await?;
    assert!(
        sqlx::query("select * from log_rekor_reserve_attempt(1)")
            .execute(&mut *tx)
            .await
            .is_err()
    );
    tx.rollback().await?;

    // Separate database connections represent contenders after a process restart or a
    // second deployment. Every accepted reservation counts even without a successful POST.
    let other_signer = role(&admin, "qed_signer_access").await;
    let results = futures::future::join_all((0..20).map(|i| {
        let p = if i % 2 == 0 { &signer } else { &other_signer };
        reserve_sql(p, 1)
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(results.iter().filter(|(allowed, _)| *allowed).count(), 12);
    assert!(results.iter().all(|(_, n)| *n <= 12));
    assert_eq!(attempts(&signer).await?, 12);
    signer.close().await;
    other_signer.close().await;
    let restarted = role(&admin, "qed_signer_access").await;
    assert_eq!(reserve_sql(&restarted, 1).await?, (false, 12));
    // Future timestamps (a DB clock regression) still count in the window.
    sqlx::query("update log_rekor_attempts set attempted_at=clock_timestamp()+interval '1 hour'")
        .execute(&admin)
        .await?;
    assert_eq!(reserve_sql(&restarted, 1).await?, (false, 12));
    // Simulate enough elapsed time on this disposable fixture; no production timestamps change.
    sqlx::query(
        "update log_rekor_attempts set attempted_at=clock_timestamp()-interval '61 minutes'",
    )
    .execute(&admin)
    .await?;
    assert_eq!(reserve_sql(&restarted, 1).await?, (true, 1));
    assert_eq!(attempts(&restarted).await?, 13);
    let memory = MemoryLog::default();
    assert_eq!(
        sign_and_anchor_with(&restarted, &key, Some(&memory)).await?,
        None
    );
    assert_eq!(anchor_seqs(&admin).await?, vec![1]);
    assert!(reserve_sql(&restarted, 1).await.is_err());
    assert_eq!(attempts(&restarted).await?, 14);
    Ok(())
}

struct FailAlways(AtomicUsize);
#[async_trait::async_trait]
impl TransparencyLog for FailAlways {
    async fn submit(&self, _: &serde_json::Value) -> anyhow::Result<AnchoredEntry> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("fixture remote unavailable")
    }
}

#[tokio::test]
async fn failed_submit_counts_before_call_and_rate_refusal_keeps_head_queued() -> anyhow::Result<()>
{
    let Some(admin) = crate::testing::pool().await else {
        return Ok(());
    };
    let key = LogSigner::generate();
    let remote = FailAlways(AtomicUsize::new(0));
    let signer = as_signer(&admin).await;
    append(&admin, 1).await?;
    for n in 1..=12 {
        assert!(
            sign_and_anchor_with(&signer, &key, Some(&remote))
                .await
                .is_err()
        );
        assert_eq!(attempts(&signer).await?, n);
    }
    signer.close().await;
    let restarted = as_signer(&admin).await;
    assert_eq!(
        sign_and_anchor_with(&restarted, &key, Some(&remote)).await?,
        None
    );
    assert_eq!(remote.0.load(Ordering::SeqCst), 12);
    assert_eq!(head_seqs(&admin).await?, vec![1]);
    assert!(anchor_seqs(&admin).await?.is_empty());
    assert_eq!(attempts(&restarted).await?, 12);
    Ok(())
}

#[test]
fn public_fast_cadence_requires_explicit_exact_opt_in() -> anyhow::Result<()> {
    use crate::config::Config;
    let config = |interval: &str, opt: Option<&str>, rekor: &str| {
        Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
            "QED_REKOR_URL" => Some(rekor.into()),
            "QED_HEAD_INTERVAL_SECS" => Some(interval.into()),
            "QED_FAST_SIGNING_CADENCE" => opt.map(str::to_owned),
            _ => None,
        })
    };
    let public = qed_core::rekor::PUBLIC_GOOD;
    assert!(config("3600", None, public).is_ok());
    assert!(config("300", None, public).is_err());
    assert!(config("300", Some("off"), public).is_err());
    assert!(config("60", Some("on"), public).is_err());
    assert!(config("3600", Some("on"), public).is_err());
    assert!(config("300", Some("yes"), public).is_err());
    assert!(config("300", Some("on"), public).is_ok());
    // The explicitly in-memory integration test service can keep its one-second cadence.
    assert!(config("1", None, "memory").is_ok());
    Ok(())
}

#[tokio::test]
async fn fast_pass_attempts_only_one_anchor_without_skipping_signed_heads() -> anyhow::Result<()> {
    let Some(admin) = crate::testing::pool().await else {
        return Ok(());
    };
    let key = LogSigner::generate();
    let memory = MemoryLog::default();
    let signer = as_signer(&admin).await;
    let span = MAX_INCLUSION_SUFFIX as i64;
    append(&admin, (2 * span + 1) as usize).await?;
    assert_eq!(
        sign_and_anchor_with_cadence(&signer, &key, Some(&memory), true).await?,
        Some((2 * span + 1) as u64)
    );
    let heads = vec![span, 2 * span, 2 * span + 1];
    assert_eq!(head_seqs(&admin).await?, heads);
    assert_eq!(anchor_seqs(&admin).await?, vec![span]);
    assert_eq!(attempts(&signer).await?, 1);
    for n in 2..=3 {
        assert_eq!(
            sign_and_anchor_with_cadence(&signer, &key, Some(&memory), true).await?,
            None
        );
        assert_eq!(anchor_seqs(&admin).await?, heads[..n]);
        assert_eq!(attempts(&signer).await?, n as i64);
    }
    assert_eq!(
        sign_and_anchor_with_cadence(&signer, &key, Some(&memory), true).await?,
        None
    );
    assert_eq!(attempts(&signer).await?, 3);
    Ok(())
}

#[tokio::test]
async fn reservation_failure_never_reaches_provider() -> anyhow::Result<()> {
    let Some(admin) = crate::testing::pool().await else {
        return Ok(());
    };
    let signer = as_signer(&admin).await;
    let key = LogSigner::generate();
    let remote = FailAlways(AtomicUsize::new(0));
    append(&admin, 1).await?;
    sqlx::query(
        "revoke execute on function log_rekor_reserve_attempt(bigint) from qed_signer_access",
    )
    .execute(&admin)
    .await?;
    assert!(
        sign_and_anchor_with(&signer, &key, Some(&remote))
            .await
            .is_err()
    );
    assert_eq!(remote.0.load(Ordering::SeqCst), 0);
    assert_eq!(head_seqs(&admin).await?, vec![1]);
    assert!(anchor_seqs(&admin).await?.is_empty());
    assert_eq!(attempts(&signer).await?, 0);
    Ok(())
}

#[test]
fn fast_cadence_accounts_for_previous_pass_without_catchup() {
    let interval = Duration::from_secs(300);
    assert_eq!(
        next_pass_delay(interval, Duration::from_secs(60), true),
        Duration::from_secs(240)
    );
    assert_eq!(
        next_pass_delay(interval, Duration::from_secs(301), true),
        Duration::ZERO
    );
    // Default release cadence still sleeps the entire interval after each pass.
    assert_eq!(
        next_pass_delay(Duration::from_secs(3600), Duration::from_secs(60), false),
        Duration::from_secs(3600)
    );
}
