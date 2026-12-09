//! The append-only, hash-chained log of attestations, and its signed heads.
//!
//! Entry `seq` (from 1) seals one attestation:
//!
//! ```text
//! entry_sha256 = sha256(canonical({"attestation_sha256": a, "prev": p, "seq": seq}))
//! ```
//!
//! where `prev` is the previous entry's `entry_sha256`, or 64 zeros for the first. The head is the
//! last entry's digest. A head is signed with ed25519 over the message
//!
//! ```text
//! qed-log-head/v1\n{seq}\n{head}
//! ```
//!
//! and published with its key id. The key id is `ed25519:` and the first 16 hex digits of the
//! SHA-256 of the 32-byte public key. The same key also signs the SHA-512 of that message with
//! Ed25519ph (RFC 8032, empty context) for the Sigstore Rekor `hashedrekord` entry; see
//! [`crate::rekor`].

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod inclusion;
pub use inclusion::{
    InclusionError, InclusionTarget, MAX_INCLUSION_SUFFIX, VerifiedInclusion, verify_inclusion,
};

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
pub const HEAD_DOMAIN: &str = "qed-log-head/v1";

/// The digest of log entry `seq`.
pub fn entry_sha256(seq: u64, prev: &str, attestation_sha256: &str) -> String {
    // The canonical JSON of {attestation_sha256, prev, seq}: keys in order, strings escaped as
    // RFC 8785 does for these (hex digests), an integer. Written out so it cannot fail.
    let s = |v: &str| serde_json::Value::String(v.to_string()).to_string();
    let text = format!(
        "{{\"attestation_sha256\":{},\"prev\":{},\"seq\":{seq}}}",
        s(attestation_sha256),
        s(prev)
    );
    crate::sha256_hex(text.as_bytes())
}

/// The exact bytes a head signature covers.
pub fn head_message(seq: u64, head: &str) -> String {
    format!("{HEAD_DOMAIN}\n{seq}\n{head}")
}

/// One entry as stored in `log_entries`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub prev: String,
    pub attestation_sha256: String,
    pub entry_sha256: String,
}

impl Entry {
    pub fn next(prev: Option<&Entry>, attestation_sha256: &str) -> Entry {
        let (seq, prev) = match prev {
            Some(p) => (p.seq + 1, p.entry_sha256.clone()),
            None => (1, GENESIS.to_string()),
        };
        Entry {
            entry_sha256: entry_sha256(seq, &prev, attestation_sha256),
            seq,
            prev,
            attestation_sha256: attestation_sha256.to_string(),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChainError {
    #[error("entry {0}: sequence number out of order")]
    Sequence(u64),
    #[error("entry {0}: prev does not name the entry before it")]
    Link(u64),
    #[error("entry {0}: entry_sha256 is not the digest of its fields")]
    Digest(u64),
}

/// Check the next seal against an already verified predecessor (or genesis).
/// This is the same invariant as verify_chain, exposed for bounded streaming readers.
pub fn verify_next_entry(prev: Option<&Entry>, e: &Entry) -> Result<(), ChainError> {
    let want_seq = match prev {
        Some(p) => p.seq.checked_add(1).ok_or(ChainError::Sequence(e.seq))?,
        None => 1,
    };
    if e.seq != want_seq {
        return Err(ChainError::Sequence(e.seq));
    }
    let want_prev = prev.map_or(GENESIS, |p| p.entry_sha256.as_str());
    if e.prev != want_prev {
        return Err(ChainError::Link(e.seq));
    }
    if entry_sha256(e.seq, &e.prev, &e.attestation_sha256) != e.entry_sha256 {
        return Err(ChainError::Digest(e.seq));
    }
    Ok(())
}

/// Re-check every seal and link of a chain that starts at entry 1. Returns the head, or `None`
/// for an empty log.
pub fn verify_chain(entries: &[Entry]) -> Result<Option<Entry>, ChainError> {
    let mut prev: Option<&Entry> = None;
    for e in entries {
        verify_next_entry(prev, e)?;
        prev = Some(e);
    }
    Ok(prev.cloned())
}

/// True when `head` is entry `seq` of `entries`, a chain that [`verify_chain`] accepted. A stored
/// head that is not an entry of the verified chain was forged, or the chain was rewritten under it.
pub fn names_entry(entries: &[Entry], seq: u64, head: &str) -> bool {
    seq >= 1
        && usize::try_from(seq - 1)
            .ok()
            .and_then(|i| entries.get(i))
            .is_some_and(|e| e.seq == seq && e.entry_sha256 == head)
}

/// A signing key from the operating system's random source. The seed comes from `rand_core`'s
/// `OsRng`, so the key does not depend on which `rand_core` the signature library uses.
pub fn random_signing_key() -> SigningKey {
    let mut seed = [0u8; 32];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut seed);
    SigningKey::from_bytes(&seed)
}

/// The SHA-512 state Ed25519ph signs and verifies (RFC 8032), in the digest type of the signature
/// library.
pub fn ed25519ph_prehash(message: &[u8]) -> ed25519_dalek::Sha512 {
    use ed25519_dalek::Digest as _;
    let mut h = ed25519_dalek::Sha512::new();
    h.update(message);
    h
}

/// The id QED publishes for a public key.
pub fn key_id(key: &VerifyingKey) -> String {
    let h = hex::encode(Sha256::digest(key.as_bytes()));
    format!("ed25519:{}", &h[..16])
}

/// A signed head as stored in `log_heads` and published at `/log/head`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedHead {
    pub seq: u64,
    pub head: String,
    pub key_id: String,
    /// Base64 of the 64-byte ed25519 signature over [`head_message`].
    pub signature: String,
}

/// The log's signing key. Loaded from a secret; never written to the database or a log.
pub struct LogSigner {
    key: SigningKey,
}

impl LogSigner {
    /// From the base64 of the 32-byte seed (the format `qed-worker keygen` prints).
    pub fn from_seed_base64(seed: &str) -> anyhow::Result<LogSigner> {
        let bytes = B64.decode(seed.trim())?;
        let seed: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("a signing key seed is 32 bytes"))?;
        Ok(LogSigner {
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// From a PKCS#8 PEM private key, the form stubbi/cloud mounts from 1Password
    /// (`openssl genpkey -algorithm ed25519`).
    pub fn from_pkcs8_pem(pem: &str) -> anyhow::Result<LogSigner> {
        use ed25519_dalek::pkcs8::DecodePrivateKey;
        let key = SigningKey::from_pkcs8_pem(pem).map_err(|e| {
            anyhow::anyhow!("the log signing key is not an Ed25519 PKCS#8 PEM key: {e}")
        })?;
        Ok(LogSigner { key })
    }

    pub fn generate() -> LogSigner {
        LogSigner {
            key: random_signing_key(),
        }
    }

    pub fn seed_base64(&self) -> String {
        B64.encode(self.key.to_bytes())
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    pub fn key_id(&self) -> String {
        key_id(&self.verifying_key())
    }

    pub fn sign_head(&self, seq: u64, head: &str) -> SignedHead {
        let sig = self.key.sign(head_message(seq, head).as_bytes());
        SignedHead {
            seq,
            head: head.to_string(),
            key_id: self.key_id(),
            signature: B64.encode(sig.to_bytes()),
        }
    }

    /// Ed25519ph over SHA-512 of `message`, for Rekor's `hashedrekord`.
    pub fn sign_prehashed(&self, message: &[u8]) -> anyhow::Result<Signature> {
        Ok(self.key.sign_prehashed(ed25519ph_prehash(message), None)?)
    }

    /// Any message, for other QED records signed with this key (witness keys sign with their own).
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.key.sign(message)
    }
}

/// Check a signed head against a published key.
pub fn verify_head(key: &VerifyingKey, head: &SignedHead) -> bool {
    if head.key_id != key_id(key) {
        return false;
    }
    let Ok(bytes) = B64.decode(&head.signature) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(&bytes) else {
        return false;
    };
    key.verify(head_message(head.seq, &head.head).as_bytes(), &sig)
        .is_ok()
}

/// A public key as QED publishes it (`/.well-known/qed-log-key.json`, `signing_keys`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedKey {
    pub key_id: String,
    pub algorithm: String,
    /// Base64 of the 32-byte public key.
    pub public_key: String,
    /// The same key as a PEM `PUBLIC KEY` (SubjectPublicKeyInfo), as Rekor takes it.
    pub public_key_pem: String,
}

pub fn publish_key(key: &VerifyingKey) -> anyhow::Result<PublishedKey> {
    use ed25519_dalek::pkcs8::EncodePublicKey;
    Ok(PublishedKey {
        key_id: key_id(key),
        algorithm: "ed25519".into(),
        public_key: B64.encode(key.as_bytes()),
        public_key_pem: key
            .to_public_key_pem(ed25519_dalek::pkcs8::spki::der::pem::LineEnding::LF)
            .map_err(|e| anyhow::anyhow!("the public key does not encode as PEM: {e}"))?,
    })
}

pub fn parse_public_key(b64: &str) -> anyhow::Result<VerifyingKey> {
    let bytes = B64.decode(b64.trim())?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("an ed25519 public key is 32 bytes"))?;
    Ok(VerifyingKey::from_bytes(&arr)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical;
    use serde_json::json;

    #[test]
    fn a_head_names_an_entry_only_with_its_seq_and_digest() {
        let c = chain(3);
        assert!(names_entry(&c, 2, &c[1].entry_sha256));
        assert!(names_entry(&c, 3, &c[2].entry_sha256));
        assert!(!names_entry(&c, 2, &c[2].entry_sha256));
        assert!(!names_entry(&c, 0, &c[0].entry_sha256));
        assert!(!names_entry(&c, 4, &c[2].entry_sha256));
        assert!(!names_entry(&c, u64::MAX, &c[2].entry_sha256));
        assert!(!names_entry(&[], 1, GENESIS));
    }

    fn chain(n: usize) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for i in 0..n {
            let a = hex::encode(Sha256::digest(format!("attestation {i}")));
            let e = Entry::next(out.last(), &a);
            out.push(e);
        }
        out
    }

    #[test]
    fn a_chain_verifies_and_any_change_breaks_it() {
        let c = chain(5);
        assert_eq!(c[0].prev, GENESIS);
        assert_eq!(verify_chain(&c).unwrap().unwrap().seq, 5);
        let mut bad = c.clone();
        bad[2].attestation_sha256 = "ff".repeat(32);
        assert_eq!(verify_chain(&bad), Err(ChainError::Digest(3)));
        let mut cut = c.clone();
        cut.remove(1);
        assert_eq!(verify_chain(&cut), Err(ChainError::Sequence(3)));
        let mut relinked = c.clone();
        relinked[3].prev = c[1].entry_sha256.clone();
        assert_eq!(verify_chain(&relinked), Err(ChainError::Link(4)));
        assert_eq!(verify_chain(&[]), Ok(None));
    }

    #[test]
    fn the_entry_digest_is_stable() {
        // Pinned so that a change to the canonical form or the field set is noticed.
        assert_eq!(
            entry_sha256(1, GENESIS, &"ab".repeat(32)),
            canonical::sha256_of(
                &json!({"seq": 1, "prev": GENESIS, "attestation_sha256": "ab".repeat(32)})
            )
            .unwrap()
        );
    }

    #[test]
    fn heads_sign_and_verify() {
        let s = LogSigner::generate();
        let h = s.sign_head(7, &"cd".repeat(32));
        assert!(verify_head(&s.verifying_key(), &h));
        let mut other = h.clone();
        other.seq = 8;
        assert!(!verify_head(&s.verifying_key(), &other));
        let t = LogSigner::generate();
        assert!(!verify_head(&t.verifying_key(), &h));
        let back = LogSigner::from_seed_base64(&s.seed_base64()).unwrap();
        assert_eq!(back.key_id(), s.key_id());
        assert!(s.key_id().starts_with("ed25519:") && s.key_id().len() == 24);
    }

    #[test]
    fn the_published_key_parses_back() {
        let s = LogSigner::generate();
        let p = publish_key(&s.verifying_key()).unwrap();
        assert!(p.public_key_pem.starts_with("-----BEGIN PUBLIC KEY-----"));
        assert_eq!(parse_public_key(&p.public_key).unwrap(), s.verifying_key());
    }

    #[test]
    fn prehashed_signatures_verify_as_ed25519ph() {
        let s = LogSigner::generate();
        let msg = head_message(1, GENESIS);
        let sig = s.sign_prehashed(msg.as_bytes()).unwrap();
        assert!(
            s.verifying_key()
                .verify_prehashed(ed25519ph_prehash(msg.as_bytes()), None, &sig)
                .is_ok()
        );
        // and it is not a plain signature over the message
        assert!(s.verifying_key().verify(msg.as_bytes(), &sig).is_err());
    }

    /// A key, a head and its signatures made with ed25519-dalek 2.2.0, and checked with OpenSSL
    /// (`openssl pkeyutl -verify -rawin`). Heads signed before a change of the signing library must
    /// still verify, and the same key must keep its id, its published form and its signatures.
    #[test]
    fn a_head_signed_with_ed25519_dalek_2_still_verifies() {
        const PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIHFlZCBsb2cga2V5IGZpeHR1cmUsIGRhbGVrIDIuMi4w\n-----END PRIVATE KEY-----\n";
        const PUBLIC_KEY: &str = "2khmXWxpGWhrccEXEhHgjx2o70ADL6IRrcdduiBkaG4=";
        const PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA2khmXWxpGWhrccEXEhHgjx2o70ADL6IRrcdduiBkaG4=\n-----END PUBLIC KEY-----\n";
        const KEY_ID: &str = "ed25519:7b1a8e5ee338a8d9";
        const HEAD: &str = "8452607dbf40809e2d4ed9b6859e280325cc7cbd8d6e6dfd8696c3d2b9235f16";
        const SIGNATURE: &str = "nFjaS/QszJdMcdDDbuFeZrvTiV3ilMx/3SE/o5ixx3+RUduDs6g3ZYcF8NskycJhd//VE4aXJmdM+5cOb4//DQ==";
        const PREHASHED: &str = "9i7GGK3JkeXmqYAYyJr4Tfy7B/ygQRSqA7pdrhpmCC4WkC7oOzHcoBfXdfXU1MP9OSlwfBV8KpXTjS1a6OMwDQ==";
        const WITNESS_MESSAGE_SIGNATURE: &str = "KE0Jvx2CkZgrBsq9i66s83WxTL6tmt5brpJTTSIXgim+Xv+nsuFz+vW5ssjLFUgvQ4tOWq/bkAPftQlXxOlNBA==";

        let old = SignedHead {
            seq: 42,
            head: HEAD.into(),
            key_id: KEY_ID.into(),
            signature: SIGNATURE.into(),
        };
        let published = parse_public_key(PUBLIC_KEY).unwrap();
        assert!(verify_head(&published, &old));
        let mut tampered = old.clone();
        tampered.seq = 43;
        assert!(!verify_head(&published, &tampered));

        let s = LogSigner::from_pkcs8_pem(PRIVATE_KEY_PEM).unwrap();
        assert_eq!(
            s.seed_base64(),
            B64.encode(b"qed log key fixture, dalek 2.2.0")
        );
        assert_eq!(s.key_id(), KEY_ID);
        assert_eq!(
            publish_key(&s.verifying_key()).unwrap(),
            PublishedKey {
                key_id: KEY_ID.into(),
                algorithm: "ed25519".into(),
                public_key: PUBLIC_KEY.into(),
                public_key_pem: PUBLIC_KEY_PEM.into(),
            }
        );
        assert_eq!(s.sign_head(42, HEAD), old);
        let msg = head_message(42, HEAD);
        let ph = s.sign_prehashed(msg.as_bytes()).unwrap();
        assert_eq!(B64.encode(ph.to_bytes()), PREHASHED);
        let old_ph = Signature::from_slice(&B64.decode(PREHASHED).unwrap()).unwrap();
        assert!(
            published
                .verify_prehashed(ed25519ph_prehash(msg.as_bytes()), None, &old_ph)
                .is_ok()
        );
        let witness = b"qed-witness-run/v1\nfixture";
        assert_eq!(
            B64.encode(s.sign(witness).to_bytes()),
            WITNESS_MESSAGE_SIGNATURE
        );
        let old_witness =
            Signature::from_slice(&B64.decode(WITNESS_MESSAGE_SIGNATURE).unwrap()).unwrap();
        assert!(published.verify_strict(witness, &old_witness).is_ok());
    }
}
