//! One full-chain validation pass. Retain only the preceding entry, a bounded
//! future checkpoint plan, and the oldest bounded set of verified anchor work.

use anyhow::ensure;
use ed25519_dalek::VerifyingKey;
use qed_core::{
    db::log::verify_next_entry,
    log::{Entry, MAX_INCLUSION_SUFFIX, SignedHead, key_id, verify_head},
    module::is_sha256,
};

pub(super) const CHECKPOINTS_PER_PASS: usize = 8;
pub(super) const ANCHORS_PER_PASS: usize = 8;

#[derive(Debug)]
pub(super) struct Checkpoint {
    pub seq: u64,
    pub digest: String,
}

pub(super) struct StoredHead {
    pub head: SignedHead,
    pub unanchored: bool,
}

/// In-memory work is bounded independently of log length. No signature is made
/// by this planner. Its result is only consumed after the complete DB snapshot
/// has been read to exhaustion.
pub(super) struct Validation<'a> {
    key: &'a VerifyingKey,
    latest: Option<u64>,
    latest_seen: bool,
    anchor_enabled: bool,
    previous: Option<Entry>,
    checkpoints: Vec<Checkpoint>,
    last_checkpoint: u64,
    anchors: Vec<SignedHead>,
    unanchored_count: u64,
}

pub(super) struct ValidatedPlan {
    pub validated_seq: u64,
    pub checkpoints: Vec<Checkpoint>,
    pub anchors: Vec<SignedHead>,
    pub unanchored_count: u64,
    pub last_checkpoint: u64,
}

impl<'a> Validation<'a> {
    pub fn new(key: &'a VerifyingKey, latest: Option<u64>, anchor_enabled: bool) -> Self {
        Self {
            key,
            latest,
            latest_seen: false,
            anchor_enabled,
            previous: None,
            checkpoints: Vec::with_capacity(CHECKPOINTS_PER_PASS),
            last_checkpoint: latest.unwrap_or(0),
            anchors: Vec::with_capacity(ANCHORS_PER_PASS),
            unanchored_count: 0,
        }
    }

    pub fn observe(&mut self, entry: Entry, signed: Option<StoredHead>) -> anyhow::Result<()> {
        // Inclusion readers require canonical 64-hex identities. Never sign a
        // checksummed entry that cannot be used as inclusion evidence.
        ensure!(
            [&entry.prev, &entry.attestation_sha256, &entry.entry_sha256]
                .into_iter()
                .all(|digest| is_sha256(digest)),
            "entry {} has a noncanonical digest",
            entry.seq
        );
        verify_next_entry(self.previous.as_ref(), &entry)
            .map_err(|error| anyhow::anyhow!("the log does not verify: {error}"))?;

        if let Some(stored) = signed {
            let head = stored.head;
            let valid = head.seq == entry.seq
                && head.head == entry.entry_sha256
                && verify_head(self.key, &head);
            if Some(head.seq) == self.latest {
                ensure!(
                    valid,
                    "the last signed head (seq {}) is not an entry of the chain signed with key {}: the chain was rewritten or the head was not signed by this signer; nothing is signed until this is resolved",
                    head.seq,
                    key_id(self.key)
                );
                self.latest_seen = true;
            }
            if self.anchor_enabled && stored.unanchored {
                ensure!(
                    valid,
                    "the head at seq {} is not an entry of the chain signed with key {}; it is not anchored",
                    head.seq,
                    key_id(self.key)
                );
                self.unanchored_count += 1;
                if self.anchors.len() < ANCHORS_PER_PASS {
                    self.anchors.push(head);
                }
            }
        }
        if entry.seq.saturating_sub(self.last_checkpoint) == MAX_INCLUSION_SUFFIX as u64
            && self.checkpoints.len() < CHECKPOINTS_PER_PASS
        {
            self.checkpoint(&entry);
        }
        self.previous = Some(entry);
        Ok(())
    }

    fn checkpoint(&mut self, entry: &Entry) {
        self.checkpoints.push(Checkpoint {
            seq: entry.seq,
            digest: entry.entry_sha256.clone(),
        });
        self.last_checkpoint = entry.seq;
    }

    pub fn finish(mut self) -> anyhow::Result<ValidatedPlan> {
        // A latest signed head must have been observed in the exact validated
        // snapshot, even when no more entries exist or anchoring is disabled.
        ensure!(
            self.latest.is_none() || self.latest_seen,
            "the last signed head is not in the verified chain"
        );
        let validated_seq = self.previous.as_ref().map_or(0, |e| e.seq);
        if let Some(tail) = self.previous.take()
            && tail.seq > self.last_checkpoint
            && self.checkpoints.len() < CHECKPOINTS_PER_PASS
        {
            self.checkpoint(&tail);
        }
        Ok(ValidatedPlan {
            validated_seq,
            checkpoints: self.checkpoints,
            anchors: self.anchors,
            unanchored_count: self.unanchored_count,
            last_checkpoint: self.last_checkpoint,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_core::log::LogSigner;

    #[test]
    fn intervals_are_relative_to_exact_previous_signed_head() -> anyhow::Result<()> {
        let signer = LogSigner::generate();
        let key = signer.verifying_key();
        let latest = 17;
        let span = MAX_INCLUSION_SUFFIX as u64;
        let mut plan = Validation::new(&key, Some(latest), false);
        let mut previous = None;
        for seq in 1..=latest + 2 * span + 1 {
            let entry = Entry::next(previous.as_ref(), &format!("{seq:064x}"));
            let stored = (seq == latest).then(|| StoredHead {
                head: signer.sign_head(seq, &entry.entry_sha256),
                unanchored: false,
            });
            plan.observe(entry.clone(), stored)?;
            previous = Some(entry);
        }
        let planned = plan.finish()?;
        assert_eq!(
            planned
                .checkpoints
                .iter()
                .map(|p| p.seq)
                .collect::<Vec<_>>(),
            [latest + span, latest + 2 * span, latest + 2 * span + 1]
        );
        assert_eq!(planned.validated_seq, planned.last_checkpoint);
        assert!(planned.anchors.is_empty());
        Ok(())
    }

    #[test]
    fn incomplete_or_missing_latest_fails_even_if_entries_verify() -> anyhow::Result<()> {
        let signer = LogSigner::generate();
        let key = signer.verifying_key();
        let mut plan = Validation::new(&key, Some(2), false);
        plan.observe(Entry::next(None, &"a".repeat(64)), None)?;
        assert!(plan.finish().is_err());

        let mut plan = Validation::new(&key, None, false);
        let entry = Entry::next(None, "not-a-digest");
        assert!(plan.observe(entry, None).is_err());
        Ok(())
    }
}
