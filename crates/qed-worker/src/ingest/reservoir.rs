//! The Reservoir package index (`leanprover/reservoir-index`), read from a clone.
//!
//! Each `<owner>/<name>/` holds `metadata.json` (licence, sources), `versions.json` (revision,
//! toolchain, dependency revisions) and `builds.json` (whether the index's own test build of a
//! revision succeeded). Small files of the form `{"alias": …}` record renames and are skipped.
//! Every version whose package has a licence and whose revision built at least once becomes a
//! project candidate at that revision. The theorems a run lists come from the export, not from the
//! package description.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::git_repo::project_candidate;
use super::{Discovery, Found, SourceAdapter, SourceInfo};

pub struct Reservoir {
    pub source: SourceInfo,
    /// A clone of the index (the worker pulls it daily).
    pub index: PathBuf,
}

fn read_json(p: &Path) -> Option<Value> {
    let md = std::fs::symlink_metadata(p).ok()?;
    if !md.file_type().is_file() || md.len() > 8 << 20 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// The candidates of one package directory.
pub fn package_versions(dir: &Path, source: &str) -> Vec<Found> {
    let Some(meta) = read_json(&dir.join("metadata.json")) else {
        return vec![];
    };
    let Some(licence) = meta["license"].as_str().map(String::from) else {
        return vec![];
    };
    let Some(repo) = meta["sources"]
        .as_array()
        .and_then(|s| s.iter().find_map(|x| x["repoUrl"].as_str()))
        .map(String::from)
    else {
        return vec![];
    };
    let builds = read_json(&dir.join("builds.json"));
    let built: std::collections::BTreeSet<String> = builds
        .as_ref()
        .and_then(|b| b["data"].as_array())
        .map(|a| {
            a.iter()
                .filter(|b| b["built"] == json!(true))
                .filter_map(|b| b["revision"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let versions = read_json(&dir.join("versions.json"));
    let mut out = Vec::new();
    for v in versions
        .as_ref()
        .and_then(|v| v["data"].as_array())
        .into_iter()
        .flatten()
    {
        let Some(rev) = v["revision"].as_str() else {
            continue;
        };
        let toolchain = v["toolchain"].as_str().unwrap_or_default();
        let mathlib = v["dependencies"]
            .as_array()
            .and_then(|d| d.iter().find(|d| d["name"] == json!("mathlib")))
            .and_then(|d| d["rev"].as_str())
            .map(String::from);
        let prov = json!({"repository": repo, "commit": rev, "licence": licence, "package": meta["fullName"],
            "version": v["version"], "tag": v["tag"], "toolchain": toolchain, "mathlib": mathlib,
            "index_built": built.contains(rev), "stars": meta["stars"]});
        let Ok(mut f) = project_candidate(source, &repo, rev, prov) else {
            continue;
        };
        if !built.contains(rev) {
            f.skip = Some("the package index never built this revision".into());
        } else if !toolchain.starts_with("leanprover/lean4:v") {
            f.skip = Some(format!(
                "the toolchain {toolchain:?} is not a pinned release"
            ));
        }
        out.push(f);
    }
    out
}

#[async_trait]
impl SourceAdapter for Reservoir {
    fn info(&self) -> SourceInfo {
        self.source.clone()
    }

    async fn discover(&self, _cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery> {
        let mut dirs = Vec::new();
        for owner in std::fs::read_dir(&self.index)? {
            let owner = owner?;
            if !owner.file_type()?.is_dir() || owner.file_name().to_string_lossy().starts_with('.')
            {
                continue;
            }
            for pkg in std::fs::read_dir(owner.path())? {
                let pkg = pkg?;
                if pkg.file_type()?.is_dir() {
                    dirs.push(pkg.path());
                }
            }
        }
        dirs.sort();
        let mut candidates = Vec::new();
        for d in dirs {
            candidates.extend(package_versions(&d, &self.source.id));
            if candidates.len() >= limit.unwrap_or(usize::MAX) {
                candidates.truncate(limit.unwrap_or(usize::MAX));
                break;
            }
        }
        let n = candidates.len();
        Ok(Discovery {
            project: None,
            candidates,
            catalogue: vec![],
            cursor: json!({"versions": n}),
            refused: vec![],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_become_candidates_and_unbuilt_ones_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        std::fs::write(
            p.join("metadata.json"),
            r#"{"fullName":"o/p","license":"MIT","stars":3,
            "sources":[{"repoUrl":"https://github.com/o/p"}]}"#,
        )
        .unwrap();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        std::fs::write(p.join("versions.json"), format!(r#"{{"data":[{{"revision":"{a}","toolchain":"leanprover/lean4:v4.36.0","dependencies":[{{"name":"mathlib","rev":"m1"}}]}},{{"revision":"{b}","toolchain":"leanprover/lean4:v4.35.0","dependencies":[]}}]}}"#)).unwrap();
        std::fs::write(p.join("builds.json"), format!(r#"{{"data":[{{"built":true,"revision":"{a}"}},{{"built":false,"revision":"{b}"}}]}}"#)).unwrap();
        let v = package_versions(p, "packages");
        assert_eq!(v.len(), 2);
        assert!(v[0].skip.is_none());
        assert_eq!(v[0].provenance["mathlib"], json!("m1"));
        assert!(v[1].skip.is_some());
    }

    #[test]
    fn a_package_without_a_licence_gives_nothing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("metadata.json"),
            r#"{"license":null,"sources":[{"repoUrl":"https://github.com/o/p"}]}"#,
        )
        .unwrap();
        assert!(package_versions(d.path(), "packages").is_empty());
    }
}
