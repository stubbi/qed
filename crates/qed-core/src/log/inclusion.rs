//! Held exact log inclusion for dependency evidence. The caller must trust the supplied
//! public key and independently verify the actual attestation, owner and required checks.

use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ed25519_dalek::VerifyingKey;
use serde::Serialize;

use super::{Entry, GENESIS, SignedHead, entry_sha256, verify_head};

/// Initial proof-size bound, on already supplied typed entries. A future adapter must bound
/// fetch and deserialization too. This is not a measured log-throughput limit.
pub const MAX_INCLUSION_SUFFIX: usize = 4096;

/// Exact identity of an earlier recorded attestation and its log entry. Naming this target does
/// not establish that the attestation exists, its seal is intact, or any check passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InclusionTarget {
    pub seq: u64,
    pub attestation_sha256: String,
    pub entry_sha256: String,
}

/// Inclusion under the key the caller supplied, not proof of key authority, package admission,
/// the latest head or freedom from forks. Only the verifier can construct this value. Keep the
/// actual attestation, suffix and trusted-key provenance; serializing this locator is not proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifiedInclusion {
    schema: &'static str,
    target: InclusionTarget,
    signed_head: SignedHead,
    trusted_key_sha256: String,
}

impl VerifiedInclusion {
    pub fn target(&self) -> &InclusionTarget {
        &self.target
    }

    pub fn head(&self) -> &SignedHead {
        &self.signed_head
    }

    /// Full hash of the verifying key actually used, rather than only its short key identifier.
    pub fn trusted_key_sha256(&self) -> &str {
        &self.trusted_key_sha256
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum InclusionError {
    #[error("invalid log or attestation digest identity")]
    Identity,
    #[error("the inclusion suffix exceeds its initial bound")]
    Bound,
    #[error("the inclusion suffix does not cover the exact sequence range")]
    Sequence,
    #[error("the inclusion suffix does not begin at the exact target")]
    Target,
    #[error("an inclusion entry's previous digest does not match")]
    Link,
    #[error("an inclusion entry's digest does not match its fields")]
    Digest,
    #[error("the inclusion suffix does not end at the exact signed head")]
    Head,
    #[error("the log head does not have a valid canonical signature under the supplied key")]
    Signature,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn canonical_signature(value: &str) -> bool {
    value.len() == 88
        && B64
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 64 && B64.encode(bytes) == value)
}

/// Verify the complete ordered suffix, starting at the exact target and ending at a particular
/// signed head. No entry earlier than the target is required. Do not infer inclusion merely
/// because a signed head has a larger sequence number.
///
/// `trusted_key` is supplied by the trusted caller, not resolved from the proof. This function
/// authenticates a signature under that key; it cannot establish that the key is QED's, current,
/// or authorized for this run. Likewise, verify the attestation's own seal separately.
pub fn verify_inclusion(
    trusted_key: &VerifyingKey,
    target: &InclusionTarget,
    suffix: &[Entry],
    head: &SignedHead,
) -> Result<VerifiedInclusion, InclusionError> {
    if !digest(&target.attestation_sha256) || !digest(&target.entry_sha256) || !digest(&head.head) {
        return Err(InclusionError::Identity);
    }
    if target.seq == 0 {
        return Err(InclusionError::Sequence);
    }
    let count = head
        .seq
        .checked_sub(target.seq)
        .and_then(|distance| distance.checked_add(1))
        .ok_or(InclusionError::Sequence)?;
    if count > MAX_INCLUSION_SUFFIX as u64 || suffix.len() > MAX_INCLUSION_SUFFIX {
        return Err(InclusionError::Bound);
    }
    if count != suffix.len() as u64 {
        return Err(InclusionError::Sequence);
    }
    let first = suffix.first().ok_or(InclusionError::Sequence)?;
    if first.seq != target.seq
        || first.attestation_sha256 != target.attestation_sha256
        || first.entry_sha256 != target.entry_sha256
    {
        return Err(InclusionError::Target);
    }
    if !canonical_signature(&head.signature) || !verify_head(trusted_key, head) {
        return Err(InclusionError::Signature);
    }

    // The omitted prefix is not verified. When the target is the first entry, its prev must be
    // genesis. Otherwise its exact prev digest is still part of the recomputed target checksum.
    let mut previous = (target.seq == 1).then_some(GENESIS);
    for (offset, entry) in suffix.iter().enumerate() {
        let seq = target
            .seq
            .checked_add(offset as u64)
            .ok_or(InclusionError::Sequence)?;
        if entry.seq != seq {
            return Err(InclusionError::Sequence);
        }
        if !digest(&entry.prev)
            || !digest(&entry.attestation_sha256)
            || !digest(&entry.entry_sha256)
        {
            return Err(InclusionError::Identity);
        }
        if previous.is_some_and(|prev| entry.prev != prev) {
            return Err(InclusionError::Link);
        }
        if entry_sha256(entry.seq, &entry.prev, &entry.attestation_sha256) != entry.entry_sha256 {
            return Err(InclusionError::Digest);
        }
        previous = Some(&entry.entry_sha256);
    }
    if previous != Some(head.head.as_str()) {
        return Err(InclusionError::Head);
    }
    Ok(VerifiedInclusion {
        schema: "qed.log-inclusion/v1",
        target: target.clone(),
        signed_head: head.clone(),
        trusted_key_sha256: crate::sha256_hex(trusted_key.as_bytes()),
    })
}
