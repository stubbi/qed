//! Repositories QED verifies at pinned commits, declared in configuration (`QED_PROJECTS`), so
//! that what production checks is written in git. At start the worker stores each one as a
//! candidate of the source `repositories` and queues a run for those that are new or changed;
//! storing is idempotent, so a restart queues nothing twice.
//!
//! One project per line: `<https repository URL> <commit> <environment> [<cost class>] [path=...]
//! [licence=...] [name=...]`. Blank lines and lines starting with `#` are skipped.
//!
//! `name=Mathlib` lists the repository under the registered project `mathlib`, shown as `Mathlib`
//! (ADR 0004, decision 3). Without it the repository gets its own project (`owner.repo`). A
//! repository that already has a project keeps it, so the name must come with its first line.

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::app::App;
use crate::ingest::{self, Discovery, Found, ProjectInfo, SourceAdapter, SourceInfo};

/// One declared project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub repo: String,
    pub commit: String,
    pub environment: String,
    pub cost_class: &'static str,
    pub path: Option<String>,
    pub licence: Option<String>,
    /// The registered project's name as shown; its slug is the name in lower case.
    pub name: Option<String>,
}

/// Read `QED_PROJECTS`. A malformed line is an error: a typo must not silently drop a project.
pub fn parse(text: &str) -> anyhow::Result<Vec<Declared>> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        anyhow::ensure!(
            (3..=7).contains(&parts.len()),
            "QED_PROJECTS line {}: expected `<repository> <commit> <environment> [<cost class>] [path=...] [licence=...] [name=...]`",
            i + 1
        );
        anyhow::ensure!(
            parts[1].len() == 40 && parts[1].bytes().all(|b| b.is_ascii_hexdigit()),
            "QED_PROJECTS line {}: the commit must be a full 40-character SHA-1",
            i + 1
        );
        let mut rest = &parts[3..];
        let cost = if rest.first().is_some_and(|part| !part.contains('=')) {
            let cost = rest[0];
            rest = &rest[1..];
            cost
        } else {
            "M"
        };
        let cost_class = match cost {
            "S" => "S",
            "M" => "M",
            "L" => "L",
            "XL" => "XL",
            other => anyhow::bail!("QED_PROJECTS line {}: unknown cost class {other:?}", i + 1),
        };
        let mut path = None;
        let mut licence = None;
        let mut registered = None;
        for option in rest {
            let (name, value) = option.split_once('=').ok_or_else(|| {
                anyhow::anyhow!("QED_PROJECTS line {}: expected a named option", i + 1)
            })?;
            match name {
                "path" if path.is_none() => path = Some(qed_verify::spec::project_path(value)?),
                "licence"
                    if licence.is_none()
                        && !value.is_empty()
                        && value.len() <= 64
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)) =>
                {
                    licence = Some(value.to_owned())
                }
                "name" if registered.is_none() => {
                    ProjectInfo::registered(&value.to_ascii_lowercase(), value, None)
                        .map_err(|e| anyhow::anyhow!("QED_PROJECTS line {}: {e}", i + 1))?;
                    registered = Some(value.to_owned())
                }
                _ => anyhow::bail!(
                    "QED_PROJECTS line {}: invalid or repeated option {name:?}",
                    i + 1
                ),
            }
        }
        anyhow::ensure!(
            registered.is_none() || path.is_none(),
            "QED_PROJECTS line {}: name= registers a whole repository; it cannot have a path=",
            i + 1
        );
        out.push(Declared {
            repo: parts[0].to_string(),
            commit: parts[1].to_ascii_lowercase(),
            environment: parts[2].to_string(),
            cost_class,
            path,
            licence,
            name: registered,
        });
    }
    Ok(out)
}

/// The source `repositories` with the candidates of the declared projects.
pub struct Repositories(Vec<Found>);

impl Repositories {
    /// One candidate per declared project, each in its repository's own project or, with
    /// `name=`, in the project registered under that name.
    pub fn new(projects: &[Declared]) -> anyhow::Result<Repositories> {
        let mut found = Vec::new();
        for p in projects {
            let provenance = json!({"repository": p.repo, "commit": p.commit, "declared": true, "licence":p.licence});
            let mut f = ingest::git_repo::project_candidate_at(
                "repositories",
                &p.repo,
                &p.commit,
                p.path.as_deref(),
                &[],
                provenance,
            )?;
            if let Some(name) = &p.name {
                f.project = Some(ProjectInfo::registered(
                    &name.to_ascii_lowercase(),
                    name,
                    Some(&p.repo),
                )?);
            }
            f.licence = p.licence.clone();
            f.environment = Some(p.environment.clone());
            f.cost_class = Some(p.cost_class);
            found.push(f);
        }
        Ok(Repositories(found))
    }
}

#[async_trait]
impl SourceAdapter for Repositories {
    fn info(&self) -> SourceInfo {
        SourceInfo {
            id: "repositories".into(),
            name: "Repositories".into(),
            kind: "repository".into(),
            url: None,
            licence: None,
        }
    }
    async fn discover(&self, _: &Value, _: Option<usize>) -> anyhow::Result<Discovery> {
        Ok(Discovery {
            project: None,
            candidates: self.0.clone(),
            cursor: json!({}),
        })
    }
}

/// Store the declared projects and queue runs for the new or changed ones. Returns how many runs
/// were queued.
pub async fn enqueue(app: &App, projects: &[Declared]) -> anyhow::Result<usize> {
    if projects.is_empty() {
        return Ok(0);
    }
    let adapter = Repositories::new(projects)?;
    let cursor = qed_core::db::registry::cursor(&app.pool, "repositories").await?;
    let d = adapter.discover(&cursor, None).await?;
    ingest::store_and_enqueue(&app.pool, &adapter, &cursor, &d).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_projects_are_read_strictly() {
        let text = "# Batteries at Lean v4.36.0\nhttps://github.com/leanprover-community/batteries b4b25a3886a16daacaf6615c2eea7170a6e8f458 v4.36.0-core L\n\nhttps://github.com/stubbi/qed-examples 2780df6f72170ef028b5887e067034f0bc9409ef v4.36.0-core\n";
        let p = parse(text).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].cost_class, "L");
        assert_eq!(p[1].cost_class, "M");
        assert_eq!(p[1].environment, "v4.36.0-core");
        assert!(
            parse("https://github.com/a/b main v4.36.0-core").is_err(),
            "a branch is not a commit"
        );
        assert!(parse("https://github.com/a/b").is_err());
        assert!(
            parse(
                "https://github.com/a/b b4b25a3886a16daacaf6615c2eea7170a6e8f458 v4.36.0-core XXL"
            )
            .is_err()
        );
    }

    #[test]
    fn declared_package_subdirectory_and_licence_are_exact() {
        let base = "https://github.com/stubbi/qed-examples 5590527ece326b8ad83b75fe76768a0252543bcc v4.33.1-core";
        let p = parse(&format!("{base} S path=registry-base licence=MIT")).unwrap();
        assert_eq!(p[0].cost_class, "S");
        assert_eq!(p[0].path.as_deref(), Some("registry-base"));
        assert_eq!(p[0].licence.as_deref(), Some("MIT"));
        let p = parse(&format!("{base} licence=MIT path=registry-base")).unwrap();
        assert_eq!(p[0].cost_class, "M");
        for invalid in [
            "path=../outside",
            "path=a path=b",
            "licence=MIT licence=BSD-2-Clause",
            "unknown=value",
        ] {
            assert!(parse(&format!("{base} {invalid}")).is_err());
        }
    }

    #[test]
    fn a_declared_name_follows_the_registered_project_rules() {
        let base = "https://github.com/leanprover-community/mathlib4 5590527ece326b8ad83b75fe76768a0252543bcc v4.33.1-core";
        let p = parse(&format!("{base} XL licence=Apache-2.0 name=Mathlib")).unwrap();
        assert_eq!(p[0].name.as_deref(), Some("Mathlib"));
        assert_eq!(p[0].cost_class, "XL");
        let r = Repositories::new(&p).unwrap();
        assert_eq!(
            r.0[0].project,
            Some(
                ProjectInfo::registered(
                    "mathlib",
                    "Mathlib",
                    Some("https://github.com/leanprover-community/mathlib4")
                )
                .unwrap()
            )
        );
        assert_eq!(parse(base).unwrap()[0].name, None);
        for invalid in [
            "name=",
            "name=owner.repo",
            "name=lib-0123456789ab",
            "name=Lean_Pool",
            "name=a name=b",
            "name=Mathlib path=sub",
        ] {
            assert!(parse(&format!("{base} {invalid}")).is_err(), "{invalid}");
        }
    }
}
