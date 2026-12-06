//! Anchoring signed log heads in the public Sigstore Rekor transparency log.
//!
//! Each signed head is submitted as a `hashedrekord` entry (API version 0.0.1): the artifact is the
//! head message ([`crate::log::head_message`]), its digest is SHA-512, and the signature is
//! Ed25519ph by the log key, which Rekor accepts for Ed25519 keys in `hashedrekord`. Rekor answers
//! with the entry's index and an inclusion proof against its Merkle tree; QED checks the proof
//! (RFC 9162, section 2.1.3.2) before it records it, and stores the whole answer, so anyone can
//! check later that the head was in Rekor's append-only log at that time.

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};

use crate::log::{LogSigner, PublishedKey, SignedHead, head_message, publish_key};

pub const PUBLIC_GOOD: &str = "https://rekor.sigstore.dev";

/// The proposed entry for a signed head.
pub fn hashedrekord_for_head(signer: &LogSigner, head: &SignedHead) -> anyhow::Result<Value> {
    let message = head_message(head.seq, &head.head);
    let sig = signer.sign_prehashed(message.as_bytes())?;
    let key: PublishedKey = publish_key(&signer.verifying_key())?;
    Ok(json!({
        "apiVersion": "0.0.1",
        "kind": "hashedrekord",
        "spec": {
            "data": {"hash": {"algorithm": "sha512", "value": hex::encode(Sha512::digest(message.as_bytes()))}},
            "signature": {
                "content": B64.encode(sig.to_bytes()),
                "publicKey": {"content": B64.encode(key.public_key_pem.as_bytes())}
            }
        }
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InclusionProof {
    /// Index of the entry in the tree the proof is for (Rekor's shard-local index).
    #[serde(rename = "logIndex")]
    pub log_index: u64,
    #[serde(rename = "rootHash")]
    pub root_hash: String,
    #[serde(rename = "treeSize")]
    pub tree_size: u64,
    pub hashes: Vec<String>,
    #[serde(default)]
    pub checkpoint: String,
}

/// What QED records of a Rekor entry (`log_head_anchors`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchoredEntry {
    pub url: String,
    pub uuid: String,
    /// The global log index, which `rekor-cli get --log-index` and search.sigstore.dev take.
    pub log_index: u64,
    pub log_id: String,
    pub integrated_time: i64,
    /// Base64 of the canonical entry body Rekor stored; its leaf hash is what the proof proves.
    pub body: String,
    pub inclusion_proof: InclusionProof,
    pub signed_entry_timestamp: String,
}

/// Where heads are anchored. The HTTP implementation talks to Rekor; tests use [`MemoryLog`].
#[async_trait]
pub trait TransparencyLog: Send + Sync {
    async fn submit(&self, proposed: &Value) -> anyhow::Result<AnchoredEntry>;
}

/// RFC 6962 leaf hash.
pub fn leaf_hash(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([0u8]);
    h.update(data);
    h.finalize().into()
}

fn node_hash(left: &[u8], right: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update([1u8]);
    h.update(left);
    h.update(right);
    h.finalize().into()
}

/// Check an inclusion proof (RFC 9162, 2.1.3.2).
pub fn verify_inclusion(leaf: &[u8; 32], proof: &InclusionProof) -> bool {
    let (index, size) = (proof.log_index, proof.tree_size);
    if index >= size {
        return false;
    }
    let Ok(root) = hex::decode(&proof.root_hash) else {
        return false;
    };
    let mut f = index;
    let mut s = size - 1;
    let mut r: [u8; 32] = *leaf;
    for p in &proof.hashes {
        let Ok(p) = hex::decode(p) else { return false };
        if p.len() != 32 || s == 0 {
            return false;
        }
        if f & 1 == 1 || f == s {
            r = node_hash(&p, &r);
            if f & 1 == 0 {
                while f & 1 == 0 && f != 0 {
                    f >>= 1;
                    s >>= 1;
                }
            }
        } else {
            r = node_hash(&r, &p);
        }
        f >>= 1;
        s >>= 1;
    }
    s == 0 && r.as_slice() == root.as_slice()
}

/// Check what Rekor answered: the body is the entry QED proposed, the UUID ends in the body's leaf
/// hash, and the inclusion proof holds.
pub fn check_entry(proposed: &Value, entry: &AnchoredEntry) -> anyhow::Result<()> {
    let body = B64.decode(&entry.body)?;
    let stored: Value = serde_json::from_slice(&body)?;
    anyhow::ensure!(
        stored["kind"] == proposed["kind"] && stored["spec"]["data"] == proposed["spec"]["data"],
        "Rekor stored another artifact than the one submitted"
    );
    anyhow::ensure!(
        stored["spec"]["signature"]["content"] == proposed["spec"]["signature"]["content"],
        "Rekor stored another signature than the one submitted"
    );
    let leaf = leaf_hash(&body);
    anyhow::ensure!(
        entry.uuid.ends_with(&hex::encode(leaf)),
        "the entry UUID does not end in the body's leaf hash"
    );
    anyhow::ensure!(
        verify_inclusion(&leaf, &entry.inclusion_proof),
        "the inclusion proof does not hold"
    );
    Ok(())
}

/// Verify an existing head's anchor with the trusted QED public key and its Merkle proof.
/// The caller must establish trust in the Rekor response or checkpoint separately.
pub fn check_head_entry(
    key: &ed25519_dalek::VerifyingKey,
    head: &SignedHead,
    entry: &AnchoredEntry,
) -> anyhow::Result<()> {
    use ed25519_dalek::pkcs8::DecodePublicKey as _;
    let stored: Value = serde_json::from_slice(&B64.decode(&entry.body)?)?;
    anyhow::ensure!(
        stored["apiVersion"] == "0.0.1",
        "unexpected Rekor entry version"
    );
    let encoded_key = stored["spec"]["signature"]["publicKey"]["content"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Rekor entry is missing its public key"))?;
    let public_key = ed25519_dalek::VerifyingKey::from_public_key_pem(std::str::from_utf8(
        &B64.decode(encoded_key)?,
    )?)?;
    anyhow::ensure!(public_key == *key, "Rekor entry uses a different QED key");
    let encoded_signature = stored["spec"]["signature"]["content"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Rekor entry is missing its signature"))?;
    let signature = ed25519_dalek::Signature::from_slice(&B64.decode(encoded_signature)?)?;
    let message = head_message(head.seq, &head.head);
    key.verify_prehashed(
        crate::log::ed25519ph_prehash(message.as_bytes()),
        None,
        &signature,
    )?;
    check_entry(
        &json!({
            "kind": "hashedrekord",
            "spec": {
                "data": {"hash": {"algorithm": "sha512", "value": hex::encode(Sha512::digest(message.as_bytes()))}},
                "signature": {"content": encoded_signature}
            },
        }),
        entry,
    )
}

/// The Rekor HTTP API (v1).
pub struct HttpRekor {
    pub url: String,
    client: reqwest::Client,
}

impl HttpRekor {
    pub fn new(url: &str) -> anyhow::Result<HttpRekor> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("qed-worker/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(HttpRekor {
            url: url.trim_end_matches('/').to_string(),
            client,
        })
    }
}

/// Parse Rekor's `{uuid: LogEntry}` answer.
pub fn parse_entry_response(url: &str, v: &Value) -> anyhow::Result<AnchoredEntry> {
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Rekor's answer is not an object"))?;
    anyhow::ensure!(
        obj.len() == 1,
        "Rekor's answer has {} entries, not one",
        obj.len()
    );
    let (uuid, e) = obj
        .iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("Rekor's answer has no entry"))?;
    let proof: InclusionProof =
        serde_json::from_value(e["verification"]["inclusionProof"].clone())?;
    Ok(AnchoredEntry {
        url: url.to_string(),
        uuid: uuid.clone(),
        log_index: e["logIndex"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("no logIndex"))?,
        log_id: e["logID"].as_str().unwrap_or_default().to_string(),
        integrated_time: e["integratedTime"].as_i64().unwrap_or_default(),
        body: e["body"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("no body"))?
            .to_string(),
        inclusion_proof: proof,
        signed_entry_timestamp: e["verification"]["signedEntryTimestamp"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    })
}

#[async_trait]
impl TransparencyLog for HttpRekor {
    async fn submit(&self, proposed: &Value) -> anyhow::Result<AnchoredEntry> {
        let resp = self
            .client
            .post(format!("{}/api/v1/log/entries", self.url))
            .json(proposed)
            .send()
            .await?;
        let status = resp.status();
        // An entry Rekor already holds is answered 409, with its address in `Location`. QED's
        // signatures are deterministic, so that is the same head submitted again (a signer stopped
        // after Rekor took the entry and before QED recorded it): fetch that entry and check it as
        // any other.
        let body: Value = if status.as_u16() == 409 {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(String::from)
                .ok_or_else(|| anyhow::anyhow!("Rekor answered 409 without a Location"))?;
            let url = existing_entry_url(&self.url, &location)?;
            self.client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?
        } else {
            let body: Value = resp.json().await?;
            anyhow::ensure!(status.as_u16() == 201, "Rekor answered {status}: {body}");
            body
        };
        let entry = parse_entry_response(&self.url, &body)?;
        check_entry(proposed, &entry)?;
        Ok(entry)
    }
}

/// The address of the entry a 409 names, on the same Rekor and nowhere else.
fn existing_entry_url(base: &str, location: &str) -> anyhow::Result<String> {
    let url = if location.starts_with('/') {
        format!("{base}{location}")
    } else {
        location.to_string()
    };
    let prefix = format!("{base}/api/v1/log/entries/");
    let uuid = url.strip_prefix(&prefix).unwrap_or_default();
    anyhow::ensure!(
        !uuid.is_empty() && uuid.bytes().all(|b| b.is_ascii_hexdigit()),
        "Rekor's 409 names {location}, which is no entry of {base}"
    );
    Ok(url)
}

/// An in-memory append-only Merkle log with Rekor's answer shape, for tests and local runs.
#[derive(Default)]
pub struct MemoryLog {
    leaves: tokio::sync::Mutex<Vec<Vec<u8>>>,
}

fn mth(leaves: &[Vec<u8>]) -> [u8; 32] {
    match leaves.len() {
        0 => Sha256::digest([]).into(),
        1 => leaf_hash(&leaves[0]),
        n => {
            let k = largest_power_of_two_below(n);
            node_hash(&mth(&leaves[..k]), &mth(&leaves[k..]))
        }
    }
}

fn largest_power_of_two_below(n: usize) -> usize {
    let mut k = 1;
    while k * 2 < n {
        k *= 2;
    }
    k
}

fn path(m: usize, leaves: &[Vec<u8>]) -> Vec<[u8; 32]> {
    let n = leaves.len();
    if n <= 1 {
        return vec![];
    }
    let k = largest_power_of_two_below(n);
    if m < k {
        let mut p = path(m, &leaves[..k]);
        p.push(mth(&leaves[k..]));
        p
    } else {
        let mut p = path(m - k, &leaves[k..]);
        p.push(mth(&leaves[..k]));
        p
    }
}

#[async_trait]
impl TransparencyLog for MemoryLog {
    async fn submit(&self, proposed: &Value) -> anyhow::Result<AnchoredEntry> {
        let body = crate::canonical::to_vec(proposed)?;
        let mut leaves = self.leaves.lock().await;
        leaves.push(body.clone());
        let index = leaves.len() - 1;
        let proof = InclusionProof {
            log_index: index as u64,
            root_hash: hex::encode(mth(&leaves)),
            tree_size: leaves.len() as u64,
            hashes: path(index, &leaves).iter().map(hex::encode).collect(),
            checkpoint: String::new(),
        };
        Ok(AnchoredEntry {
            url: "memory:".into(),
            uuid: format!("{:016x}{}", 0u64, hex::encode(leaf_hash(&body))),
            log_index: index as u64,
            log_id: "memory".into(),
            integrated_time: chrono::Utc::now().timestamp(),
            body: B64.encode(&body),
            inclusion_proof: proof,
            signed_entry_timestamp: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inclusion_proofs_hold_for_every_leaf_of_every_size() {
        for n in 1..=17usize {
            let leaves: Vec<Vec<u8>> = (0..n).map(|i| format!("leaf {i}").into_bytes()).collect();
            let root = hex::encode(mth(&leaves));
            for m in 0..n {
                let proof = InclusionProof {
                    log_index: m as u64,
                    root_hash: root.clone(),
                    tree_size: n as u64,
                    hashes: path(m, &leaves).iter().map(hex::encode).collect(),
                    checkpoint: String::new(),
                };
                assert!(
                    verify_inclusion(&leaf_hash(&leaves[m]), &proof),
                    "n={n} m={m}"
                );
                let other = leaf_hash(b"not a leaf");
                assert!(!verify_inclusion(&other, &proof));
                let mut wrong_index = proof.clone();
                wrong_index.log_index = ((m + 1) % n) as u64;
                if n > 1 {
                    assert!(!verify_inclusion(&leaf_hash(&leaves[m]), &wrong_index));
                }
            }
        }
    }

    #[tokio::test]
    async fn a_head_is_anchored_and_the_answer_checks() {
        let signer = LogSigner::generate();
        let log = MemoryLog::default();
        for seq in 1..=5u64 {
            let head = signer.sign_head(seq, &format!("{seq:064x}"));
            let proposed = hashedrekord_for_head(&signer, &head).unwrap();
            let entry = log.submit(&proposed).await.unwrap();
            check_entry(&proposed, &entry).unwrap();
            assert_eq!(entry.log_index, seq - 1);
        }
    }

    #[tokio::test]
    async fn an_answer_for_another_artifact_is_refused() {
        let signer = LogSigner::generate();
        let log = MemoryLog::default();
        let a = hashedrekord_for_head(&signer, &signer.sign_head(1, &"aa".repeat(32))).unwrap();
        let b = hashedrekord_for_head(&signer, &signer.sign_head(2, &"bb".repeat(32))).unwrap();
        let entry = log.submit(&a).await.unwrap();
        assert!(check_entry(&b, &entry).is_err());
    }

    #[tokio::test]
    async fn public_key_verifies_the_head_and_rejects_another_anchor() -> anyhow::Result<()> {
        let signer = LogSigner::generate();
        let key = signer.verifying_key();
        let head = signer.sign_head(1, &"ab".repeat(32));
        let log = MemoryLog::default();
        let mut entry = log.submit(&hashedrekord_for_head(&signer, &head)?).await?;
        check_head_entry(&key, &head, &entry)?;
        let other = signer.sign_head(2, &"ab".repeat(32));
        assert!(check_head_entry(&key, &other, &entry).is_err());
        assert!(check_head_entry(&LogSigner::generate().verifying_key(), &head, &entry).is_err());
        entry.inclusion_proof.root_hash = "00".repeat(32);
        assert!(check_head_entry(&key, &head, &entry).is_err());
        Ok(())
    }

    #[test]
    fn a_conflict_is_followed_only_to_an_entry_of_the_same_rekor() {
        let base = "https://rekor.sigstore.dev";
        let entry = "/api/v1/log/entries/108e9186e8c5677a";
        assert_eq!(
            existing_entry_url(base, entry).unwrap(),
            format!("{base}{entry}")
        );
        assert!(existing_entry_url(base, &format!("{base}{entry}")).is_ok());
        for bad in [
            "https://evil.example/api/v1/log/entries/108e",
            "/api/v1/log/entries/",
            "/api/v1/log/entries/108e/../../x",
            "/api/v1/index/retrieve",
            "https://rekor.sigstore.dev.evil.example/api/v1/log/entries/108e",
        ] {
            assert!(existing_entry_url(base, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rekors_answer_shape_parses() {
        let v = json!({"24296fb24b8ad77a1234": {
            "body": "e30=", "integratedTime": 1700000000, "logID": "c0d2", "logIndex": 123,
            "verification": {"inclusionProof": {"checkpoint": "c", "hashes": [], "logIndex": 0, "rootHash": "00", "treeSize": 1},
                             "signedEntryTimestamp": "MEU="}}});
        let e = parse_entry_response(PUBLIC_GOOD, &v).unwrap();
        assert_eq!((e.log_index, e.inclusion_proof.tree_size), (123, 1));
    }
}
