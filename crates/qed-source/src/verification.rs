//! Immutable inputs for independent verification requests. This is an input
//! protocol, not the verifier's internal execution plan.
use std::collections::HashSet;
use std::io::Read;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Revision;

pub const SCHEMA: &str = "qed.verification-batch/v1";
pub const MAX_ITEMS: usize = 100;
pub const MAX_MODULES: usize = 16;
pub const MAX_FILE_BYTES: usize = 512 * 1024;
pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub schema: String,
    pub request_id: String,
    pub items: Vec<Item>,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub key: String,
    pub environment: String,
    pub input: Input,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributors: Vec<Contributor>,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Source {
        revision: Revision,
    },
    Pair {
        challenge: Vec<Module>,
        solution: Solution,
        comparison: Comparison,
    },
    Project {
        repository: String,
        commit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comparators: Vec<String>,
    },
    /// A delta export to check (ADR 0056). QED compiles nothing: it reads the export the client
    /// uploaded with `PUT /api/v1/exports/{sha256}` and runs its counted kernels on it. Off
    /// unless QED takes checks in the item's environment.
    Export(crate::check::CheckSpec),
}

impl Input {
    /// Whether this input is a check of a submitted export.
    pub fn is_export(&self) -> bool {
        matches!(self, Input::Export(_))
    }
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub module: String,
    pub path: String,
    pub text: String,
}

/// Attribution reported by the submitting observer; not account authentication.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contributor {
    pub provider: String,
    pub handle: String,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Solution {
    pub path: String,
    pub text: String,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Polarity {
    Proof,
    Disproof,
}
impl Polarity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proof => "proof",
            Self::Disproof => "disproof",
        }
    }
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Comparison {
    Statement {
        module: String,
        target: String,
        result: String,
        polarity: Polarity,
    },
    SameName {
        module: String,
        theorems: Vec<String>,
    },
}

/// An origin is an asserted locator. It is not an authenticated identity;
/// The source reference and reported contributors stay separate from sign-in claims.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    GithubPullRequest {
        repository: String,
        number: u64,
        head: String,
        path: String,
    },
}

/// A public source of published items: a GitHub repository at a commit (ADR 0045).
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSource {
    /// `https://github.com/<owner>/<repo>`, without `.git` or a trailing slash.
    pub repository: String,
    /// The full commit: 40 lowercase hexadecimal digits.
    pub commit: String,
}

/// A request to publish items of a batch from a public source.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationRequest {
    pub source: PublicSource,
    /// Keys of the batch's items. Omit for every item that can be published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<String>>,
}

/// A source's request, relayed by the client, to withdraw published items.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithdrawalRequest {
    pub items: Vec<String>,
    /// Why, in 1 to 500 characters: kept with the request, never shown on a public page.
    pub reason: String,
}

/// A GitHub login: 1 to 39 letters, digits and single hyphens, not at either end.
fn github_login(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 39
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
}

impl PublicSource {
    /// The owner and repository of a GitHub repository address, as written.
    pub fn github(&self) -> Option<(&str, &str)> {
        let (owner, repo) = self
            .repository
            .strip_prefix("https://github.com/")?
            .split_once('/')?;
        let repo_ok = !repo.is_empty()
            && repo.len() <= 100
            && repo != "."
            && repo != ".."
            && !repo.ends_with(".git")
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        (github_login(owner) && repo_ok).then_some((owner, repo))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.github().is_some(),
            "source.repository must be https://github.com/<owner>/<repository>, without .git or a trailing slash"
        );
        ensure!(
            commit(&self.commit),
            "source.commit must be the full commit: 40 lowercase hexadecimal digits"
        );
        Ok(())
    }
}

fn item_keys(items: &[String]) -> Result<()> {
    ensure!(
        !items.is_empty() && items.len() <= MAX_ITEMS,
        "items names 1 to {MAX_ITEMS} keys"
    );
    let mut seen = HashSet::new();
    for key in items {
        ensure!(
            safe_key(key, 128) && seen.insert(key),
            "invalid or duplicate item key: {key}"
        );
    }
    Ok(())
}

impl PublicationRequest {
    pub fn validate(&self) -> Result<()> {
        self.source.validate()?;
        if let Some(items) = &self.items {
            item_keys(items)?;
        }
        Ok(())
    }
}

impl WithdrawalRequest {
    pub fn validate(&self) -> Result<()> {
        item_keys(&self.items)?;
        let n = self.reason.chars().count();
        ensure!(
            (1..=500).contains(&n) && !self.reason.chars().any(char::is_control),
            "reason is 1 to 500 characters on one line"
        );
        Ok(())
    }
}

fn safe_key(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-/".contains(&b))
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit() && !b.is_ascii_uppercase()
            }
        })
}

fn commit(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn path(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-'".contains(&b))
        })
}

fn lean_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.split('.').all(|p| {
            !p.is_empty()
                && !p.starts_with(|c: char| c.is_ascii_digit())
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_'".contains(&b))
        })
}

fn repository(s: &str) -> bool {
    let Ok(url) = Url::parse(s) else {
        return false;
    };
    s.len() <= 512
        && url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && url.query().is_none()
        && url.path().strip_prefix('/').is_some_and(path)
}

impl Batch {
    pub fn read(input: impl Read) -> Result<Self> {
        let mut bytes = Vec::new();
        input
            .take((MAX_BODY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= MAX_BODY_BYTES,
            "verification batch is too large"
        );
        let batch: Self = serde_json::from_slice(&bytes).context("read verification batch")?;
        batch.validate()?;
        Ok(batch)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_for_owner(false)
    }

    pub fn validate_for_owner(&self, qualification: bool) -> Result<()> {
        ensure!(self.schema == SCHEMA, "expected {SCHEMA}");
        ensure!(
            uuid(&self.request_id),
            "request_id must be a canonical UUID"
        );
        ensure!(
            !self.items.is_empty() && self.items.len() <= MAX_ITEMS,
            "a batch contains 1 to {MAX_ITEMS} items"
        );
        let mut keys = HashSet::new();
        let mut bytes = 0usize;
        for item in &self.items {
            ensure!(
                safe_key(&item.key, 128) && keys.insert(&item.key),
                "invalid or duplicate item key: {}",
                item.key
            );
            ensure!(
                safe_key(&item.environment, 128) && !item.environment.contains('/'),
                "invalid environment for {}",
                item.key
            );
            bytes = bytes.saturating_add(
                item.input
                    .validate(&item.environment, qualification)
                    .with_context(|| format!("item {}", item.key))?,
            );
            ensure!(
                bytes <= MAX_SOURCE_BYTES,
                "batch source exceeds {MAX_SOURCE_BYTES} bytes"
            );
            ensure!(
                item.contributors.len() <= 16,
                "at most 16 reported contributors per item"
            );
            let mut contributors = HashSet::new();
            for contributor in &item.contributors {
                ensure!(
                    !contributor.provider.is_empty()
                        && contributor.provider.len() <= 32
                        && contributor
                            .provider
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "invalid contributor provider"
                );
                ensure!(
                    !contributor.handle.is_empty()
                        && contributor.handle.len() <= 128
                        && contributor
                            .handle
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b)),
                    "invalid contributor handle"
                );
                let normalized = if contributor.provider == "github" {
                    contributor.handle.to_ascii_lowercase()
                } else {
                    contributor.handle.clone()
                };
                ensure!(
                    contributors.insert((contributor.provider.as_str(), normalized)),
                    "duplicate contributor"
                );
            }
            if let Some(origin) = &item.origin {
                origin
                    .validate()
                    .with_context(|| format!("origin of {}", item.key))?;
                let Origin::GithubPullRequest { path, .. } = origin;
                match &item.input {
                    Input::Pair { solution, .. } => {
                        ensure!(&solution.path == path, "origin must name the solution path")
                    }
                    Input::Source { .. } | Input::Export(_) => {}
                    Input::Project { .. } => {
                        anyhow::bail!("PR file attribution requires a proof or standalone source")
                    }
                }
            }
        }
        Ok(())
    }
}

impl Module {
    fn validate(&self) -> Result<usize> {
        ensure!(lean_name(&self.module), "invalid module name");
        ensure!(
            path(&self.path) && self.path.ends_with(".lean"),
            "invalid Lean source path"
        );
        ensure!(
            !self.text.is_empty() && self.text.len() <= MAX_FILE_BYTES && !self.text.contains('\0'),
            "invalid source length or NUL"
        );
        Ok(self.text.len())
    }
}

impl Input {
    fn validate(&self, environment: &str, qualification: bool) -> Result<usize> {
        match self {
            Self::Source { revision } => Ok(serde_json::to_vec(revision)?.len()),
            Self::Pair {
                challenge,
                solution,
                comparison,
            } => {
                ensure!(
                    !challenge.is_empty() && challenge.len() <= MAX_MODULES,
                    "pair needs 1 to {MAX_MODULES} challenge files"
                );
                let mut modules = HashSet::new();
                let mut paths = HashSet::new();
                ensure!(
                    path(&solution.path)
                        && solution.path.ends_with(".lean")
                        && !solution.text.is_empty()
                        && solution.text.len() <= MAX_FILE_BYTES
                        && !solution.text.contains('\0'),
                    "invalid solution file"
                );
                let mut bytes = solution.text.len();
                for m in challenge {
                    bytes = bytes.saturating_add(m.validate()?);
                    ensure!(
                        !matches!(
                            m.module.split('.').next(),
                            Some("QedSubmission" | "QedRoot" | "Init" | "Lean" | "Std" | "Lake")
                        ),
                        "reserved challenge module"
                    );
                    ensure!(
                        modules.insert(m.module.as_str()) && paths.insert(m.path.as_str()),
                        "duplicate challenge module or path"
                    );
                }
                ensure!(
                    !paths.contains(solution.path.as_str()),
                    "solution must be separate from challenge files"
                );
                match comparison {
                    Comparison::Statement {
                        module,
                        target,
                        result,
                        ..
                    } => {
                        ensure!(
                            modules.contains(module.as_str())
                                && lean_name(target)
                                && lean_name(result),
                            "invalid statement comparison"
                        );
                    }
                    Comparison::SameName { module, theorems } => {
                        ensure!(
                            modules.contains(module.as_str())
                                && theorems.len() == 1
                                && theorems.iter().all(|n| lean_name(n)),
                            "a same-name item must name exactly one theorem"
                        );
                    }
                }
                Ok(bytes)
            }
            Self::Export(spec) => {
                crate::check::CheckSpec::validate_parts(
                    &spec.export_sha256,
                    &spec.fields,
                    environment,
                    qualification,
                )
                .map_err(|r| anyhow::anyhow!("{} ({})", r.message, r.code))?;
                Ok(spec.fields.source.len())
            }
            Self::Project {
                repository: repo,
                commit: sha,
                path: directory,
                comparators,
            } => {
                ensure!(
                    repository(repo) && commit(sha),
                    "project needs an HTTPS repository and exact commit"
                );
                ensure!(
                    directory.as_deref().is_none_or(path),
                    "invalid project path"
                );
                ensure!(
                    comparators.len() <= 64
                        && comparators.iter().all(|p| path(p) && p.ends_with(".json")),
                    "invalid comparator paths"
                );
                Ok(0)
            }
        }
    }
}

impl Origin {
    fn validate(&self) -> Result<()> {
        let Self::GithubPullRequest {
            repository,
            number,
            head,
            path: file,
        } = self;
        ensure!(
            repository.len() <= 200 && repository.split('/').count() == 2 && path(repository),
            "use an owner/repository locator"
        );
        ensure!(
            *number > 0 && *number <= i64::MAX as u64 && commit(head),
            "invalid PR number or head commit"
        );
        ensure!(path(file) && file.ends_with(".lean"), "invalid proof path");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_item_is_a_check_and_its_limits_hold_in_a_batch() {
        let item = |source: String| {
            serde_json::json!({"schema": SCHEMA, "request_id": "2e5b7247-030f-435a-8b56-3641e59461b0",
                "items": [{"key":"k", "environment":"v4.33.1-fc-9097e2f9", "input": {"kind":"export",
                    "export_sha256":"a".repeat(64), "module":"Submission", "source": source,
                    "namespace":"alice/pr-1"}}]})
        };
        let batch: Batch =
            serde_json::from_value(item("theorem t : True := trivial".into())).unwrap();
        assert!(batch.items[0].input.is_export());
        batch.validate().unwrap();
        let big: Batch =
            serde_json::from_value(item("x".repeat(crate::check::MAX_SOURCE_BYTES + 1))).unwrap();
        assert!(format!("{:#}", big.validate().unwrap_err()).contains("source_too_large"));
        assert!(big.validate_for_owner(true).is_err());
        let mut large = item("a".repeat(crate::check::FC_QUALIFICATION_BYTES));
        large["items"][0]["input"]["fresh"] = serde_json::json!(true);
        let mut large: Batch = serde_json::from_value(large).unwrap();
        large.validate_for_owner(true).unwrap();
        assert!(large.validate().is_err());
        large.items[0].environment = "v4.36.0-core".into();
        assert!(large.validate_for_owner(true).is_err());
        let mut olean = item("s".into());
        olean["items"][0]["input"]["olean"] = serde_json::json!("AAAA");
        let olean: Batch = serde_json::from_value(olean).unwrap();
        assert!(format!("{:#}", olean.validate().unwrap_err()).contains("invalid_check"));
    }

    fn valid() -> Batch {
        serde_json::from_value(serde_json::json!({
            "schema": SCHEMA, "request_id": "2e5b7247-030f-435a-8b56-3641e59461b0",
            "items": [{"key":"proof-1", "environment":"v4.36.0-core", "input": {
                "kind":"pair", "challenge":[{"module":"Statement","path":"Statement.lean","text":"theorem x : True := sorry"}],
                "solution":{"path":"Proof.lean","text":"import Statement\ntheorem solution : True := True.intro"},
                "comparison":{"kind":"statement","module":"Statement","target":"x","result":"solution","polarity":"proof"}
            }, "origin":{"kind":"github_pull_request","repository":"owner/repo","number":42,"head":"a".repeat(40),"path":"Proof.lean"}}]
        })).unwrap()
    }

    #[test]
    fn valid_batch_round_trips() {
        let batch = valid();
        batch.validate().unwrap();
        assert_eq!(
            Batch::read(serde_json::to_vec(&batch).unwrap().as_slice()).unwrap(),
            batch
        );
    }

    #[test]
    fn refuses_duplicate_keys_and_unbounded_batch() {
        let mut batch = valid();
        batch.items.push(batch.items[0].clone());
        assert!(batch.validate().is_err());
        batch.items = vec![batch.items[0].clone(); MAX_ITEMS + 1];
        assert!(batch.validate().is_err());
    }

    #[test]
    fn refuses_forged_author_field_and_unbound_origin() {
        let mut serialized = serde_json::to_value(valid()).unwrap();
        serialized["items"][0]["origin"]["author"] = serde_json::json!("someone");
        assert!(serde_json::from_value::<Batch>(serialized).is_err());
        let mut batch = valid();
        let Some(Origin::GithubPullRequest { path, .. }) = &mut batch.items[0].origin else {
            panic!("fixture origin");
        };
        *path = "Other.lean".into();
        assert!(batch.validate().is_err());
    }

    #[test]
    fn pair_files_allow_larger_proofs_but_keep_strict_source_budget() {
        let mut batch = valid();
        let Input::Pair { solution, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        solution.text = "x".repeat(MAX_FILE_BYTES);
        batch.validate().unwrap();
        let Input::Pair { solution, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        solution.text.push('x');
        assert!(batch.validate().is_err());
        let Input::Pair { solution, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        solution.text.pop();
        let item = batch.items[0].clone();
        batch.items = (0..17)
            .map(|i| Item {
                key: format!("item-{i}"),
                ..item.clone()
            })
            .collect();
        assert!(batch.validate().is_err());
    }

    #[test]
    fn same_name_comparison_seals_one_theorem_per_item() {
        let mut batch = valid();
        let Input::Pair { comparison, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        *comparison = Comparison::SameName {
            module: "Statement".into(),
            theorems: vec!["x".into(), "y".into()],
        };
        assert!(batch.validate().is_err());
        let Input::Pair { comparison, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        *comparison = Comparison::SameName {
            module: "Statement".into(),
            theorems: vec!["x".into()],
        };
        batch.validate().unwrap();
    }

    #[test]
    fn a_publication_names_one_github_repository_at_a_full_commit() {
        let good = PublicationRequest {
            source: PublicSource {
                repository: "https://github.com/lefttosolve2/open-math-agents".into(),
                commit: "4481251".to_string() + &"0".repeat(33),
            },
            items: None,
        };
        good.validate().unwrap();
        assert_eq!(
            good.source.github(),
            Some(("lefttosolve2", "open-math-agents"))
        );
        for repository in [
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo/",
            "https://github.com/owner",
            "https://github.com/owner/repo/tree/main",
            "http://github.com/owner/repo",
            "https://gitlab.com/owner/repo",
            "https://github.com/-owner/repo",
            "https://github.com/owner/..",
        ] {
            let mut bad = good.clone();
            bad.source.repository = repository.into();
            assert!(bad.validate().is_err(), "{repository}");
        }
        let mut short = good.clone();
        short.source.commit = "4481251".into();
        assert!(short.validate().is_err());
        let mut twice = good.clone();
        twice.items = Some(vec!["a".into(), "a".into()]);
        assert!(twice.validate().is_err());
        let mut none = good;
        none.items = Some(vec![]);
        assert!(none.validate().is_err());
        assert!(
            serde_json::from_value::<PublicationRequest>(serde_json::json!({
                "source": {"repository": "https://github.com/a/b", "commit": "a".repeat(40), "branch": "main"}
            }))
            .is_err()
        );
        let withdrawal = WithdrawalRequest {
            items: vec!["a".into()],
            reason: "The author asked for removal.".into(),
        };
        withdrawal.validate().unwrap();
        let mut long = withdrawal.clone();
        long.reason = "x".repeat(501);
        assert!(long.validate().is_err());
        let mut lines = withdrawal;
        lines.reason = "a\nb".into();
        assert!(lines.validate().is_err());
    }

    #[test]
    fn refuses_unpinned_projects_and_invalid_module_paths() {
        let mut batch = valid();
        let Input::Pair { challenge, .. } = &mut batch.items[0].input else {
            panic!("fixture pair");
        };
        challenge[0].path = "../Statement.lean".into();
        assert!(batch.validate().is_err());
        batch.items[0].origin = None;
        batch.items[0].input = Input::Project {
            repository: "https://github.com/owner/repo".into(),
            commit: "main".into(),
            path: None,
            comparators: vec![],
        };
        assert!(batch.validate().is_err());
    }
}
