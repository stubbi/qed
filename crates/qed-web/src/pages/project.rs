//! `/{owner}/{repo}[/{dir}]`: a project's page, like a repository's home. Where it lives, its
//! description, its latest run, its verified results newest first, and the facts of its
//! repository. `/-/runs` under it lists the project's runs, newest first.

use askama::Template;
use axum::response::Response;
use qed_core::address::{project_path, project_runs_path, run_path};
use qed_core::read::registry::{self, Project};
use qed_core::read::theorems::{self, RecentFilter, RecentKey, Sort};
use qed_core::read::verifications::{self, RecentRun};
use serde::Deserialize;
use uuid::Uuid;

use super::explore::Card;
use super::{Chrome, Meta, PageError, PageResult, breadcrumb_ld, html, marks, strip_html};
use crate::state::Shared;
use crate::util;

/// Results on one page of a project.
const PAGE: i64 = 20;
/// Runs on one page of a project's list of runs.
const RUNS_PAGE: i64 = 30;

#[derive(Deserialize, Default)]
pub struct PageQuery {
    /// Where a list starts: the cursor of the previous page's last entry.
    pub after: Option<String>,
}

/// Where a project lives, as its page heads it: the parts of its address before its name, each
/// with its page when QED has one, and the name.
pub struct Place {
    pub parts: Vec<(String, Option<String>)>,
    pub name: String,
}

/// The latest run, as the bar under the name shows it.
pub struct LatestRun {
    pub href: Option<String>,
    pub result: &'static str,
    pub class: &'static str,
    pub strip: String,
    pub date: String,
    pub date_iso: String,
}

/// One run in a project's list of runs.
pub struct RunRow {
    pub href: String,
    /// What the run was, as its page and the theorem Runs tab name it.
    pub title: String,
    pub result: &'static str,
    pub class: &'static str,
    pub strip: String,
    pub date: String,
    pub date_iso: String,
    pub detail: String,
}

#[derive(Template)]
#[template(path = "project.html")]
pub struct ProjectPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub place: Place,
    pub description: Option<String>,
    pub latest: Option<LatestRun>,
    pub count: String,
    pub cards: Vec<Card>,
    pub next: Option<String>,
    pub runs_href: String,
    pub facts: Facts,
    /// The other Lake projects of the repository: address and page.
    pub others: Vec<(String, String)>,
    /// What the search field sends besides the words: the project's address, which keeps the
    /// search on explore inside the project.
    pub within: Vec<(String, String)>,
}

/// The sidebar of a project's pages.
pub struct Facts {
    pub results: String,
    pub last_verified: Option<(String, String)>,
    pub toolchain: Option<String>,
    /// The full commit and its first 12 characters.
    pub commit: Option<(String, String)>,
    pub licence: Option<String>,
    pub fields: Vec<(String, String)>,
    /// The link to the repository: its words and address.
    pub source: Option<(&'static str, String)>,
}

#[derive(Template)]
#[template(path = "project_runs.html")]
pub struct RunsPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub place: Place,
    pub project_href: String,
    pub runs: Vec<RunRow>,
    pub next: Option<String>,
}

/// The project `id`, or the 404 when it is no longer public.
async fn load(st: &Shared, id: Uuid) -> Result<Project, PageError> {
    registry::project(&st.db, id).await?.ok_or_else(|| {
        PageError::not_found(
            "There is no page at this address",
            "Check the address for a typing mistake, or start from search.",
        )
    })
}

/// `/{address}`: the project's page.
pub async fn get(st: &Shared, id: Uuid, address: &str, q: &PageQuery) -> Response {
    let path = project_path(address);
    match page(st, id, address, q).await {
        Ok(r) => r,
        Err(e) => e.render(st, &path),
    }
}

async fn page(st: &Shared, id: Uuid, address: &str, q: &PageQuery) -> PageResult {
    let p = load(st, id).await?;
    let path = project_path(address);
    let repository = registry::repository_projects(&st.db, id).await?;
    let place = place(address, &p.name, &repository);
    let label = label(address, &p.name);

    let after = q.after.as_deref().and_then(RecentKey::decode);
    let filter = RecentFilter {
        project: Some(id),
        ..Default::default()
    };
    let mut rows =
        theorems::recent_page(&st.db, &filter, Sort::FirstVerified, after, PAGE + 1).await?;
    let more = rows.len() as i64 > PAGE;
    rows.truncate(PAGE as usize);
    let next = if more {
        rows.last()
            .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
            .map(|k| util::with_query(&path, "after", &k.encode()))
    } else {
        None
    };
    let latest = verifications::latest_of(&st.db, &[id])
        .await?
        .into_iter()
        .next()
        .map(|r| latest_run(&r));

    let facts = facts(&p);
    let description = p
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(String::from);
    // Facts first, as on a theorem's page. The authors' description fills what is left, under
    // their name: it is their claim, not QED's.
    const WORDS: &str = " In the authors' words: ";
    let facts_only = format!("{label}, a Lean project on QED: {}.", facts.results);
    let room = super::DESCRIPTION_MAX.saturating_sub(facts_only.chars().count() + WORDS.len() + 1);
    let summary = match description.as_deref().filter(|_| room >= 30) {
        Some(d) => format!("{facts_only}{WORDS}{}", util::clip(d, room)),
        None => format!(
            "{label}, a Lean project on QED: {}, with the runs that checked them.",
            facts.results
        ),
    };
    let mut meta = Meta::new(st, &path, &label, &summary).in_context("Lean project");
    let url = st.cfg.url(&path);
    let crumbs = vec![
        ("QED".to_string(), "/".to_string()),
        (label.clone(), path.clone()),
    ];
    meta = meta.ld(serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "SoftwareSourceCode",
                "@id": format!("{url}#project"),
                "name": label,
                "description": description,
                "url": url,
                "codeRepository": p.repo_url,
                "programmingLanguage": {"@type": "ComputerLanguage", "name": "Lean 4", "url": "https://lean-lang.org"},
                "license": p.licence.as_ref().map(|l| format!("https://spdx.org/licenses/{l}.html")),
                "dateModified": p.last_verified_at.as_ref().map(util::rfc3339),
                "isAccessibleForFree": true
            },
            breadcrumb_ld(st, &crumbs)
        ]
    }));
    // Nothing unverified is indexed, and a later page repeats the first.
    if rows.is_empty() || q.after.is_some() {
        meta = meta.noindex();
    }
    let robots = meta.robots;
    let page = ProjectPage {
        meta,
        chrome: Chrome::new(st, "explore"),
        place,
        description,
        latest,
        count: util::n(p.theorems),
        cards: rows.iter().map(Card::plain).collect(),
        next,
        runs_href: project_runs_path(address),
        within: vec![("project".into(), address.to_string())],
        facts,
        others: repository
            .iter()
            .filter(|a| a.as_str() != address)
            .map(|a| (a.clone(), project_path(a)))
            .collect(),
    };
    Ok(html(&page, robots))
}

/// `/{address}/-/runs`: the project's runs, newest first.
pub async fn runs(st: &Shared, id: Uuid, address: &str, q: &PageQuery) -> Response {
    let path = project_runs_path(address);
    match runs_page(st, id, address, q).await {
        Ok(r) => r,
        Err(e) => e.render(st, &path),
    }
}

async fn runs_page(st: &Shared, id: Uuid, address: &str, q: &PageQuery) -> PageResult {
    let p = load(st, id).await?;
    let path = project_runs_path(address);
    let repository = registry::repository_projects(&st.db, id).await?;
    let label = label(address, &p.name);
    let after = q
        .after
        .as_deref()
        .and_then(RecentKey::decode)
        .map(|k| (k.at, k.id));
    let mut found = verifications::of_project(&st.db, id, after, RUNS_PAGE + 1).await?;
    let more = found.len() as i64 > RUNS_PAGE;
    found.truncate(RUNS_PAGE as usize);
    let next = if more {
        found.last().map(|r| {
            let key = RecentKey {
                at: r.finished_at,
                id: r.id,
            };
            util::with_query(&path, "after", &key.encode())
        })
    } else {
        None
    };
    // One bounded look-up for the page's runs: what came before each, for its title.
    let ids: Vec<Uuid> = found.iter().map(|r| r.id).collect();
    let histories: std::collections::HashMap<Uuid, super::run::History> =
        verifications::contexts(&st.db, &ids)
            .await?
            .iter()
            .map(|c| (c.id, super::run::History::of(c)))
            .collect();
    let runs = found
        .iter()
        .map(|r| {
            let (result, class) = super::run::result_word(&r.result);
            let title = super::run::run_title(
                histories
                    .get(&r.id)
                    .unwrap_or(&super::run::History::Unknown),
                r.toolchain.as_deref().unwrap_or(""),
                r.commit.is_some(),
                &r.result,
                r.reason.as_deref(),
            );
            let seconds = (r.finished_at - r.started_at).num_milliseconds() as f64 / 1000.0;
            let mut detail = vec![util::duration(seconds)];
            if let Some(t) = &r.toolchain {
                detail.push(util::lean_version(t));
            }
            if let Some(c) = &r.commit {
                detail.push(format!("commit {}", util::short(c, 7)));
            }
            RunRow {
                href: run_path(r.id),
                title,
                result,
                class,
                strip: strip_html(&marks(&r.kernels), false),
                date: util::when(&r.finished_at),
                date_iso: util::rfc3339(&r.finished_at),
                detail: detail.join(" · "),
            }
        })
        .collect();
    let meta = Meta::new(
        st,
        &path,
        "Runs",
        &format!(
            "Every run QED made of {label}, newest first, with its result, date, duration and Lean version."
        ),
    )
    .in_context(&label)
    .ld(serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [breadcrumb_ld(st, &[
            ("QED".to_string(), "/".to_string()),
            (label.clone(), project_path(address)),
            ("Runs".to_string(), path.clone()),
        ])]
    }))
    .noindex();
    let page = RunsPage {
        meta,
        chrome: Chrome::new(st, "explore"),
        place: place(address, &p.name, &repository),
        project_href: project_path(address),
        runs,
        next,
    };
    Ok(html(&page, Some("noindex, follow")))
}

/// How a project is named in titles: its address, or its own name for an address QED gave it
/// (`p/{slug}`).
fn label(address: &str, name: &str) -> String {
    if address.starts_with("p/") {
        name.to_string()
    } else {
        address.to_string()
    }
}

/// The parts of `address` before the project's name, with their pages: the owner's profile, and
/// the repository when it is a project of `repository` too. `src/{host}/…` names a host, which
/// has no page.
fn place(address: &str, name: &str, repository: &[String]) -> Place {
    let segments: Vec<&str> = address.split('/').collect();
    match segments.as_slice() {
        ["p", ..] | [] => Place {
            parts: vec![],
            name: name.to_string(),
        },
        [first, middle @ .., last] => {
            let mut parts = Vec::new();
            for (i, s) in std::iter::once(first).chain(middle).enumerate() {
                if i == 0 && *first == "src" {
                    continue;
                }
                let href = if i == 0 {
                    Some(qed_core::read::owners::page(first))
                } else {
                    let prefix = segments[..=i].join("/");
                    repository.contains(&prefix).then(|| project_path(&prefix))
                };
                parts.push((s.to_string(), href));
            }
            Place {
                parts,
                name: last.to_string(),
            }
        }
        [one] => Place {
            parts: vec![],
            name: one.to_string(),
        },
    }
}

fn latest_run(r: &RecentRun) -> LatestRun {
    let (result, class) = super::run::result_word(&r.result);
    let kernels = marks(&r.kernels);
    LatestRun {
        href: r.run.map(run_path),
        result,
        class,
        // A run that waits or runs has no kernel verdicts yet.
        strip: if kernels.is_empty() {
            String::new()
        } else {
            strip_html(&kernels, true)
        },
        date: util::when(&r.finished_at),
        date_iso: util::rfc3339(&r.finished_at),
    }
}

fn facts(p: &Project) -> Facts {
    let verified = p.theorems - p.conditional;
    let mut results = util::plural(verified, "verified result", "verified results");
    if p.conditional > 0 {
        results.push_str(&format!(", {} conditional", util::n(p.conditional)));
    }
    Facts {
        results,
        last_verified: p
            .last_verified_at
            .as_ref()
            .map(|t| (util::day(t), util::rfc3339(t))),
        toolchain: p.latest_toolchain.as_deref().map(util::lean_version),
        commit: p
            .latest_commit
            .as_ref()
            .map(|c| (c.clone(), util::short(c, 12))),
        licence: p.licence.clone(),
        fields: p
            .fields
            .iter()
            .filter_map(|f| qed_core::read::fields::field(f))
            .map(|f| (f.name.to_string(), format!("/explore?field={}", f.id)))
            .collect(),
        source: p.repo_url.as_ref().map(|u| {
            let words = if qed_core::read::owners::github_owner(u).is_some() {
                "Source on GitHub"
            } else {
                "Source"
            };
            (words, u.clone())
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_links_the_owner_and_a_known_repository() {
        let known = vec!["a/b".to_string(), "a/b/c".to_string()];
        let p = place("a/b/c", "c", &known);
        assert_eq!(
            p.parts,
            vec![
                ("a".to_string(), Some("/a".to_string())),
                ("b".to_string(), Some("/a/b".to_string()))
            ]
        );
        assert_eq!(p.name, "c");
        let p = place("a/x/c", "c", &known);
        assert_eq!(p.parts[1], ("x".to_string(), None));
        let p = place("p/thing", "Thing", &[]);
        assert!(p.parts.is_empty());
        assert_eq!(p.name, "Thing");
        let p = place("src/gitlab.com/g/r", "r", &[]);
        assert_eq!(p.parts[0], ("gitlab.com".to_string(), None));
        assert_eq!(p.name, "r");
        let p = place("explore/x", "x", &[]);
        assert_eq!(p.parts[0].1.as_deref(), Some("/@explore"));
    }
}
