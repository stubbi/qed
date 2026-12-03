//! A git repository at a commit, as a project candidate: what a submission is, what each release
//! tag of a library is (Mathlib, Physlib, CSLib), and what each version of an indexed package is.

use async_trait::async_trait;
use qed_verify::spec::{ProjectSpec, Spec};
use serde_json::{Value, json};

use super::{Discovery, Found, ProjectInfo, SourceAdapter, SourceInfo};

/// A project candidate for `repo` (an https URL) at `commit`.
pub fn project_candidate(
    source: &str,
    repo: &str,
    commit: &str,
    provenance: Value,
) -> anyhow::Result<Found> {
    project_candidate_at(source, repo, commit, None, &[], provenance)
}

/// A project candidate for the Lake project in directory `path` of `repo` at `commit` (the root
/// when `None`), running the comparator configurations `comparators` (paths inside that
/// directory). The directory is part of the candidate's identity and its project's (ADR 0006).
pub fn project_candidate_at(
    source: &str,
    repo: &str,
    commit: &str,
    path: Option<&str>,
    comparators: &[String],
    provenance: Value,
) -> anyhow::Result<Found> {
    anyhow::ensure!(
        repo.starts_with("https://") && !repo.contains(char::is_whitespace),
        "a repository is an https URL; got {repo:?}"
    );
    let path = path.map(qed_verify::spec::project_path).transpose()?;
    let project = ProjectInfo::repository_at(repo, path.as_deref())?;
    candidate(source, repo, commit, path, comparators, provenance, project)
}

/// A project candidate for a repository on this machine, for local runs: the operator chose the
/// path, and the fetch step mounts it read-only.
pub fn local_project_candidate(
    source: &str,
    repo: &std::path::Path,
    commit: &str,
    provenance: Value,
) -> anyhow::Result<Found> {
    local_project_candidate_at(source, repo, commit, None, &[], provenance)
}

/// [`local_project_candidate`] for the Lake project in directory `path` of the repository.
pub fn local_project_candidate_at(
    source: &str,
    repo: &std::path::Path,
    commit: &str,
    path: Option<&str>,
    comparators: &[String],
    provenance: Value,
) -> anyhow::Result<Found> {
    anyhow::ensure!(
        repo.is_absolute(),
        "a local repository is an absolute path; got {}",
        repo.display()
    );
    let repo = repo
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("the path is not UTF-8"))?;
    anyhow::ensure!(
        !repo.contains(char::is_whitespace),
        "the path has white space: {repo:?}"
    );
    let path = path.map(qed_verify::spec::project_path).transpose()?;
    let project = ProjectInfo::local_at(std::path::Path::new(repo), path.as_deref())?;
    candidate(source, repo, commit, path, comparators, provenance, project)
}

fn candidate(
    source: &str,
    repo: &str,
    commit: &str,
    path: Option<String>,
    comparators: &[String],
    provenance: Value,
    project: ProjectInfo,
) -> anyhow::Result<Found> {
    anyhow::ensure!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "a commit is 40 hex digits; got {commit:?}"
    );
    for c in comparators {
        qed_verify::spec::config_path(c)?;
    }
    let external_id = match &path {
        Some(dir) => format!("{repo}@{commit}:{dir}"),
        None => format!("{repo}@{commit}"),
    };
    Ok(Found {
        external_id: external_id.clone(),
        spec: Spec::Project(ProjectSpec {
            source: source.into(),
            external_id,
            repo: repo.into(),
            commit: commit.into(),
            path,
            comparators: comparators.to_vec(),
        }),
        environment: None,
        provenance,
        skip: None,
        project: Some(project),
    })
}

/// Release tags of one repository, listed with `git ls-remote --tags` (no checkout, no code run).
pub struct ReleaseTags {
    pub source: SourceInfo,
    pub project: ProjectInfo,
    pub repo: String,
    /// Tags to take: those starting with this prefix (`v4.`), release candidates left out.
    pub tag_prefix: String,
    /// Module roots that are not part of the library (`MathlibTest`); recorded for the run.
    pub exclude_roots: Vec<String>,
}

/// Parse `git ls-remote --tags` output into (tag, commit), peeled tags preferred.
pub fn parse_ls_remote(out: &str) -> Vec<(String, String)> {
    let mut tags: std::collections::BTreeMap<String, String> = Default::default();
    for line in out.lines() {
        let Some((sha, r)) = line.split_once('\t') else {
            continue;
        };
        let Some(tag) = r.strip_prefix("refs/tags/") else {
            continue;
        };
        match tag.strip_suffix("^{}") {
            Some(t) => {
                tags.insert(t.to_string(), sha.to_string());
            }
            None => {
                tags.entry(tag.to_string())
                    .or_insert_with(|| sha.to_string());
            }
        }
    }
    tags.into_iter().collect()
}

#[async_trait]
impl SourceAdapter for ReleaseTags {
    fn info(&self) -> SourceInfo {
        self.source.clone()
    }

    async fn discover(&self, cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery> {
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            tokio::process::Command::new("git")
                .args([
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "protocol.https.allow=always",
                    "ls-remote",
                    "--tags",
                    &self.repo,
                ])
                .env("GIT_TERMINAL_PROMPT", "0")
                .output(),
        )
        .await??;
        anyhow::ensure!(
            out.status.success(),
            "git ls-remote {} failed: {}",
            self.repo,
            String::from_utf8_lossy(&out.stderr)
        );
        let seen: Vec<String> = cursor["tags"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let mut found = Vec::new();
        let mut all = seen.clone();
        for (tag, commit) in parse_ls_remote(&String::from_utf8_lossy(&out.stdout)) {
            if !tag.starts_with(&self.tag_prefix) || tag.contains("-rc") || seen.contains(&tag) {
                continue;
            }
            if found.len() >= limit.unwrap_or(usize::MAX) {
                break;
            }
            let prov = json!({"repository": self.repo, "tag": tag, "commit": commit, "licence": self.source.licence,
                "exclude_roots": self.exclude_roots});
            let mut f = project_candidate(&self.source.id, &self.repo, &commit, prov)?;
            f.project = Some(self.project.clone());
            found.push(f);
            all.push(tag);
        }
        Ok(Discovery {
            project: Some(self.project.clone()),
            candidates: found,
            catalogue: vec![],
            cursor: json!({"tags": all}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peeled_tags_win() {
        let out = "aaa\trefs/tags/v4.36.0\nbbb\trefs/tags/v4.36.0^{}\nccc\trefs/tags/v4.35.0\n";
        assert_eq!(
            parse_ls_remote(out),
            vec![
                ("v4.35.0".into(), "ccc".into()),
                ("v4.36.0".into(), "bbb".into())
            ]
        );
    }

    #[test]
    fn a_repository_candidate_names_the_repositorys_own_project() {
        let f = project_candidate(
            "s",
            "https://github.com/Owner/Carleson.git",
            &"a".repeat(40),
            json!({}),
        )
        .unwrap();
        let Some(ProjectInfo::Repository { repo, .. }) = f.project else {
            panic!("{:?}", f.project)
        };
        assert_eq!(
            (repo.key(), repo.slug()),
            ("github.com/owner/carleson", "owner.carleson")
        );
        let local = local_project_candidate(
            "s",
            std::path::Path::new("/home/x/demo"),
            &"a".repeat(40),
            json!({}),
        )
        .unwrap();
        assert_eq!(local.project.unwrap().key(), Some("file:/home/x/demo"));
    }

    #[test]
    fn a_directory_is_part_of_the_candidate_and_its_project() {
        let c = "a".repeat(40);
        let root = project_candidate("s", "https://github.com/o/r", &c, json!({})).unwrap();
        let eth = project_candidate_at(
            "s",
            "https://github.com/o/r",
            &c,
            Some("projects/eth"),
            &["comparator.json".to_string()],
            json!({}),
        )
        .unwrap();
        assert_eq!(root.external_id, format!("https://github.com/o/r@{c}"));
        assert_eq!(
            eth.external_id,
            format!("https://github.com/o/r@{c}:projects/eth")
        );
        let Spec::Project(p) = &eth.spec else {
            panic!("{:?}", eth.spec)
        };
        assert_eq!(p.external_id, eth.external_id);
        assert_eq!(p.path.as_deref(), Some("projects/eth"));
        assert_eq!(p.comparators, vec!["comparator.json".to_string()]);
        assert_eq!(
            eth.project.as_ref().and_then(|p| p.key()),
            Some("github.com/o/r//projects/eth")
        );
        assert_ne!(root.project, eth.project);
        for bad in ["../x", "/etc", "a/.git", ""] {
            assert!(
                project_candidate_at("s", "https://github.com/o/r", &c, Some(bad), &[], json!({}))
                    .is_err(),
                "{bad}"
            );
        }
        assert!(
            project_candidate_at(
                "s",
                "https://github.com/o/r",
                &c,
                None,
                &["../comparator.json".to_string()],
                json!({})
            )
            .is_err()
        );
    }

    #[test]
    fn candidates_take_only_https_and_full_commits() {
        assert!(
            project_candidate("s", "https://github.com/o/r", &"a".repeat(40), json!({})).is_ok()
        );
        assert!(project_candidate("s", "file:///etc", &"a".repeat(40), json!({})).is_err());
        assert!(project_candidate("s", "https://github.com/o/r", "main", json!({})).is_err());
    }
}
