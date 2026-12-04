//! Formalizations listed by a public registry's JSON API (CC0 data; its `llms.txt` asks machines
//! to read the JSON, not the pages). Internal label only: the registry's name never reaches a
//! page, the API, MCP or a public document (AGENTS.md, "Rules"). Candidates are stored under a
//! neutral source and listed under each repository's own project, with the repository's licence
//! and authors.
//!
//! Each entry pins a public GitHub repository at a 40-digit commit, an optional directory of the
//! Lake project, and a comparator configuration. It becomes a project candidate at that commit, in
//! that directory, with that configuration, in the environment that matches its toolchain and
//! package revisions. The registry's own verdicts, trust levels and reviews are kept as internal
//! provenance and never decide anything: QED verifies every entry itself.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::environments::{self, EnvSummary};
use super::fetch::{Fetch, HttpStatus};
use super::git_repo::project_candidate_at;
use super::{Discovery, Found, SourceAdapter, SourceInfo};

pub const BASE: &str = "https://data.palomar-registry.org";

/// Largest listing page (the API promises 512 KiB) and entry record QED reads.
const MAX_PAGE: usize = 1 << 20;
const MAX_ENTRY: usize = 2 << 20;
const MAX_PAGES: usize = 4096;

/// The neutral source the candidates are stored under; it names no registry.
pub fn source() -> SourceInfo {
    SourceInfo {
        id: "formalizations".into(),
        name: "Formalizations in public repositories".into(),
        kind: "repository".into(),
        url: None,
        licence: Some("per repository".into()),
    }
}

pub struct Registry {
    pub source: SourceInfo,
    pub fetch: Arc<dyn Fetch>,
    /// `https://data.palomar-registry.org`, or another origin serving the same API.
    pub base: String,
    pub environments: Vec<EnvSummary>,
    /// Read every entry again, not only those the cursor has not seen at their version.
    pub full: bool,
}

/// One entry of a listing page: what is needed to fetch its full record.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    id: String,
    version: u64,
    path: String,
}

fn listed(e: &Value) -> Result<Listed, String> {
    let id = e["id"].as_str().unwrap_or_default().to_string();
    let version = e["version"].as_u64().unwrap_or(0);
    let path = e["path"].as_str().unwrap_or_default().to_string();
    let ok_id = id.len() == 25
        && id.starts_with("PALOMAR-")
        && id[8..].bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7 | 10) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !ok_id || version == 0 || path != format!("entries/{id}-v{version}.json") {
        return Err(format!(
            "the listing names an entry QED does not recognise: id {id:?}, version {version}, path {path:?}"
        ));
    }
    Ok(Listed { id, version, path })
}

/// `value` percent-encoded for a query string: unreserved characters as they are, every other
/// byte as `%XX`.
fn query_value(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A GitHub `owner/repo` as the registry writes it.
fn github_repo(name: &str) -> Option<String> {
    let (o, r) = name.split_once('/')?;
    let part = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (part(o) && part(r)).then(|| format!("https://github.com/{o}/{r}"))
}

/// The candidate of one entry record. An error means the record cannot become a candidate at
/// all; a candidate QED cannot check in any environment it has comes back with `skip` set.
pub fn candidate_of(record: &Value, envs: &[EnvSummary], source: &str) -> Result<Found, String> {
    let entry = Contribution::read(record, source)?;
    entry.candidate(envs, source, std::slice::from_ref(&entry.comparator))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Contribution {
    subject: String,
    repo: String,
    commit: String,
    path: Option<String>,
    comparator: String,
    authors: Vec<String>,
    licence: String,
    toolchain: String,
    deps: Vec<(String, String)>,
    provenance: Value,
}

impl Contribution {
    fn read(record: &Value, source: &str) -> Result<Self, String> {
        let id = record["id"].as_str().unwrap_or_default();
        let version = record["version"].as_u64().unwrap_or(0);
        let src = &record["source"];
        let form = &record["formalization"];
        if record["status"].as_str() != Some("registered") {
            return Err(format!("{id} is not registered"));
        }
        if record["source_omitted"].as_bool() == Some(true) {
            return Err(format!("{id} has no source to fetch"));
        }
        let repo = src["repository"]
            .as_str()
            .and_then(github_repo)
            .ok_or_else(|| format!("{id} names no GitHub repository QED can fetch"))?;
        if let Some(u) = src["repository_url"].as_str()
            && !u.trim_end_matches('/').eq_ignore_ascii_case(&repo)
        {
            return Err(format!("{id} names two repositories: {repo} and {u}"));
        }
        let commit = src["commit"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let path = src["project_path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(|p| qed_verify::spec::project_path(p).map_err(|e| format!("{id}: {e}")))
            .transpose()?;
        let config = form["comparator_config_path"]
            .as_str()
            .ok_or_else(|| format!("{id} has no comparator configuration"))?;
        // The registry writes the configuration's path from the repository's root; a run reads it
        // from the project's directory.
        let config = match &path {
        Some(p) => config
            .strip_prefix(&format!("{p}/"))
            .ok_or_else(|| {
                format!(
                    "{id}: the comparator configuration {config} is outside the project's directory {p}"
                )
            })?
            .to_string(),
        None => config.to_string(),
    };
        let toolchain = form["lean_toolchain"].as_str().unwrap_or_default().trim();
        let deps: Vec<(String, String)> = form["project_dependencies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|d| {
                        Some((d["name"].as_str()?.into(), d["revision"].as_str()?.into()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // A repository without a licence QED can name is not ingested at all, as in the package
        // index adapter: QED shows statements and links source text only under a licence.
        let licence = ["detected_identifier", "declared_identifier"]
            .into_iter()
            .filter_map(|k| src["license"][k].as_str().map(str::trim))
            .find(|value| !value.is_empty() && !matches!(*value, "NONE" | "NOASSERTION"))
            .map(String::from)
            .ok_or_else(|| format!("{id}: the repository states no licence QED can name"))?;
        let authors: Vec<String> = record["authors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let mathlib = deps
            .iter()
            .find(|(n, _)| n == "mathlib")
            .map(|(_, r)| r.clone());
        // Internal provenance: what the registry says, as it says it. Never shown, never a verdict.
        let provenance = json!({
            "index": "palomar", "entry": id, "version": version,
            "repository": repo, "commit": commit, "path": path, "comparator": config,
            "licence": licence, "toolchain": toolchain, "mathlib": mathlib,
            "theorem_names": form["theorem_names"].as_array().map(|a| a.len()).unwrap_or(0),
            "registered_at": record["registered_at"],
            "index_says": {"trust": record["trust"]["level"], "review": record["review"]["outcome"]},
        });
        let f = project_candidate_at(
            source,
            &repo,
            &commit,
            path.as_deref(),
            std::slice::from_ref(&config),
            provenance,
        )
        .map_err(|e| format!("{id}: {e}"))?;
        Ok(Self {
            subject: f.external_id,
            repo,
            commit,
            path,
            comparator: config,
            authors,
            licence,
            toolchain: toolchain.into(),
            deps,
            provenance: f.provenance,
        })
    }

    fn candidate(
        &self,
        envs: &[EnvSummary],
        source: &str,
        comparators: &[String],
    ) -> Result<Found, String> {
        let mut f = project_candidate_at(
            source,
            &self.repo,
            &self.commit,
            self.path.as_deref(),
            comparators,
            self.provenance.clone(),
        )
        .map_err(|e| e.to_string())?;
        if !self.authors.is_empty() {
            f.credit = Some(json!({"authors": self.authors}));
        }
        f.licence = Some(self.licence.clone());
        f.cost_class = Some("L");
        match environments::choose(envs, &self.toolchain, &self.deps) {
            Ok(e) => f.environment = Some(e.id.clone()),
            Err(why) => f.skip = Some(why),
        }
        Ok(f)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct RegistryCursor {
    seen: BTreeMap<String, u64>,
    entries: BTreeMap<String, Contribution>,
    /// Versions whose records could not be read, oldest attempt first.
    retry: Vec<(String, u64)>,
    environments: String,
}

struct Listing {
    entries: Vec<Listed>,
    refused: Vec<(String, String)>,
    /// Present only for a complete, unrestricted refresh.
    ids: Option<BTreeSet<String>>,
}

impl Registry {
    async fn json(&self, url: &str, max: usize) -> anyhow::Result<Value> {
        let body = self
            .fetch
            .get(url, max)
            .await?
            .ok_or_else(|| anyhow::anyhow!("{url} is not there (HTTP 404)"))?;
        Ok(serde_json::from_slice(&body)?)
    }

    async fn record(&self, entry: &Listed) -> Result<Value, String> {
        let url = format!("{}/{}", self.base, entry.path);
        let record = self
            .json(&url, MAX_ENTRY)
            .await
            .map_err(|e| format!("its record could not be read: {e}"))?;
        if record["id"].as_str() != Some(entry.id.as_str())
            || record["version"].as_u64() != Some(entry.version)
        {
            return Err("its record names another entry or version".into());
        }
        Ok(record)
    }

    /// List new entries first, then fill any remaining budget with the oldest failed attempts.
    /// A 409 means the registry changed under a page cursor, so start the listing again once.
    async fn listing(
        &self,
        limit: Option<usize>,
        cursor: &RegistryCursor,
    ) -> anyhow::Result<Listing> {
        let pending: BTreeMap<_, _> = cursor
            .retry
            .iter()
            .enumerate()
            .map(|(i, (id, version))| ((id.as_str(), *version), i))
            .collect();
        let mut restarted = false;
        'again: loop {
            let mut entries = Vec::new();
            let mut refused = Vec::new();
            let mut retries = BTreeMap::new();
            let mut ids = (self.full && limit.is_none()).then(BTreeSet::new);
            let mut next: Option<String> = None;
            let mut pages = BTreeSet::new();
            loop {
                anyhow::ensure!(
                    pages.len() < MAX_PAGES,
                    "the registry listed more than {MAX_PAGES} pages"
                );
                let url = match &next {
                    None => format!("{}/api/v1/results", self.base),
                    Some(c) => format!("{}/api/v1/results?cursor={}", self.base, query_value(c)),
                };
                let page = match self.json(&url, MAX_PAGE).await {
                    Ok(p) => p,
                    Err(e)
                        if !restarted
                            && e.downcast_ref::<HttpStatus>()
                                .is_some_and(|s| s.status == 409) =>
                    {
                        restarted = true;
                        tracing::warn!("the registry changed while it was listed; listing again");
                        continue 'again;
                    }
                    Err(e) => return Err(e),
                };
                anyhow::ensure!(
                    page["schema_version"].as_u64() == Some(1),
                    "the listing has schema version {}, QED reads 1",
                    page["schema_version"]
                );
                let page_entries = page["entries"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("the listing has no entries array"))?;
                for e in page_entries {
                    if let (Some(ids), Some(id)) = (&mut ids, e["id"].as_str()) {
                        ids.insert(id.to_string());
                    }
                    match listed(e) {
                        Ok(l) => {
                            if let Some(priority) = pending.get(&(l.id.as_str(), l.version)) {
                                retries.insert(*priority, l);
                            } else if self.full || cursor.seen.get(&l.id) != Some(&l.version) {
                                entries.push(l);
                            }
                        }
                        Err(why) => {
                            refused.push((e["id"].as_str().unwrap_or("?").to_string(), why))
                        }
                    }
                }
                next = page["next"].as_str().map(String::from);
                if let Some(token) = &next {
                    anyhow::ensure!(
                        pages.insert(token.clone()),
                        "the listing repeated a page cursor"
                    );
                }
                if next.is_none() || limit.is_some_and(|l| entries.len() >= l) {
                    break;
                }
            }
            let count = limit.unwrap_or(usize::MAX);
            entries.truncate(count);
            entries.extend(retries.into_values().take(count - entries.len()));
            return Ok(Listing {
                entries,
                refused,
                ids,
            });
        }
    }
}

#[async_trait]
impl SourceAdapter for Registry {
    fn info(&self) -> SourceInfo {
        self.source.clone()
    }

    async fn discover(&self, cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery> {
        let mut cursor: RegistryCursor = if cursor.get("entries").is_some() {
            serde_json::from_value(cursor.clone())?
        } else {
            if cursor.get("subjects").is_some() {
                tracing::info!("rebuilding the ingest cursor from registry entry records");
            }
            // The old cursor stored only unions. It cannot say which entry owned a path.
            RegistryCursor::default()
        };
        let environments = qed_core::sha256_hex(&serde_json::to_vec(&self.environments)?);
        if cursor.environments != environments {
            cursor.seen.clear();
            cursor.environments = environments;
        }
        let Listing {
            entries,
            mut refused,
            ids,
        } = self.listing(limit, &cursor).await?;
        // Keep a representative for every touched subject, including those that lose all entries.
        let mut touched = BTreeMap::new();
        if let Some(ids) = ids {
            cursor.seen.retain(|id, _| ids.contains(id));
            cursor.retry.retain(|(id, _)| ids.contains(id));
            cursor.entries.retain(|id, contribution| {
                if ids.contains(id) {
                    true
                } else {
                    touched.insert(contribution.subject.clone(), contribution.clone());
                    false
                }
            });
        }
        for l in entries {
            cursor.retry.retain(|(id, _)| id != &l.id);
            let record = match self.record(&l).await {
                Ok(record) => record,
                Err(why) => {
                    // Keep the last usable contribution until we can read the new version.
                    refused.push((l.id.clone(), why));
                    cursor.retry.push((l.id, l.version));
                    continue;
                }
            };
            if let Some(old) = cursor.entries.remove(&l.id) {
                touched.insert(old.subject.clone(), old);
            }
            match Contribution::read(&record, &self.source.id) {
                Ok(contribution) => {
                    touched.insert(contribution.subject.clone(), contribution.clone());
                    cursor.entries.insert(l.id.clone(), contribution);
                }
                Err(why) => refused.push((l.id.clone(), why)),
            }
            cursor.seen.insert(l.id, l.version);
        }

        let mut by_subject: BTreeMap<&str, Vec<(&str, &Contribution)>> = BTreeMap::new();
        for (id, contribution) in &cursor.entries {
            if touched.contains_key(&contribution.subject) {
                by_subject
                    .entry(&contribution.subject)
                    .or_default()
                    .push((id, contribution));
            }
        }
        let mut candidates = Vec::new();
        for (id, previous) in touched {
            let entries = by_subject.remove(id.as_str()).unwrap_or_default();
            let representative = entries.first().map_or(&previous, |(_, entry)| *entry);
            let names: Vec<_> = entries.iter().map(|(name, _)| name).collect();
            let comparators: Vec<_> = entries
                .iter()
                .map(|(_, entry)| entry.comparator.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let authors: BTreeSet<_> = entries
                .iter()
                .flat_map(|(_, entry)| entry.authors.iter())
                .collect();
            let mut f = representative
                .candidate(&self.environments, &self.source.id, &comparators)
                .map_err(anyhow::Error::msg)?;
            f.provenance["entries"] = json!(names);
            f.credit = (!authors.is_empty()).then(|| json!({"authors": authors}));
            if entries.is_empty() {
                f.skip = Some("the source no longer lists a comparison for this project".into());
            }
            candidates.push(f);
        }
        Ok(Discovery {
            project: None,
            candidates,
            catalogue: vec![],
            cursor: serde_json::to_value(cursor)?,
            refused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fetch::RecordedFetch;
    use qed_verify::spec::Spec;

    fn data(p: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(p)
    }

    fn envs() -> Vec<EnvSummary> {
        EnvSummary::load(&data("environments-day-one.json")).unwrap()
    }

    /// A recorded entry record (tests/data/palomar/index.json names its URL).
    async fn record(id: &str, version: u64) -> Value {
        let f = RecordedFetch::open(&data("palomar")).unwrap();
        let body = f
            .get(&format!("{BASE}/entries/{id}-v{version}.json"), MAX_ENTRY)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn listing_entries_must_be_registry_ids() {
        let ok = json!({"id": "PALOMAR-2026-12-02-000010", "version": 1,
            "path": "entries/PALOMAR-2026-12-02-000010-v1.json"});
        assert_eq!(listed(&ok).unwrap().version, 1);
        for bad in [
            json!({"id": "PALOMAR-2026-12-02-000010", "version": 1, "path": "../x.json"}),
            json!({"id": "PALOMAR-2026-12-02-000010", "version": 2,
                "path": "entries/PALOMAR-2026-12-02-000010-v1.json"}),
            json!({"id": "X-2026-12-02-000010", "version": 1, "path": "entries/X-2026-12-02-000010-v1.json"}),
            json!({"id": "PALOMAR-2026-12-02-00001a", "version": 1,
                "path": "entries/PALOMAR-2026-12-02-00001a-v1.json"}),
        ] {
            assert!(listed(&bad).is_err(), "{bad}");
        }
        assert_eq!(query_value("ab+/=c"), "ab%2B%2F%3Dc");
    }

    /// An entry in a directory of its repository: the directory goes into the candidate, the
    /// configuration's path is taken from that directory, and the project is the directory's.
    #[tokio::test]
    async fn an_entry_in_a_directory_keeps_its_directory_and_configuration() {
        let r = record("PALOMAR-2026-11-30-000043", 1).await;
        let f = candidate_of(&r, &envs(), "formalizations").unwrap();
        let Spec::Project(p) = &f.spec else {
            panic!("{:?}", f.spec)
        };
        assert_eq!(p.path.as_deref(), Some("lean"));
        assert_eq!(p.comparators, vec!["comparatorFamily.json".to_string()]);
        assert_eq!(
            f.external_id,
            "https://github.com/Justus42/matmul-rank-n2m@34e45d2a0e24d2a855e5a5e1efa89273cc0d42a5:lean"
        );
        assert_eq!(
            f.project.as_ref().and_then(|p| p.key()),
            Some("github.com/justus42/matmul-rank-n2m//lean")
        );
        assert_eq!(f.licence.as_deref(), Some("Apache-2.0"));
        assert_eq!(f.cost_class, Some("L"));
        // v4.36.0 with Mathlib fc4f59e5: no environment QED has today.
        assert!(
            f.skip
                .as_deref()
                .is_some_and(|s| s.contains("v4.36.0 with Mathlib fc4f59e577fe")),
            "{:?}",
            f.skip
        );
        // The registry's own word stays internal and labelled as its own.
        assert_eq!(f.provenance["index_says"]["trust"], "high");
        assert_eq!(f.provenance["entry"], "PALOMAR-2026-11-30-000043");
    }

    /// Three day-one entries: one in a directory on the catalogue's Mathlib environment, one in a
    /// directory on v4.36.0 without Mathlib, and one from before records named a directory, which
    /// pins four packages the environment lacks (the run fetches and builds them).
    #[tokio::test]
    async fn day_one_entries_get_the_environments_qed_has() {
        for (id, env, path) in [
            (
                "PALOMAR-2026-09-20-000008",
                "v4.33.1-mathlib-0df444a3",
                Some("erdos-973"),
            ),
            (
                "PALOMAR-2026-11-29-000104",
                "v4.36.0-core",
                Some("conjectures/2611-13273-conj1-2/lean"),
            ),
            (
                "PALOMAR-2026-09-14-000007",
                "v4.33.1-mathlib-0df444a3",
                None,
            ),
        ] {
            let f = candidate_of(&record(id, 1).await, &envs(), "formalizations").unwrap();
            assert_eq!(f.skip, None, "{id}");
            assert_eq!(f.environment.as_deref(), Some(env), "{id}");
            let Spec::Project(p) = &f.spec else {
                panic!("{:?}", f.spec)
            };
            assert_eq!(p.path.as_deref(), path, "{id}");
            assert_eq!(p.comparators, vec!["comparator.json".to_string()], "{id}");
        }
    }

    #[tokio::test]
    async fn records_qed_cannot_use_are_refused_with_the_reason() {
        let good = record("PALOMAR-2026-11-30-000043", 1).await;
        let mut outside = good.clone();
        outside["formalization"]["comparator_config_path"] = json!("other/comparator.json");
        let mut no_licence = good.clone();
        no_licence["source"]["license"] = json!({});
        let mut two_repos = good.clone();
        two_repos["source"]["repository_url"] = json!("https://github.com/someone/else");
        let mut up = good.clone();
        up["source"]["project_path"] = json!("../x");
        let mut short = good.clone();
        short["source"]["commit"] = json!("main");
        for (r, why) in [
            (outside, "outside the project's directory"),
            (no_licence, "no licence"),
            (two_repos, "two repositories"),
            (up, "dot"),
            (short, "40 hex"),
        ] {
            let e = candidate_of(&r, &envs(), "formalizations").unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    /// The adapter over the first recorded listing page and its 25 records: every entry becomes a
    /// candidate with its comparator configuration, none of them in a day-one environment. A limited
    /// read resumes with the next unseen entry. Public fields name no registry.
    #[tokio::test]
    async fn a_dry_run_over_the_recorded_first_page() {
        let a = Registry {
            source: source(),
            fetch: Arc::new(RecordedFetch::open(&data("palomar")).unwrap()),
            base: BASE.into(),
            environments: envs(),
            full: false,
        };
        let d = a.discover(&json!({}), Some(25)).await.unwrap();
        // 25 entries, of which three pin one repository and commit with three configurations.
        assert_eq!(
            (d.candidates.len(), d.refused.len()),
            (23, 0),
            "{:?}",
            d.refused
        );
        assert!(d.candidates.iter().all(|c| c.skip.is_some()));
        let shared = d
            .candidates
            .iter()
            .find(|c| c.external_id.contains("formal-counterexamples"))
            .unwrap();
        let Spec::Project(p) = &shared.spec else {
            panic!("{:?}", shared.spec)
        };
        assert_eq!(
            p.comparators,
            vec![
                "comparator/ClawFreePrism.json",
                "comparator/KuToric.json",
                "comparator/VersionBParity.json"
            ]
        );
        assert_eq!(
            shared.provenance["entries"].as_array().map(|a| a.len()),
            Some(3)
        );
        let in_dir = d
            .candidates
            .iter()
            .filter(|c| matches!(&c.spec, Spec::Project(p) if p.path.is_some()))
            .count();
        assert_eq!(in_dir, 2);
        let first = a.discover(&json!({}), Some(1)).await.unwrap();
        let next = a.discover(&first.cursor, Some(1)).await.unwrap();
        assert_eq!(next.cursor["seen"].as_object().unwrap().len(), 2);
        assert_ne!(
            first.candidates[0].external_id,
            next.candidates[0].external_id
        );

        let mut previous = d.cursor.clone();
        previous["environments"] = json!("previous environments");
        let refreshed = a.discover(&previous, Some(1)).await.unwrap();
        assert_eq!(refreshed.cursor["seen"].as_object().unwrap().len(), 1);
        assert_eq!(refreshed.cursor["entries"], previous["entries"]);

        // A later run that sees one of the three entries anew keeps the other configurations.
        let mut cursor = d.cursor.clone();
        cursor["seen"]
            .as_object_mut()
            .unwrap()
            .remove("PALOMAR-2026-12-02-000002");
        let later = a.discover(&cursor, Some(1)).await.unwrap();
        assert_eq!(later.candidates.len(), 1);
        let Spec::Project(p) = &later.candidates[0].spec else {
            panic!("{:?}", later.candidates[0].spec)
        };
        assert_eq!(p.comparators.len(), 3, "{:?}", p.comparators);
        for c in &d.candidates {
            let public = format!(
                "{} {} {:?} {} {}",
                a.source.id,
                a.source.name,
                a.source.url,
                c.external_id,
                serde_json::to_string(&c.credit).unwrap()
            )
            .to_lowercase();
            assert!(!public.contains("palomar"), "{public}");
        }
        let report = crate::ingest::report::summary(&a.source.id, &d, false);
        assert!(report.contains("would store as skipped 23"), "{report}");
    }

    const A: &str = "PALOMAR-2026-12-02-000001";
    const B: &str = "PALOMAR-2026-12-02-000002";
    const C: &str = "PALOMAR-2026-12-02-000003";

    #[derive(Default)]
    struct RegistryFixture(std::sync::Mutex<BTreeMap<String, Value>>);

    impl RegistryFixture {
        fn listing(&self, entries: &[(&str, u64)]) {
            let entries: Vec<_> = entries
                .iter()
                .map(|(id, version)| {
                    json!({"id": id, "version": version, "path": format!("entries/{id}-v{version}.json")})
                })
                .collect();
            self.0.lock().unwrap().insert(
                "/api/v1/results".into(),
                json!({"schema_version": 1, "entries": entries}),
            );
        }

        fn entry(&self, id: &str, version: u64, repo: &str, config: &str, author: &str) {
            let commit = "a".repeat(40);
            let record = json!({
                "id": id, "version": version, "status": "registered",
                "source": {
                    "repository": repo, "commit": commit,
                    "license": {"detected_identifier": "MIT"}
                },
                "formalization": {
                    "lean_toolchain": "leanprover/lean4:v4.36.0",
                    "comparator_config_path": config
                },
                "authors": [{"name": author}],
            });
            self.0
                .lock()
                .unwrap()
                .insert(format!("/entries/{id}-v{version}.json"), record);
        }

        fn adapter(self: &Arc<Self>, full: bool) -> Registry {
            Registry {
                source: source(),
                fetch: self.clone(),
                base: BASE.into(),
                environments: envs(),
                full,
            }
        }
    }

    #[async_trait]
    impl Fetch for RegistryFixture {
        async fn get(&self, url: &str, _max: usize) -> anyhow::Result<Option<Vec<u8>>> {
            let key = url.strip_prefix(BASE).expect("registry origin");
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(key)
                .map(|v| v.to_string().into_bytes()))
        }
    }

    fn comparators(found: &Found) -> &[String] {
        let Spec::Project(spec) = &found.spec else {
            panic!("expected a project candidate")
        };
        &spec.comparators
    }

    #[tokio::test]
    async fn a_stale_record_does_not_starve_later_entries_and_can_be_retried() {
        let registry = Arc::new(RegistryFixture::default());
        registry.listing(&[(A, 1), (B, 1), (C, 1)]);
        // The first entry is missing, and the second URL returns the wrong version.
        registry.entry(B, 2, "o/second", "comparison.json", "B");
        let wrong = registry.0.lock().unwrap()[&format!("/entries/{B}-v2.json")].clone();
        registry
            .0
            .lock()
            .unwrap()
            .insert(format!("/entries/{B}-v1.json"), wrong);
        registry.entry(C, 1, "o/third", "comparison.json", "C");
        let adapter = registry.adapter(false);

        let first = adapter.discover(&json!({}), Some(1)).await.unwrap();
        assert_eq!(first.refused[0].0, A);
        let second = adapter.discover(&first.cursor, Some(1)).await.unwrap();
        assert_eq!(second.refused[0].0, B);
        let third = adapter.discover(&second.cursor, Some(1)).await.unwrap();
        assert_eq!(third.candidates[0].provenance["entries"], json!([C]));

        // A stays unavailable. A retry of it must yield to B, which has recovered.
        let retry = adapter.discover(&third.cursor, Some(1)).await.unwrap();
        assert_eq!(retry.refused[0].0, A);
        registry.entry(B, 1, "o/second", "comparison.json", "B");
        let recovered = adapter.discover(&retry.cursor, Some(1)).await.unwrap();
        assert_eq!(recovered.candidates[0].provenance["entries"], json!([B]));
    }

    #[tokio::test]
    async fn a_corrected_entry_replaces_only_its_own_comparator_and_credit() {
        let registry = Arc::new(RegistryFixture::default());
        registry.listing(&[(A, 1), (B, 1)]);
        registry.entry(A, 1, "o/shared", "old.json", "Old");
        registry.entry(B, 1, "o/shared", "other.json", "Other");
        let adapter = registry.adapter(false);
        let before = adapter.discover(&json!({}), None).await.unwrap();
        assert_eq!(
            comparators(&before.candidates[0]),
            ["old.json", "other.json"]
        );

        registry.listing(&[(A, 2), (B, 1)]);
        registry.entry(A, 2, "o/shared", "fixed.json", "Fixed");
        let after = adapter.discover(&before.cursor, Some(1)).await.unwrap();
        assert_eq!(after.candidates.len(), 1);
        assert_eq!(
            comparators(&after.candidates[0]),
            ["fixed.json", "other.json"]
        );
        assert_eq!(
            after.candidates[0].credit,
            Some(json!({"authors": ["Fixed", "Other"]}))
        );

        registry.listing(&[(A, 3), (B, 1)]);
        registry.entry(A, 3, "o/shared", "fixed.json", "Fixed");
        registry
            .0
            .lock()
            .unwrap()
            .get_mut(&format!("/entries/{A}-v3.json"))
            .unwrap()["status"] = json!("withdrawn");
        let withdrawn = adapter.discover(&after.cursor, Some(1)).await.unwrap();
        assert_eq!(comparators(&withdrawn.candidates[0]), ["other.json"]);
        assert_eq!(withdrawn.candidates[0].provenance["entries"], json!([B]));
    }

    #[tokio::test]
    async fn a_full_scan_reassigns_a_moved_entry_and_retires_a_removed_subject() {
        let registry = Arc::new(RegistryFixture::default());
        registry.listing(&[(A, 1), (B, 1), (C, 1)]);
        registry.entry(A, 1, "o/shared", "moving.json", "A");
        registry.entry(B, 1, "o/shared", "staying.json", "B");
        registry.entry(C, 1, "o/removed", "removed.json", "C");
        let before = registry
            .adapter(false)
            .discover(&json!({}), None)
            .await
            .unwrap();

        registry.listing(&[(A, 2), (B, 1)]);
        registry.entry(A, 2, "o/new", "moved.json", "A");
        let full = registry.adapter(true);
        let partial = full.discover(&before.cursor, Some(1)).await.unwrap();
        assert!(
            !partial
                .candidates
                .iter()
                .any(|f| f.external_id.contains("/removed@"))
        );

        let after = full.discover(&before.cursor, None).await.unwrap();
        let find = |name: &str| {
            after
                .candidates
                .iter()
                .find(|f| f.external_id.contains(name))
                .unwrap()
        };
        assert_eq!(comparators(find("/shared@")), ["staying.json"]);
        assert_eq!(comparators(find("/new@")), ["moved.json"]);
        let removed = find("/removed@");
        assert!(removed.skip.is_some());
        assert!(comparators(removed).is_empty());
        assert_eq!(removed.provenance["entries"], json!([]));
    }

    /// The API answers 409 when the registry changed under a cursor: the listing starts again.
    #[tokio::test]
    async fn a_changed_registry_is_listed_again() {
        struct Changing {
            calls: std::sync::Mutex<u32>,
        }
        #[async_trait]
        impl Fetch for Changing {
            async fn get(&self, url: &str, _max: usize) -> anyhow::Result<Option<Vec<u8>>> {
                let mut n = self.calls.lock().unwrap();
                *n += 1;
                let page = |entries: Value, next: Value| {
                    Ok(Some(
                        json!({"schema_version": 1, "entries": entries, "next": next})
                            .to_string()
                            .into_bytes(),
                    ))
                };
                let e = |i: u32| {
                    json!({"id": format!("PALOMAR-2026-12-02-00000{i}"), "version": 1,
                        "path": format!("entries/PALOMAR-2026-12-02-00000{i}-v1.json")})
                };
                match (*n, url.contains("cursor=")) {
                    (1, false) => page(json!([e(1)]), json!("c1")),
                    (2, true) => Err(HttpStatus {
                        url: url.into(),
                        status: 409,
                    }
                    .into()),
                    (3, false) => page(json!([e(2), e(1)]), Value::Null),
                    _ => anyhow::bail!("unexpected request {n}: {url}"),
                }
            }
        }
        let a = Registry {
            source: source(),
            fetch: Arc::new(Changing {
                calls: std::sync::Mutex::new(0),
            }),
            base: BASE.into(),
            environments: vec![],
            full: false,
        };
        let listing = a.listing(None, &RegistryCursor::default()).await.unwrap();
        assert!(listing.refused.is_empty());
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["PALOMAR-2026-12-02-000002", "PALOMAR-2026-12-02-000001"]
        );
    }
}
