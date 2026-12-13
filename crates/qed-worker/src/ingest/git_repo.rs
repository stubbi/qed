//! A git repository at a commit, as a project candidate: what a submission is, and what each
//! project the operator declares in `QED_PROJECTS` is.

use qed_verify::spec::{ProjectSpec, Spec};
use serde_json::Value;

use super::{Found, ProjectInfo};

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
/// directory). The directory is part of the candidate's identity and its project's (ADR 0009).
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
    let mut f = Found::new(
        external_id.clone(),
        Spec::Project(ProjectSpec {
            source: source.into(),
            external_id,
            repo: repo.into(),
            commit: commit.into(),
            path,
            comparators: comparators.to_vec(),
        }),
        provenance,
    );
    f.project = Some(project);
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
