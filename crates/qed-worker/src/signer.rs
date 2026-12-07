//! Signing the log head, publishing the key, and anchoring signed heads in Rekor.
//!
//! In production this runs as `qed-worker sign`, a process of its own that holds the signing key
//! and reaches only the database and Rekor. The worker, which runs verifications and parses what
//! they return, then holds no key. The worker can still write the database, so the signer trusts
//! no stored head: it signs only a chain that verifies and extends the last head signed, and
//! anchors only heads that name an entry of that chain and carry its own signature.

use std::sync::Arc;
use std::time::Duration;

use qed_core::db::{log as dblog, record};
use qed_core::log::{LogSigner, names_entry, publish_key, verify_chain, verify_head};
use qed_core::rekor::{TransparencyLog, check_entry, hashedrekord_for_head};
use qed_core::shutdown::Shutdown;
use sqlx::PgPool;

use crate::app::App;
use crate::config::Config;

/// Sign the current head if it moved, then anchor every head not yet anchored. Does nothing when
/// the worker has no key.
pub async fn sign_and_anchor(app: &App) -> anyhow::Result<Option<u64>> {
    let Some(signer) = &app.signer else {
        return Ok(None);
    };
    sign_and_anchor_with(&app.pool, signer, app.rekor.as_deref()).await
}

/// Sign the current head if it moved, then anchor every head not yet anchored. The chain is
/// re-checked in full first. Nothing is signed or anchored when the chain does not verify, when
/// the last signed head is not an entry of it, or when a head to anchor is not an entry of it or
/// lacks this key's signature.
pub async fn sign_and_anchor_with(
    pool: &PgPool,
    signer: &LogSigner,
    rekor: Option<&dyn TransparencyLog>,
) -> anyhow::Result<Option<u64>> {
    dblog::publish_key(pool, &publish_key(&signer.verifying_key())?).await?;
    let entries = record::all_entries(pool).await?;
    let Some(head) =
        verify_chain(&entries).map_err(|e| anyhow::anyhow!("the log does not verify: {e}"))?
    else {
        return Ok(None);
    };
    let latest = dblog::latest_head(pool).await?;
    let key = signer.verifying_key();
    if let Some(l) = &latest {
        // A head with this key's signature is one this signer wrote. After a key rotation the
        // last head carries the old key; signing resumes once a head of the new key is stored by
        // `qed-worker sign-head`, run by the operator.
        anyhow::ensure!(
            names_entry(&entries, l.seq, &l.head) && verify_head(&key, l),
            "the last signed head (seq {}) is not an entry of the chain signed with key {}: the \
             chain was rewritten or the head was not signed by this signer; nothing is signed \
             until this is resolved",
            l.seq,
            signer.key_id()
        );
    }
    let mut signed = None;
    if latest.as_ref().map(|h| h.seq) != Some(head.seq) {
        let h = signer.sign_head(head.seq, &head.entry_sha256);
        if dblog::insert_head(pool, &h).await? {
            tracing::info!(seq = h.seq, head = %h.head, key = %h.key_id, "signed the log head");
            signed = Some(h.seq);
        }
    }
    if let Some(rekor) = rekor {
        for h in dblog::unanchored_heads(pool).await? {
            anyhow::ensure!(
                names_entry(&entries, h.seq, &h.head) && verify_head(&key, &h),
                "the head at seq {} is not an entry of the chain signed with key {}; it is not \
                 anchored",
                h.seq,
                signer.key_id()
            );
            let proposed = hashedrekord_for_head(signer, &h)?;
            let entry =
                tokio::time::timeout(Duration::from_secs(60), rekor.submit(&proposed)).await??;
            check_entry(&proposed, &entry)?;
            dblog::insert_anchor(pool, h.seq, &entry).await?;
            tracing::info!(seq = h.seq, rekor_index = entry.log_index, uuid = %entry.uuid, "anchored the head in Rekor");
        }
    }
    Ok(signed)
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
    sign_and_anchor_with(&pool, &signer, rekor.as_deref()).await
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
        "signing the log head"
    );
    loop {
        if let Err(e) = sign_and_anchor_with(&pool, &signer, rekor.as_deref()).await {
            tracing::warn!(error = %format!("{e:#}"), "signing the log head failed");
        }
        tokio::select! {
            biased;
            signal = shutdown.wait() => {
                tracing::info!(signal, "stopping");
                return Ok(());
            }
            () = tokio::time::sleep(interval) => {}
        }
    }
}
