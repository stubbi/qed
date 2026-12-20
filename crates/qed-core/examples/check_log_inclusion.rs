//! Offline verifier for the qualification gate. Only the operator's key file is trusted.
//! The caller supplies the entries it expects from the private checks and one public suffix.

use std::io::{self, Read};

use anyhow::{Context, Result, ensure};
use qed_core::log::{self, Entry, InclusionTarget, MAX_INCLUSION_SUFFIX, SignedHead};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    head: SignedHead,
    entries: Vec<Entry>,
    targets: Vec<Entry>,
}

fn verify(key: &str, proof: &Proof) -> Result<String> {
    let key = log::parse_public_key(key)?;
    let first = proof.targets.first().context("missing check entries")?;
    ensure!(
        proof.targets.len() <= MAX_INCLUSION_SUFFIX,
        "too many checks"
    );
    // Verify every link and the signature once. The entire suffix is now authenticated.
    let inclusion = log::verify_inclusion(
        &key,
        &InclusionTarget {
            seq: first.seq,
            attestation_sha256: first.attestation_sha256.clone(),
            entry_sha256: first.entry_sha256.clone(),
        },
        &proof.entries,
        &proof.head,
    )?;
    let mut previous = 0;
    for wanted in &proof.targets {
        ensure!(wanted.seq > previous, "repeated or unordered check entry");
        let offset = usize::try_from(wanted.seq - first.seq)?;
        ensure!(
            proof.entries.get(offset) == Some(wanted),
            "check entry {} differs from the signed log",
            wanted.seq
        );
        previous = wanted.seq;
    }
    Ok(inclusion.trusted_key_sha256().to_owned())
}

fn main() -> Result<()> {
    const LIMIT: u64 = 3 << 20;
    let path = std::env::args_os()
        .nth(1)
        .context("missing public key file")?;
    let mut key = String::new();
    std::fs::File::open(path)?
        .take(65)
        .read_to_string(&mut key)?;
    ensure!(key.len() <= 64, "public key file too large");
    let mut input = Vec::new();
    io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input)?;
    ensure!(input.len() as u64 <= LIMIT, "proof too large");
    println!("{}", verify(&key, &serde_json::from_slice(&input)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> (String, Proof) {
        let signer = log::LogSigner::generate();
        let key = log::publish_key(&signer.verifying_key())
            .unwrap()
            .public_key;
        let mut chain = Vec::new();
        for i in 0..6 {
            chain.push(Entry::next(chain.last(), &qed_core::sha256_hex(&[i])));
        }
        let head = signer.sign_head(6, &chain[5].entry_sha256);
        let entries = chain[1..].to_vec();
        let targets = vec![chain[1].clone(), chain[4].clone()];
        (
            key,
            Proof {
                head,
                entries,
                targets,
            },
        )
    }

    #[test]
    fn requires_the_pinned_key_and_a_complete_chain() {
        let (key, mut proof) = example();
        let other = example().0;
        assert!(verify(&key, &proof).is_ok());
        assert!(verify(&other, &proof).is_err());
        proof.entries.remove(2);
        assert!(verify(&key, &proof).is_err());
    }

    #[test]
    fn checks_every_target_including_its_predecessor_and_order() {
        let (key, mut proof) = example();
        proof.targets[1].prev = log::GENESIS.into();
        assert!(verify(&key, &proof).is_err());
        proof.targets[1] = proof.targets[0].clone();
        assert!(verify(&key, &proof).is_err());
        proof.targets.clear();
        assert!(verify(&key, &proof).is_err());
    }
}
