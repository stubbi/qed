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
                .filter_map(|d| Some((d["name"].as_str()?.into(), d["revision"].as_str()?.into())))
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
    let authors: Vec<&str> = record["authors"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect())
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
    let mut f = project_candidate_at(
        source,
        &repo,
        &commit,
        path.as_deref(),
        std::slice::from_ref(&config),
        provenance,
    )
    .map_err(|e| format!("{id}: {e}"))?;
    if !authors.is_empty() {
        f.credit = Some(json!({"authors": authors}));
    }
    f.licence = Some(licence);
    f.cost_class = Some("L");
    match environments::choose(envs, toolchain, &deps) {
        Ok(e) => f.environment = Some(e.id.clone()),
        Err(why) => f.skip = Some(why),
    }
    Ok(f)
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

    /// Every entry the listing holds, newest first, up to `limit`. The API answers 409 when the
    /// registry changed under a cursor; the listing then starts again, once.
    async fn listing(
        &self,
        limit: Option<usize>,
        seen: &BTreeMap<String, u64>,
    ) -> anyhow::Result<(Vec<Listed>, Vec<(String, String)>)> {
        let mut restarted = false;
        'again: loop {
            let mut out = Vec::new();
            let mut refused = Vec::new();
            let mut next: Option<String> = None;
            let mut pages = BTreeSet::new();
            loop {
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
                let entries = page["entries"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("the listing has no entries array"))?;
                for e in entries {
                    match listed(e) {
                        Ok(l) if !self.full && seen.get(&l.id) == Some(&l.version) => {}
                        Ok(l) => out.push(l),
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
                if next.is_none() || limit.is_some_and(|l| out.len() >= l) {
                    break;
                }
            }
            if let Some(l) = limit {
                out.truncate(l);
            }
            return Ok((out, refused));
        }
    }
}

#[async_trait]
impl SourceAdapter for Registry {
    fn info(&self) -> SourceInfo {
        self.source.clone()
    }

    async fn discover(&self, cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery> {
        let environments = qed_core::sha256_hex(&serde_json::to_vec(&self.environments)?);
        let changed = cursor["environments"]
            .as_str()
            .is_some_and(|v| v != environments);
        let mut seen: BTreeMap<String, u64> = match cursor.get("seen") {
            Some(stored) if !changed => serde_json::from_value(stored.clone())?,
            _ => BTreeMap::new(),
        };
        // The checkout and its configurations are pinned by commit. Refreshing
        // environments or retrying a partial listing must retain earlier comparisons.
        let mut subjects: BTreeMap<String, Subject> = match cursor.get("subjects") {
            Some(stored) => serde_json::from_value(stored.clone())?,
            None => BTreeMap::new(),
        };
        let (entries, mut refused) = self.listing(limit, &seen).await?;
        // Entries that pin one repository, commit and directory are one candidate: one run builds
        // the project and compares every entry's configuration. What earlier runs saw of a subject
        // is in the cursor, so a new entry adds its configuration instead of replacing the others.
        let mut touched: BTreeMap<String, Found> = BTreeMap::new();
        for l in &entries {
            let url = format!("{}/{}", self.base, l.path);
            let record = match self.json(&url, MAX_ENTRY).await {
                Ok(r) => r,
                Err(e) => {
                    // Not marked as seen: the next run reads it again.
                    refused.push((l.id.clone(), format!("its record could not be read: {e}")));
                    continue;
                }
            };
            if record["id"].as_str() != Some(l.id.as_str())
                || record["version"].as_u64() != Some(l.version)
            {
                refused.push((
                    l.id.clone(),
                    "its record names another entry or version".into(),
                ));
                continue;
            }
            match candidate_of(&record, &self.environments, &self.source.id) {
                Ok(f) => {
                    subjects
                        .entry(f.external_id.clone())
                        .or_default()
                        .add(&l.id, &f);
                    touched.insert(f.external_id.clone(), f);
                }
                Err(why) => refused.push((l.id.clone(), why)),
            }
            seen.insert(l.id.clone(), l.version);
        }
        let mut candidates = Vec::new();
        for (id, mut f) in touched {
            if let Some(known) = subjects.get(&id) {
                known.apply(&mut f);
            }
            candidates.push(f);
        }
        Ok(Discovery {
            project: None,
            candidates,
            catalogue: vec![],
            cursor: json!({"seen": seen, "subjects": subjects, "environments": environments}),
            refused,
        })
    }
}

/// What the entries of one subject (repository, commit, directory) say together.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Subject {
    entries: Vec<String>,
    comparators: Vec<String>,
    authors: Vec<String>,
}

impl Subject {
    fn add(&mut self, entry: &str, f: &Found) {
        let union = |v: &mut Vec<String>, more: Vec<String>| {
            v.extend(more);
            v.sort();
            v.dedup();
        };
        union(&mut self.entries, vec![entry.to_string()]);
        if let qed_verify::spec::Spec::Project(p) = &f.spec {
            union(&mut self.comparators, p.comparators.clone());
        }
        let authors: Vec<String> = f
            .credit
            .as_ref()
            .and_then(|c| c["authors"].as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        union(&mut self.authors, authors);
    }

    fn apply(&self, f: &mut Found) {
        if let qed_verify::spec::Spec::Project(p) = &mut f.spec {
            p.comparators = self.comparators.clone();
        }
        if !self.authors.is_empty() {
            f.credit = Some(json!({"authors": self.authors}));
        }
        f.provenance["entries"] = json!(self.entries);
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
        assert_eq!(
            refreshed.cursor["subjects"][&shared.external_id],
            previous["subjects"][&shared.external_id]
        );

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
        let (listed, refused) = a.listing(None, &BTreeMap::new()).await.unwrap();
        assert!(refused.is_empty());
        assert_eq!(
            listed.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
            vec!["PALOMAR-2026-12-02-000002", "PALOMAR-2026-12-02-000001"]
        );
    }
}
