//! Signing the log head, publishing the key, and anchoring signed heads in Rekor.
//!
//! In production this runs as `qed-worker sign`, a process of its own that holds the signing key
//! and reaches only the database and Rekor. The worker, which runs verifications and parses what
//! they return, then holds no key. The worker can still write the database, so the signer trusts
//! no stored head: it signs only a chain that verifies and extends the last head signed, and
//! anchors only heads that name an entry of that chain and carry its own signature.

use std::sync::Arc;
use std::time::Duration;

use qed_core::db::log as dblog;
use qed_core::log::{LogSigner, publish_key, verify_head};
use qed_core::rekor::{TransparencyLog, check_entry, check_head_entry, hashedrekord_for_head};
use qed_core::shutdown::Shutdown;
use sqlx::PgPool;

use crate::app::App;
use crate::config::Config;

mod database;
mod plan;

/// Sign bounded checkpoints if the chain moved, then anchor a bounded oldest-head batch. Does nothing when
/// the worker has no key.
pub async fn sign_and_anchor(app: &App) -> anyhow::Result<Option<u64>> {
    let Some(signer) = &app.signer else {
        return Ok(None);
    };
    sign_and_anchor_with_cadence(
        &app.pool,
        signer,
        app.rekor.as_deref(),
        app.config.fast_signing_cadence,
    )
    .await
}

/// Sign bounded checkpoints if the chain moved, then anchor a bounded oldest-head batch. The chain is
/// re-checked in full first, including its old prefix. Backlog remains queued for later passes. Nothing is signed or anchored when the chain does not verify, when
/// the last signed head is not an entry of it, or when a head to anchor is not an entry of it or
/// lacks this key's signature.
pub async fn sign_and_anchor_with(
    pool: &PgPool,
    signer: &LogSigner,
    rekor: Option<&dyn TransparencyLog>,
) -> anyhow::Result<Option<u64>> {
    sign_and_anchor_with_cadence(pool, signer, rekor, false).await
}

async fn sign_and_anchor_with_cadence(
    pool: &PgPool,
    signer: &LogSigner,
    rekor: Option<&dyn TransparencyLog>,
    fast_cadence: bool,
) -> anyhow::Result<Option<u64>> {
    let mut connection = database::lock(pool).await?;
    let result = sign_locked(&mut connection, signer, rekor, fast_cadence).await;
    // Release explicitly on normal return and error. Cancellation still closes
    // the dedicated session rather than putting a held lock into the pool.
    let unlocked = database::unlock(&mut connection).await;
    match result {
        Ok(signed) => {
            unlocked?;
            Ok(signed)
        }
        Err(error) => {
            if let Err(unlock_error) = unlocked {
                tracing::warn!(%unlock_error, "signer session will close with its lock");
            }
            Err(error)
        }
    }
}

async fn sign_locked(
    connection: &mut sqlx::PgConnection,
    signer: &LogSigner,
    rekor: Option<&dyn TransparencyLog>,
    fast_cadence: bool,
) -> anyhow::Result<Option<u64>> {
    let pass = database::sign_snapshot(connection, signer, rekor.is_some()).await?;
    if let Some(seq) = pass.signed {
        tracing::info!(seq, validated_seq = pass.validated_seq, remaining_unsigned = pass.remaining_unsigned, key = %signer.key_id(), "signed log checkpoints");
    }
    if let Some(rekor) = rekor {
        let key = signer.verifying_key();
        let published = publish_key(&key)?;
        let max_attempts = if fast_cadence {
            1
        } else {
            plan::ANCHORS_PER_PASS
        };
        let mut remaining = pass.remaining_unanchored + pass.anchors.len() as u64;
        let mut attempts = 0;
        for h in pass.anchors {
            if attempts >= max_attempts {
                break;
            }
            anyhow::ensure!(verify_head(&key, &h), "anchor candidate signature differs");
            if !database::needs_anchor(connection, &h, &published).await? {
                remaining -= 1;
                continue;
            }
            let proposed = hashedrekord_for_head(signer, &h)?;
            let (allowed, recent_attempts) = database::reserve_attempt(connection, h.seq).await?;
            if !allowed {
                tracing::warn!(
                    recent_attempts,
                    remaining,
                    "Rekor rolling attempt budget exhausted"
                );
                break;
            }
            attempts += 1;
            tracing::info!(recent_attempts, remaining, "reserved Rekor attempt");
            let entry =
                tokio::time::timeout(Duration::from_secs(60), rekor.submit(&proposed)).await??;
            check_entry(&proposed, &entry)?;
            check_head_entry(&key, &h, &entry)?;
            dblog::insert_anchor(&mut *connection, h.seq, &entry).await?;
            remaining -= 1;
            tracing::info!(seq = h.seq, rekor_index = entry.log_index, uuid = %entry.uuid, "anchored the head in Rekor");
        }
        if remaining > 0 {
            tracing::info!(remaining, attempts, "signed heads remain queued for Rekor");
        }
    }
    Ok(pass.signed)
}

/// `qed-worker sign-head`: sign the head now and anchor it, as [`serve`] does once. It needs the
/// key and the signer's database role only, so it runs in the signer's pod.
pub async fn sign_once(config: Config) -> anyhow::Result<Option<u64>> {
    let signer = crate::app::log_signer(&config)?.ok_or_else(|| {
        anyhow::anyhow!(
            "qed-worker sign-head needs a key: set QED_LOG_SIGNING_KEY_FILE (PKCS#8 PEM) or QED_LOG_KEY"
        )
    })?;
    let rekor = crate::app::transparency_log(&config)?;
    let pool = qed_core::db::connect(&config.database_url, 2, 120_000).await?;
    sign_and_anchor_with_cadence(
        &pool,
        &signer,
        rekor.as_deref(),
        config.fast_signing_cadence,
    )
    .await
}

/// The opt-in interval is measured from one pass start to the next. A long pass
/// never queues missed ticks; after it finishes, at most one further pass starts.
/// The durable attempt budget still applies to all modes and every invocation.
fn next_pass_delay(interval: Duration, elapsed: Duration, fast_cadence: bool) -> Duration {
    if fast_cadence {
        interval.saturating_sub(elapsed)
    } else {
        interval
    }
}

/// `qed-worker sign`: sign and anchor the head every `QED_HEAD_INTERVAL_SECS` until stopped. It
/// needs the database, the key and, to anchor, `QED_REKOR_URL`; it builds no executor, loads no Lean
/// environment and takes no job. An iteration runs to its end before a signal stops the loop, so a
/// head anchored in Rekor is recorded as anchored.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    let signer = crate::app::log_signer(&config)?.ok_or_else(|| {
        anyhow::anyhow!(
            "qed-worker sign needs a key: set QED_LOG_SIGNING_KEY_FILE (PKCS#8 PEM) or QED_LOG_KEY"
        )
    })?;
    let rekor: Option<Arc<dyn TransparencyLog>> = crate::app::transparency_log(&config)?;
    let mut shutdown = Shutdown::listen()?;
    // Before the database: connecting may take up to two minutes, longer than the probes wait.
    if let Some(addr) = config.http_addr.clone() {
        tokio::spawn(async move {
            if let Err(error) = crate::metrics::serve_health(addr).await {
                tracing::error!(%error, "health endpoint stopped");
            }
        });
    }
    let pool = qed_core::db::connect(&config.database_url, 2, 120_000).await?;
    tokio::select! {
        biased;
        signal = shutdown.wait() => {
            tracing::info!(signal, "stopping while waiting for the schema");
            return Ok(());
        }
        ready = qed_core::db::wait_for_schema(&pool, Duration::from_secs(90)) => ready?,
    }
    let interval = Duration::from_secs(config.head_interval_secs.max(1));
    tracing::info!(
        key = %publish_key(&signer.verifying_key())?.key_id,
        rekor = rekor.is_some(),
        interval_secs = interval.as_secs(),
        fast_cadence = config.fast_signing_cadence,
        "signing the log head"
    );
    loop {
        let started = std::time::Instant::now();
        if let Err(e) = sign_and_anchor_with_cadence(
            &pool,
            &signer,
            rekor.as_deref(),
            config.fast_signing_cadence,
        )
        .await
        {
            tracing::warn!(error = %format!("{e:#}"), "signing the log head failed");
        }
        tokio::select! {
            biased;
            signal = shutdown.wait() => {
                tracing::info!(signal, "stopping");
                return Ok(());
            }
            () = tokio::time::sleep(next_pass_delay(interval, started.elapsed(), config.fast_signing_cadence)) => {}
        }
    }
}

#[cfg(test)]
mod tests;
