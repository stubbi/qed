//! Signing the log head, publishing the key, and anchoring signed heads in Rekor.

use qed_core::db::{log as dblog, record};
use qed_core::log::{publish_key, verify_chain};
use qed_core::rekor::{check_entry, hashedrekord_for_head};

use crate::app::App;

/// Sign the current head if it moved, then anchor every head not yet anchored. The chain is
/// re-checked in full before a head is signed: QED never signs a chain that does not verify.
pub async fn sign_and_anchor(app: &App) -> anyhow::Result<Option<u64>> {
    let Some(signer) = &app.signer else {
        return Ok(None);
    };
    dblog::publish_key(&app.pool, &publish_key(&signer.verifying_key())?).await?;
    let entries = record::all_entries(&app.pool).await?;
    let Some(head) =
        verify_chain(&entries).map_err(|e| anyhow::anyhow!("the log does not verify: {e}"))?
    else {
        return Ok(None);
    };
    let latest = dblog::latest_head(&app.pool).await?;
    let mut signed = None;
    if latest.as_ref().map(|h| h.seq) != Some(head.seq) {
        let h = signer.sign_head(head.seq, &head.entry_sha256);
        if dblog::insert_head(&app.pool, &h).await? {
            if let Err(error) = crate::metrics::refresh_head(&app.pool).await {
                tracing::warn!(%error, "refreshing signed head metrics failed");
            }
            tracing::info!(seq = h.seq, head = %h.head, key = %h.key_id, "signed the log head");
            signed = Some(h.seq);
        }
    }
    if let Some(rekor) = &app.rekor {
        for h in dblog::unanchored_heads(&app.pool).await? {
            let proposed = hashedrekord_for_head(signer, &h)?;
            let entry =
                tokio::time::timeout(std::time::Duration::from_secs(60), rekor.submit(&proposed))
                    .await??;
            check_entry(&proposed, &entry)?;
            dblog::insert_anchor(&app.pool, h.seq, &entry).await?;
            tracing::info!(seq = h.seq, rekor_index = entry.log_index, uuid = %entry.uuid, "anchored the head in Rekor");
        }
    }
    Ok(signed)
}
