//! `/{owner}/{repo}[/{dir}]`: a project's page, like a repository's home. Where it lives, its
//! description, its latest run, its verified results newest first, and the facts of its
//! repository. `/-/runs` under it lists the project's runs, newest first.

use askama::Template;
use axum::response::Response;
use qed_core::address::{project_path, project_runs_path, run_path};
use qed_core::read::kernels;
use qed_core::read::registry::{self, Project};
use qed_core::read::theorems::{self, RecentFilter, RecentKey, Sort};
use qed_core::read::verifications::{self, ProjectRun};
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

/// The header and the About sidebar both pages of a project share, laid out like a theorem's.
pub struct Shell {
    pub place: Place,
    /// The status pill: its word, and whether it is the conditional one. None while the project
    /// has no result QED verified.
    pub pill: Option<(&'static str, bool)>,
    pub description: Option<String>,
    pub project_href: String,
    pub runs_href: String,
    /// The tab counts: results, and runs ("30+" past one page).
    pub results_n: String,
    pub runs_n: String,
    pub facts: Facts,
    /// The other Lake projects of the repository: the last part of the address, the address and
    /// the page.
    pub others: Vec<(String, String, String)>,
}

/// The newest sealed run, as the bar over the results shows it.
pub struct LatestRun {
    pub href: String,
    /// The run as its address names it: `abc12345`.
    pub short: String,
    pub result: &'static str,
    pub class: &'static str,
    pub date: String,
    pub date_iso: String,
    pub date_title: String,
}

/// One run in a project's list of runs, as a theorem's Runs tab shows it.
pub struct RunRow {
    pub href: String,
    /// What the run was, as its page and the theorem Runs tab name it.
    pub title: String,
    pub result: &'static str,
    pub class: &'static str,
    pub env: String,
    /// One small square per counted kernel.
    pub strip: String,
    pub kernels: String,
    pub commit: String,
    pub duration: String,
    pub date: String,
    pub date_iso: String,
    pub date_title: String,
}

#[derive(Template)]
#[template(path = "project.html")]
pub struct ProjectPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub shell: Shell,
    pub latest: Option<LatestRun>,
    /// A run waiting or running, in words, when there is one.
    pub pending: Option<&'static str>,
    pub cards: Vec<Card>,
    pub next: Option<String>,
    /// What the search field sends besides the words: the project's address, which keeps the
    /// search on explore inside the project.
    pub within: Vec<(String, String)>,
}

/// The sidebar of a project's pages.
pub struct Facts {
    pub results: String,
    pub last_verified: Option<(String, String)>,
    pub toolchain: Option<String>,
    /// The full commit and its first 7 characters.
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
    pub shell: Shell,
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
    // The newest sealed run heads the results. A run that waits or runs is named apart: it has no
    // verdict yet, and the results still rest on the sealed one.
    let runs = verifications::of_project(&st.db, id, None, RUNS_PAGE + 1).await?;
    let latest = runs.first().map(latest_run);
    let pending = verifications::latest_of(&st.db, &[id])
        .await?
        .first()
        .and_then(|r| match r.result.as_str() {
            "queued" => Some("A run is queued"),
            "running" => Some("A run is running"),
            _ => None,
        });
    let shell = shell(st, &p, address, runs.len()).await?;

    // Facts first, as on a theorem's page. The authors' description fills what is left, under
    // their name: it is their claim, not QED's.
    const WORDS: &str = " In the authors' words: ";
    let facts_only = format!("{label}, a Lean project on QED: {}.", shell.facts.results);
    let room = super::DESCRIPTION_MAX.saturating_sub(facts_only.chars().count() + WORDS.len() + 1);
    let summary = match shell.description.as_deref().filter(|_| room >= 30) {
        Some(d) => format!("{facts_only}{WORDS}{}", util::clip(d, room)),
        None => format!(
            "{label}, a Lean project on QED: {}, with the runs that checked them.",
            shell.facts.results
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
                "description": shell.description,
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
        shell,
        latest,
        pending,
        cards: rows.iter().map(Card::plain).collect(),
        next,
        within: vec![("project".into(), address.to_string())],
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
    let label = label(address, &p.name);
    let after = q
        .after
        .as_deref()
        .and_then(RecentKey::decode)
        .map(|k| (k.at, k.id));
    let mut found = verifications::of_project(&st.db, id, after, RUNS_PAGE + 1).await?;
    let more = found.len() as i64 > RUNS_PAGE;
    // The tab counts from the first page, which a later page reads once more.
    let first_page = match after {
        None => found.len(),
        Some(_) => verifications::of_project(&st.db, id, None, RUNS_PAGE + 1)
            .await?
            .len(),
    };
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
            let counted: Vec<_> = marks(&r.kernels).into_iter().filter(|m| m.counts).collect();
            let tally = kernels::tally(&kernels::from_json(&r.kernels));
            RunRow {
                href: run_path(r.id),
                title,
                result,
                class,
                env: r
                    .toolchain
                    .as_deref()
                    .map(util::lean_version)
                    .unwrap_or_default(),
                strip: strip_html(&counted, false),
                kernels: format!("{} of {} kernels", tally.accepted, tally.counted),
                commit: r
                    .commit
                    .as_deref()
                    .map(|c| util::short(c, 7))
                    .unwrap_or_default(),
                duration: util::duration(
                    (r.finished_at - r.started_at).num_milliseconds() as f64 / 1000.0,
                ),
                date: util::day(&r.finished_at),
                date_iso: util::rfc3339(&r.finished_at),
                date_title: util::when(&r.finished_at),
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
        shell: shell(st, &p, address, first_page).await?,
        runs,
        next,
    };
    Ok(html(&page, Some("noindex, follow")))
}

/// The header and sidebar of the project `p` at `address`, whose first page of runs holds `runs`.
async fn shell(st: &Shared, p: &Project, address: &str, runs: usize) -> Result<Shell, PageError> {
    let repository = registry::repository_projects(&st.db, p.id).await?;
    let verified = p.theorems - p.conditional;
    let pill = if verified > 0 {
        Some(("Verified", false))
    } else if p.conditional > 0 {
        Some(("Conditional", true))
    } else {
        None
    };
    Ok(Shell {
        place: place(address, &p.name, &repository),
        pill,
        description: p
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(String::from),
        project_href: project_path(address),
        runs_href: project_runs_path(address),
        results_n: util::n(p.theorems),
        runs_n: super::theorem::count_label(runs, RUNS_PAGE as usize),
        facts: facts(p),
        others: repository
            .iter()
            .filter(|a| a.as_str() != address)
            .map(|a| {
                let last = a.rsplit('/').next().unwrap_or(a).to_string();
                (last, a.clone(), project_path(a))
            })
            .collect(),
    })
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

fn latest_run(r: &ProjectRun) -> LatestRun {
    let (result, class) = super::run::result_word(&r.result);
    let href = run_path(r.id);
    LatestRun {
        short: href.rsplit('/').next().unwrap_or_default().to_string(),
        href,
        result,
        class,
        date: util::day(&r.finished_at),
        date_iso: util::rfc3339(&r.finished_at),
        date_title: util::when(&r.finished_at),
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
            .map(|c| (c.clone(), util::short(c, 7))),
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
