//! Reviewed public source policy shared by the worker and the public registry readers.

use crate::project::RepoId;
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
const MAX_POLICY_BYTES: usize = 64 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrySourceRule {
    pub repository: String,
    pub commit: String,
    pub subdirectory: String,
    pub licence: String,
    pub licence_sha256: String,
}

impl RegistrySourceRule {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            RepoId::parse(&format!("https://{}", self.repository))?.key() == self.repository
                && self.commit.len() == 40
                && self
                    .commit
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && (self.subdirectory.is_empty()
                    || crate::project::project_directory(&self.subdirectory).is_ok())
                && matches!(
                    self.licence.as_str(),
                    "MIT" | "Apache-2.0" | "BSD-2-Clause" | "BSD-3-Clause"
                )
                && crate::module::is_sha256(&self.licence_sha256),
            "invalid public registry source rule"
        );
        Ok(())
    }
    pub fn matches(&self, repository: &str, commit: &str, path: Option<&str>) -> bool {
        repository.starts_with("https://")
            && RepoId::parse(repository).is_ok_and(|r| r.key() == self.repository)
            && commit == self.commit
            && path.unwrap_or_default() == self.subdirectory
    }
    /// Exact reviewed source and licence-file identity. No user-supplied API field grants this review.
    pub fn review_sha256(&self) -> anyhow::Result<String> {
        self.validate()?;
        Ok(crate::canonical::sha256_of_serializable(self)?)
    }
}

#[derive(Debug, Clone)]
pub struct RegistryPolicy {
    pub store_sha256: String,
    pub policy_sha256: String,
    pub review_digests: Vec<String>,
    pub log_key: ed25519_dalek::VerifyingKey,
    pub sources: Vec<RegistrySourceRule>,
}

impl RegistryPolicy {
    pub fn from_values(var: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Self>> {
        let (store, rules, key) = (
            var("QED_REGISTRY_STORE_SHA256"),
            var("QED_REGISTRY_PUBLIC_SOURCES"),
            var("QED_REGISTRY_LOG_KEY_HEX"),
        );
        let (store_sha256, rules, key) = match (store, rules, key) {
            (None, None, None) => return Ok(None),
            (Some(store), Some(rules), Some(key)) => (store, rules, key),
            _ => anyhow::bail!(
                "registry requires exact store, public source policy and log-key pins"
            ),
        };
        ensure!(
            crate::module::is_sha256(&store_sha256)
                && rules.len() <= MAX_POLICY_BYTES
                && crate::module::is_sha256(&key),
            "invalid registry policy identity"
        );
        let key: [u8; 32] = hex::decode(key)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid registry public log key"))?;
        let log_key = ed25519_dalek::VerifyingKey::from_bytes(&key)?;
        let mut sources: Vec<RegistrySourceRule> = serde_json::from_str(&rules)?;
        ensure!(
            sources.len() <= 64,
            "registry policy source count outside its bound"
        );
        let mut identities = BTreeSet::new();
        for source in &sources {
            source.validate()?;
            ensure!(
                identities.insert((&source.repository, &source.commit, &source.subdirectory)),
                "repeated registry source rule"
            );
        }
        sources.sort_by(|a, b| {
            (&a.repository, &a.commit, &a.subdirectory).cmp(&(
                &b.repository,
                &b.commit,
                &b.subdirectory,
            ))
        });
        // This digest identifies policy semantics, not the changing rule set.
        let policy_sha256 = crate::canonical::sha256_of_serializable(&serde_json::json!({
            "schema":"qed.public-package-source-policy/v1", "review":"exact-operator-source-and-licence-bytes", "licences":["MIT","Apache-2.0","BSD-2-Clause","BSD-3-Clause"], "profile":"unconditional-ordinary-pure-lean"
        }))?;
        let review_digests = sources
            .iter()
            .map(RegistrySourceRule::review_sha256)
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Some(Self {
            store_sha256,
            policy_sha256,
            review_digests,
            log_key,
            sources,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rule(repo: &str) -> RegistrySourceRule {
        RegistrySourceRule {
            repository: repo.into(),
            commit: "a".repeat(40),
            subdirectory: "registry-base".into(),
            licence: "MIT".into(),
            licence_sha256: "b".repeat(64),
        }
    }
    fn policy(rules: &[RegistrySourceRule]) -> RegistryPolicy {
        RegistryPolicy::from_values(&|name| match name {
            "QED_REGISTRY_STORE_SHA256" => Some("c".repeat(64)),
            "QED_REGISTRY_PUBLIC_SOURCES" => Some(serde_json::to_string(rules).unwrap()),
            "QED_REGISTRY_LOG_KEY_HEX" => Some(hex::encode(
                ed25519_dalek::SigningKey::from_bytes(&[4; 32])
                    .verifying_key()
                    .as_bytes(),
            )),
            _ => None,
        })
        .unwrap()
        .unwrap()
    }
    #[test]
    fn adding_rules_preserves_existing_review_and_policy_semantics() {
        let a = rule("github.com/example/base");
        let b = rule("github.com/example/other");
        let one = policy(std::slice::from_ref(&a));
        let two = policy(&[b.clone(), a.clone()]);
        let removed = policy(&[b]);
        assert_eq!(one.policy_sha256, two.policy_sha256);
        assert_eq!(one.policy_sha256, removed.policy_sha256);
        let digest = a.review_sha256().unwrap();
        assert!(two.review_digests.contains(&digest));
        assert!(!removed.review_digests.contains(&digest));
        assert!(a.matches(
            "https://github.com/example/base",
            &a.commit,
            Some("registry-base")
        ));
        assert!(!a.matches("https://github.com/example/base", &a.commit, None));
    }
    #[test]
    fn partial_registry_configuration_is_refused() {
        assert!(
            RegistryPolicy::from_values(
                &|name| (name == "QED_REGISTRY_STORE_SHA256").then(|| "a".repeat(64))
            )
            .is_err()
        );
        assert!(RegistryPolicy::from_values(&|_| None).unwrap().is_none());
    }
}
