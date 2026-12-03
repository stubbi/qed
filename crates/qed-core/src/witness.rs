//! Witness runs: the same verification run again by someone else, signed, and compared with QED's.
//!
//! A witness is anyone who runs `qed-verify` on a candidate (the same steps, the same images by
//! digest, or built from source) and submits the result signed with their own ed25519 key, whose
//! public half they registered with a display name. A submission is the witness's own sealed
//! attestation plus the declarations it found, signed over
//!
//! ```text
//! qed-witness-run/v1\n{sha256 of the canonical payload}
//! ```
//!
//! QED checks the signature, the seal, that the attestation names the witness as its runner, and
//! then compares it with QED's own run of the same subject (same subject digest): each step's
//! verdict, each export's SHA-256, the declarations' digest and every declaration's type and
//! statement hashes. A witness never changes a verdict; agreement and disagreement are shown beside
//! it. QED may run a second witness of its own on other hardware; it is labelled `qed-second` and
//! `operated_by: qed`, so nobody mistakes it for an independent one.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::attestation::{Attestation, Subject};
use crate::canonical::{self, CanonicalError};
use crate::log::key_id;
use crate::run::StepVerdict;

pub const SCHEMA: &str = "qed.witness-run/v1";
pub const DOMAIN: &str = "qed-witness-run/v1";

/// One declaration's hashes, as a run found them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
pub struct DeclarationHashes {
    pub name: String,
    pub kind: String,
    pub type_sha256: String,
    pub statement_sha256: String,
    pub axioms: Vec<String>,
}

/// What a witness signs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WitnessRun {
    pub schema: String,
    /// The witness's key id (`ed25519:<16 hex>`).
    pub witness: String,
    /// The digest of the subject run (see [`Subject::digest`]).
    pub subject_sha256: String,
    /// The witness's own attestation: `run.runner` is the witness's key id, `run.operated_by` is `witness`.
    pub attestation: Attestation,
    pub declarations: Vec<DeclarationHashes>,
    /// RFC 3339.
    pub submitted_at: String,
}

/// The body of `POST /api/v1/witness-runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedWitnessRun {
    pub payload: WitnessRun,
    /// Base64 of the ed25519 signature over [`signing_message`].
    pub signature: String,
}

pub fn payload_sha256(payload: &WitnessRun) -> Result<String, CanonicalError> {
    canonical::sha256_of_serializable(payload)
}

pub fn signing_message(payload: &WitnessRun) -> Result<String, CanonicalError> {
    Ok(format!("{DOMAIN}\n{}", payload_sha256(payload)?))
}

/// Sign a payload with a witness key (what `qed-verify witness sign` does).
pub fn sign(key: &SigningKey, payload: WitnessRun) -> Result<SignedWitnessRun, CanonicalError> {
    let msg = signing_message(&payload)?;
    let sig = key.sign(msg.as_bytes());
    Ok(SignedWitnessRun {
        payload,
        signature: B64.encode(sig.to_bytes()),
    })
}

/// A registered witness (`witnesses` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Witness {
    pub key_id: String,
    pub display_name: String,
    pub url: Option<String>,
    /// Base64 of the 32-byte public key.
    pub public_key: String,
    /// True for QED's own second runner. Never shown as an independent witness.
    pub operated_by_qed: bool,
}

/// Why a submission is refused. Each says what to fix.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Refusal {
    #[error("unknown schema {0:?}; send qed.witness-run/v1")]
    Schema(String),
    #[error(
        "the payload names witness {named}, but the key registered for this submission is {registered}"
    )]
    WrongWitness { named: String, registered: String },
    #[error(
        "the signature does not verify with the registered key; sign `qed-witness-run/v1\\n` and the hex SHA-256 of the canonical payload"
    )]
    BadSignature,
    #[error("the attestation's attestation_sha256 is not the digest of its content")]
    BadSeal,
    #[error(
        "the attestation's run must name the witness as runner and say operated_by \"witness\""
    )]
    WrongRunner,
    #[error("subject_sha256 is not the digest of the attestation's subject")]
    SubjectDigest,
    #[error("the declarations listed do not match the attestation's declarations digest")]
    DeclarationsDigest,
    #[error("the payload has no canonical form: {0}")]
    Canonical(String),
}

/// The digest an attestation carries for a declaration list.
/// Step outputs that digest display data: sealed with the run, never compared. The describe lines
/// (docstrings, positions, binder names, deprecations) decide no verdict, and their format changes
/// with the verifier, so an honest witness on another version would otherwise disagree.
pub const DISPLAY_ONLY: &[&str] = &["describe_sha256"];

pub fn declarations_sha256(decls: &[DeclarationHashes]) -> Result<String, CanonicalError> {
    let mut rows: Vec<&DeclarationHashes> = decls.iter().collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    let arr: Vec<serde_json::Value> = rows
        .iter()
        .map(|d| serde_json::json!([d.name, d.kind, d.type_sha256, d.statement_sha256, d.axioms]))
        .collect();
    canonical::sha256_of(&serde_json::Value::Array(arr))
}

/// Check a submission against the witness's registered key. On success the payload can be stored.
pub fn verify_submission(sub: &SignedWitnessRun, witness: &Witness) -> Result<(), Refusal> {
    let p = &sub.payload;
    if p.schema != SCHEMA {
        return Err(Refusal::Schema(p.schema.clone()));
    }
    let key =
        crate::log::parse_public_key(&witness.public_key).map_err(|_| Refusal::BadSignature)?;
    if p.witness != witness.key_id || key_id(&key) != witness.key_id {
        return Err(Refusal::WrongWitness {
            named: p.witness.clone(),
            registered: witness.key_id.clone(),
        });
    }
    let msg = signing_message(p).map_err(|e| Refusal::Canonical(e.to_string()))?;
    let sig = B64
        .decode(&sub.signature)
        .ok()
        .and_then(|b| Signature::from_slice(&b).ok())
        .ok_or(Refusal::BadSignature)?;
    verify_key(&key, msg.as_bytes(), &sig)?;
    if !p.attestation.check_seal() {
        return Err(Refusal::BadSeal);
    }
    let expect_operator = if witness.operated_by_qed {
        "qed"
    } else {
        "witness"
    };
    if p.attestation.run.runner != witness.key_id
        && !(witness.operated_by_qed && p.attestation.run.runner == "qed-second")
        || p.attestation.run.operated_by != expect_operator
    {
        return Err(Refusal::WrongRunner);
    }
    let subject = p
        .attestation
        .subject
        .digest()
        .map_err(|e| Refusal::Canonical(e.to_string()))?;
    if subject != p.subject_sha256 {
        return Err(Refusal::SubjectDigest);
    }
    let d = declarations_sha256(&p.declarations).map_err(|e| Refusal::Canonical(e.to_string()))?;
    if d != p.attestation.evidence.declarations.sha256 {
        return Err(Refusal::DeclarationsDigest);
    }
    Ok(())
}

fn verify_key(key: &VerifyingKey, msg: &[u8], sig: &Signature) -> Result<(), Refusal> {
    key.verify_strict(msg, sig)
        .map_err(|_| Refusal::BadSignature)?;
    key.verify(msg, sig).map_err(|_| Refusal::BadSignature)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgreementVerdict {
    /// Same result, every step both ran ended alike, every hash both computed is equal, and
    /// neither ran a step the other did not.
    Agree,
    /// Nothing differs, but one side ran steps the other did not (another kernel profile, say).
    Partial,
    /// A result, a step verdict or a hash differs.
    Disagree,
    /// The two runs are not of the same inputs.
    DifferentSubject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepAgreement {
    pub name: String,
    pub qed: Option<StepVerdict>,
    pub witness: Option<StepVerdict>,
    pub agree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashAgreement {
    /// `export:solution`, `declarations`, `decl:<name>:type`, `decl:<name>:statement`,
    /// `step:<name>:<output>`.
    pub what: String,
    pub qed: Option<String>,
    pub witness: Option<String>,
    pub agree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    pub verdict: AgreementVerdict,
    pub qed_result: String,
    pub witness_result: String,
    pub same_environment: bool,
    pub steps: Vec<StepAgreement>,
    /// Only the hashes that differ or that one side lacks, plus the export and declarations
    /// digests, which are always listed.
    pub hashes: Vec<HashAgreement>,
    pub hashes_compared: u64,
}

/// Compare a witness's run with QED's run of the same subject.
pub fn agreement(
    qed: &Attestation,
    qed_decls: &[DeclarationHashes],
    witness: &Attestation,
    witness_decls: &[DeclarationHashes],
) -> Agreement {
    let same_subject =
        matches!((qed.subject.digest(), witness.subject.digest()), (Ok(a), Ok(b)) if a == b);
    let mut steps = Vec::new();
    let mut missing = false;
    let mut differs = qed.claim.result != witness.claim.result;
    let names: BTreeSet<&str> = qed
        .steps
        .iter()
        .chain(witness.steps.iter())
        .filter(|s| s.kind != crate::run::StepKind::Seal)
        .map(|s| s.name.as_str())
        .collect();
    let q: BTreeMap<&str, &crate::run::StepRecord> =
        qed.steps.iter().map(|s| (s.name.as_str(), s)).collect();
    let w: BTreeMap<&str, &crate::run::StepRecord> =
        witness.steps.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut hashes = Vec::new();
    let mut compared = 0u64;
    let mut cmp = |what: String,
                   a: Option<String>,
                   b: Option<String>,
                   always: bool,
                   hashes: &mut Vec<HashAgreement>|
     -> (bool, bool) {
        compared += 1;
        let agree = a.is_some() && a == b;
        let one_missing = a.is_none() || b.is_none();
        if always || !agree {
            hashes.push(HashAgreement {
                what,
                qed: a,
                witness: b,
                agree,
            });
        }
        (agree, one_missing)
    };
    for name in names {
        let (qs, ws) = (q.get(name), w.get(name));
        let agree = match (qs, ws) {
            (Some(a), Some(b)) => a.verdict == b.verdict,
            _ => false,
        };
        if qs.is_none() || ws.is_none() {
            missing = true;
        } else if !agree {
            differs = true;
        }
        if let (Some(a), Some(b)) = (qs, ws) {
            let keys: BTreeSet<&String> = a.outputs.keys().chain(b.outputs.keys()).collect();
            for k in keys {
                if !k.ends_with("sha256") || DISPLAY_ONLY.contains(&k.as_str()) {
                    continue;
                }
                let av = a.outputs.get(k).and_then(|v| v.as_str()).map(String::from);
                let bv = b.outputs.get(k).and_then(|v| v.as_str()).map(String::from);
                let (ok, one_missing) = cmp(format!("step:{name}:{k}"), av, bv, false, &mut hashes);
                if one_missing {
                    missing = true;
                } else if !ok {
                    differs = true;
                }
            }
        }
        steps.push(StepAgreement {
            name: name.to_string(),
            qed: qs.map(|s| s.verdict),
            witness: ws.map(|s| s.verdict),
            agree,
        });
    }
    let qe: BTreeMap<&str, &str> = qed
        .evidence
        .exports
        .iter()
        .map(|e| (e.role.as_str(), e.sha256.as_str()))
        .collect();
    let we: BTreeMap<&str, &str> = witness
        .evidence
        .exports
        .iter()
        .map(|e| (e.role.as_str(), e.sha256.as_str()))
        .collect();
    let roles: BTreeSet<&str> = qe.keys().chain(we.keys()).copied().collect();
    for role in roles {
        let (ok, one_missing) = cmp(
            format!("export:{role}"),
            qe.get(role).map(|s| s.to_string()),
            we.get(role).map(|s| s.to_string()),
            true,
            &mut hashes,
        );
        if one_missing {
            missing = true;
        } else if !ok {
            differs = true;
        }
    }
    let (ok, _) = cmp(
        "declarations".into(),
        Some(qed.evidence.declarations.sha256.clone()),
        Some(witness.evidence.declarations.sha256.clone()),
        true,
        &mut hashes,
    );
    if !ok {
        differs = true;
    }
    let qd: BTreeMap<&str, &DeclarationHashes> =
        qed_decls.iter().map(|d| (d.name.as_str(), d)).collect();
    let wd: BTreeMap<&str, &DeclarationHashes> =
        witness_decls.iter().map(|d| (d.name.as_str(), d)).collect();
    let dnames: BTreeSet<&str> = qd.keys().chain(wd.keys()).copied().collect();
    for n in dnames {
        let (a, b) = (qd.get(n), wd.get(n));
        for (field, get) in [
            (
                "type",
                (|d: &DeclarationHashes| d.type_sha256.clone()) as fn(&DeclarationHashes) -> String,
            ),
            ("statement", |d: &DeclarationHashes| {
                d.statement_sha256.clone()
            }),
        ] {
            let (ok, _) = cmp(
                format!("decl:{n}:{field}"),
                a.map(|d| get(d)),
                b.map(|d| get(d)),
                false,
                &mut hashes,
            );
            if !ok {
                differs = true;
            }
        }
    }
    let same_environment = qed.environment.id == witness.environment.id
        && qed.environment.kernel_profile == witness.environment.kernel_profile;
    let verdict = if !same_subject {
        AgreementVerdict::DifferentSubject
    } else if differs {
        AgreementVerdict::Disagree
    } else if missing || !same_environment {
        AgreementVerdict::Partial
    } else {
        AgreementVerdict::Agree
    };
    Agreement {
        verdict,
        qed_result: qed.claim.result.as_str().into(),
        witness_result: witness.claim.result.as_str().into(),
        same_environment,
        steps,
        hashes,
        hashes_compared: compared,
    }
}

/// A random witness key, as `qed-verify witness keygen` makes one.
pub fn generate_key() -> SigningKey {
    crate::log::random_signing_key()
}

/// The digest of a payload's subject, as a witness computes it before running.
pub fn subject_sha256(subject: &Subject) -> Result<String, CanonicalError> {
    subject.digest()
}

/// SHA-256 hex of bytes (re-exported for witnesses' tools).
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attestation::{ExportRef, tests::sample};

    fn decls() -> Vec<DeclarationHashes> {
        vec![DeclarationHashes {
            name: "Cat.solution".into(),
            kind: "theorem".into(),
            type_sha256: "aa".repeat(32),
            statement_sha256: "bb".repeat(32),
            axioms: vec!["propext".into()],
        }]
    }

    fn att_for(runner: &str, operated_by: &str) -> Attestation {
        let mut a = sample();
        a.run.runner = runner.into();
        a.run.operated_by = operated_by.into();
        a.evidence.exports.push(ExportRef {
            role: "solution".into(),
            sha256: "cc".repeat(32),
            bytes: 10,
            format_version: "3.1.0".into(),
            declarations: 1,
            stored: false,
        });
        a.evidence.declarations.count = 1;
        a.evidence.declarations.sha256 = declarations_sha256(&decls()).unwrap();
        a.seal().unwrap()
    }

    fn submission(key: &SigningKey) -> (SignedWitnessRun, Witness) {
        let kid = key_id(&key.verifying_key());
        let att = att_for(&kid, "witness");
        let payload = WitnessRun {
            schema: SCHEMA.into(),
            witness: kid.clone(),
            subject_sha256: att.subject.digest().unwrap(),
            attestation: att,
            declarations: decls(),
            submitted_at: "2026-12-02T12:00:00Z".into(),
        };
        let w = Witness {
            key_id: kid,
            display_name: "Ada".into(),
            url: None,
            public_key: B64.encode(key.verifying_key().as_bytes()),
            operated_by_qed: false,
        };
        (sign(key, payload).unwrap(), w)
    }

    #[test]
    fn a_signed_submission_verifies_and_tampering_is_refused() {
        let key = generate_key();
        let (sub, w) = submission(&key);
        verify_submission(&sub, &w).unwrap();

        let mut changed = sub.clone();
        changed.payload.declarations[0].axioms.clear();
        assert_eq!(verify_submission(&changed, &w), Err(Refusal::BadSignature));

        let other = generate_key();
        let (resigned, _) = submission(&other);
        assert!(matches!(
            verify_submission(&resigned, &w),
            Err(Refusal::WrongWitness { .. })
        ));

        let mut unsealed = sub.payload.clone();
        unsealed.attestation.claim.axioms.push("sorryAx".into());
        let s = sign(&key, unsealed).unwrap();
        assert_eq!(verify_submission(&s, &w), Err(Refusal::BadSeal));

        let mut as_qed = sub.payload.clone();
        as_qed.attestation = att_for(&w.key_id, "qed");
        let s = sign(&key, as_qed).unwrap();
        assert_eq!(verify_submission(&s, &w), Err(Refusal::WrongRunner));
    }

    #[test]
    fn agreement_per_step_and_per_hash() {
        let q = att_for("qed", "qed");
        let w = att_for("ed25519:0011223344556677", "witness");
        let a = agreement(&q, &decls(), &w, &decls());
        assert_eq!(a.verdict, AgreementVerdict::Agree, "{a:?}");
        assert!(
            a.hashes
                .iter()
                .any(|h| h.what == "export:solution" && h.agree)
        );

        let mut w2 = w.clone();
        w2.evidence.exports[0].sha256 = "dd".repeat(32);
        let a = agreement(&q, &decls(), &w2, &decls());
        assert_eq!(a.verdict, AgreementVerdict::Disagree);

        let mut wd = decls();
        wd[0].type_sha256 = "ee".repeat(32);
        let a = agreement(&q, &decls(), &w, &wd);
        assert_eq!(a.verdict, AgreementVerdict::Disagree);
        assert!(
            a.hashes
                .iter()
                .any(|h| h.what == "decl:Cat.solution:type" && !h.agree)
        );

        let mut w3 = w.clone();
        w3.steps[0].verdict = StepVerdict::Rejected;
        w3.claim.result = crate::run::RunResult::Fail;
        let a = agreement(&q, &decls(), &w3, &decls());
        assert_eq!(a.verdict, AgreementVerdict::Disagree);
        assert!(!a.steps[0].agree);

        let mut w4 = w.clone();
        if let Subject::Pair(p) = &mut w4.subject {
            p.external_id = "x-2".into();
        }
        assert_eq!(
            agreement(&q, &decls(), &w4, &decls()).verdict,
            AgreementVerdict::DifferentSubject
        );

        let mut w5 = w.clone();
        w5.environment.kernel_profile = "fewer".into();
        assert_eq!(
            agreement(&q, &decls(), &w5, &decls()).verdict,
            AgreementVerdict::Partial
        );
    }

    /// Review 2 (B R2-2): a run that differs only in the digest of its describe lines, or lacks it,
    /// agrees: they are display data.
    #[test]
    fn the_describe_digest_is_never_compared() {
        let mut q = att_for("qed", "qed");
        let mut w = att_for("ed25519:0011223344556677", "witness");
        q.steps[0]
            .outputs
            .insert("describe_sha256".into(), serde_json::json!("aa".repeat(32)));
        w.steps[0]
            .outputs
            .insert("describe_sha256".into(), serde_json::json!("bb".repeat(32)));
        let a = agreement(&q, &decls(), &w, &decls());
        assert_eq!(a.verdict, AgreementVerdict::Agree, "{a:?}");
        assert!(a.hashes.iter().all(|h| !h.what.contains("describe")));
        w.steps[0].outputs.remove("describe_sha256");
        assert_eq!(
            agreement(&q, &decls(), &w, &decls()).verdict,
            AgreementVerdict::Agree
        );
    }
}
