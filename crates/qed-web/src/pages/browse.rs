//! Browsing: projects (`/p`), sources (`/s`), fields (`/f`) and builds.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use qed_core::read::{fields, registry, stats, theorems};
use serde::Deserialize;

use super::{
    Chrome, Meta, PageError, PageResult, Row, breadcrumb_ld, html, markdown, marks, strip_html,
    wants_markdown,
};
use crate::state::Shared;
use crate::util;

const PAGE: i64 = 50;

pub struct ProjectCard {
    pub name: String,
    pub href: String,
    pub source: String,
    pub description: String,
    pub count: String,
    pub last: String,
}

#[derive(Template)]
#[template(path = "projects.html")]
pub struct ProjectsPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub projects: Vec<ProjectCard>,
}

fn card(p: &registry::Project) -> ProjectCard {
    ProjectCard {
        name: p.name.clone(),
        href: format!("/p/{}", util::seg(&p.slug)),
        source: p.source_name.clone(),
        description: p.description.clone().unwrap_or_default(),
        count: util::plural(p.theorems, "verified theorem", "verified theorems"),
        last: util::day_opt(&p.last_verified_at),
    }
}

pub async fn projects(State(st): State<Shared>) -> Response {
    let r: PageResult = async {
        let ps = registry::projects(&st.db, None).await?;
        let meta = Meta::new(&st, "/p", "Projects", &format!("The {} Lean projects with theorems verified by QED, with the number of verified theorems in each.", ps.len()));
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Projects".to_string(), "/p".to_string())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "CollectionPage", "name": "Projects", "url": st.cfg.url("/p")}, breadcrumb_ld(&st, &crumbs)]}));
        Ok(html(&ProjectsPage { meta, chrome: Chrome::new(&st, "projects", crumbs), projects: ps.iter().map(card).collect() }, None))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/p"))
}

#[derive(Deserialize, Default)]
pub struct ProjectQuery {
    /// Continue after this name.
    pub after: Option<String>,
    /// Start at the first name at or after this one.
    pub from: Option<String>,
    /// One namespace: `Nat.Prime`.
    pub ns: Option<String>,
    /// One module, or a module prefix to browse: `Mathlib.Data.Nat`.
    pub module: Option<String>,
    /// `verified` or `conditional`.
    pub status: Option<String>,
}

impl ProjectQuery {
    fn clean(v: &Option<String>) -> Option<String> {
        v.as_ref()
            .map(|s| s.trim().to_string())
            // No name, module or toolchain holds a NUL, and Postgres refuses one in text.
            .filter(|s| !s.is_empty() && s.len() <= 400 && !s.contains('\0'))
    }

    /// The filter parameters as a query string (without `after` and `from`), starting with `?`.
    fn scope(&self, extra: &[(&str, &str)]) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (k, v) in [
            ("ns", &self.ns),
            ("module", &self.module),
            ("status", &self.status),
        ] {
            if let Some(v) = Self::clean(v) {
                parts.push(format!("{k}={}", util::q(&v)));
            }
        }
        for (k, v) in extra {
            parts.push(format!("{k}={}", util::q(v)));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("?{}", parts.join("&"))
        }
    }
}

/// A namespace or module link with its count.
pub struct Group {
    pub label: String,
    pub href: String,
    pub count: String,
}

pub struct BuildRow {
    pub href: String,
    pub commit: String,
    pub toolchain: String,
    pub date: String,
}

#[derive(Template)]
#[template(path = "project.html")]
pub struct ProjectPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub source: String,
    pub source_href: String,
    pub repo_url: Option<String>,
    pub homepage: Option<String>,
    pub licence: String,
    pub count: String,
    pub conditional: i64,
    pub first: String,
    pub last: String,
    pub counted_at: String,
    /// Where the list is: links from the whole project down to the current namespace or module.
    pub scope: Vec<(String, String)>,
    pub scope_label: Option<String>,
    pub namespaces: Vec<Group>,
    pub namespaces_more: String,
    pub modules: Vec<Group>,
    pub modules_in: Option<String>,
    pub modules_more: String,
    pub ns: String,
    pub module: String,
    pub status: String,
    pub from: String,
    pub list_note: Option<String>,
    pub rows: Vec<Row>,
    pub next: Option<String>,
    pub first_page: Option<String>,
    /// What an empty list says, naming the filters.
    pub empty_note: String,
    pub builds: Vec<BuildRow>,
    pub feed: String,
}

const GROUPS_SHOWN: usize = 60;

pub async fn project(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Query(q): Query<ProjectQuery>,
    headers: HeaderMap,
) -> Response {
    let path = format!("/p/{}", util::seg(&slug));
    let r: PageResult = async {
        let (slug, as_md) = match slug.strip_suffix(".md") {
            Some(s) if registry::project(&st.db, &slug).await?.is_none() => (s.to_string(), true),
            _ => (slug.clone(), wants_markdown(&headers)),
        };
        let Some(p) = registry::project(&st.db, &slug).await? else {
            return Err(PageError::not_found(
                format!("QED has no project called {slug}"),
                "Projects appear here once QED has verified at least one of their theorems.",
            ));
        };
        let ns = ProjectQuery::clean(&q.ns);
        let module = ProjectQuery::clean(&q.module);
        let status = ProjectQuery::clean(&q.status).filter(|s| qed_core::read::LISTED.contains(&s.as_str()));
        let from = ProjectQuery::clean(&q.from);
        let base = format!("/p/{}", util::seg(&p.slug));
        let is_module = match &module {
            Some(m) => stats::is_module(&st.db, p.id, m).await?,
            None => false,
        };
        // A module prefix that is not itself a module only browses; a list needs one module.
        let lists = module.is_none() || is_module;
        let filter = theorems::ProjectFilter {
            namespace: ns.clone(),
            module: module.clone().filter(|_| is_module),
            status: status.clone(),
            from: from.clone(),
            after: ProjectQuery::clean(&q.after),
        };
        let rows = if lists { theorems::by_project(&st.db, p.id, &filter, PAGE + 1).await? } else { vec![] };
        let more = rows.len() as i64 > PAGE;
        let rows: Vec<_> = rows.into_iter().take(PAGE as usize).collect();
        let next = if more { rows.last().map(|r| format!("{base}{}#theorems", q.scope(&[("after", &r.name)]))) } else { None };
        let (nss, ns_total) = if module.is_none() {
            stats::namespaces(&st.db, p.id, ns.as_deref(), GROUPS_SHOWN as i64).await?
        } else {
            (vec![], 0)
        };
        let status_q = status.as_ref().map(|s| format!("&status={s}")).unwrap_or_default();
        let namespaces: Vec<Group> = nss
            .iter()
            .map(|n| Group {
                label: match &ns {
                    Some(parent) => n.namespace.strip_prefix(&format!("{parent}.")).unwrap_or(&n.namespace).to_string(),
                    None => n.namespace.clone(),
                },
                href: format!("{base}?ns={}{status_q}", util::q(&n.namespace)),
                count: util::n(n.theorems),
            })
            .collect();
        let namespaces_more = if ns_total > namespaces.len() as i64 {
            format!("The {} largest of {} namespaces here. To reach another, type its name in Go to name.", namespaces.len(), util::n(ns_total))
        } else {
            String::new()
        };
        let mut group_prefix = module.clone();
        let mut groups = if ns.is_none() { stats::module_groups(&st.db, p.id, module.as_deref()).await? } else { vec![] };
        // Most projects keep every module under one root (`Mathlib`); show the level below it.
        if module.is_none() && groups.len() == 1 && groups[0].children && !groups[0].is_module {
            group_prefix = Some(groups[0].module.clone());
            groups = stats::module_groups(&st.db, p.id, group_prefix.as_deref()).await?;
        }
        let modules_more = if groups.len() > GROUPS_SHOWN {
            format!("The first {GROUPS_SHOWN} of {} groups by name. Choose a group to see the modules in it.", util::n(groups.len() as i64))
        } else {
            String::new()
        };
        let modules: Vec<Group> = groups
            .iter()
            .take(GROUPS_SHOWN)
            .map(|g| Group {
                label: match &group_prefix {
                    Some(m) => g.module.strip_prefix(&format!("{m}.")).unwrap_or(&g.module).to_string(),
                    None => g.module.clone(),
                },
                href: format!("{base}?module={}", util::q(&g.module)),
                count: util::n(g.theorems),
            })
            .collect();
        let mut scope = vec![(format!("All of {}", p.name), base.clone())];
        if let Some(full) = ns.clone().or(module.clone()) {
            let key = if ns.is_some() { "ns" } else { "module" };
            let mut acc = String::new();
            for part in full.split('.') {
                if !acc.is_empty() {
                    acc.push('.');
                }
                acc.push_str(part);
                scope.push((part.to_string(), format!("{base}?{key}={}", util::q(&acc))));
            }
        }
        let scope_label = match (&ns, &module) {
            (Some(n), _) => Some(format!("namespace {n}")),
            (None, Some(m)) => Some(format!("module {m}")),
            _ => None,
        };
        // A namespace or module that does not exist is a 404 that names the closest ones.
        let unknown_ns = ns.as_ref().filter(|_| rows.is_empty() && nss.is_empty() && from.is_none() && status.is_none() && q.after.is_none());
        let unknown_module = module.as_ref().filter(|_| !is_module && groups.is_empty());
        if let Some((name, is_mod)) = unknown_ns.map(|n| (n, false)).or(unknown_module.map(|m| (m, true))) {
            let key = if is_mod { "module" } else { "ns" };
            let links = stats::near(&st.db, p.id, name, is_mod, 3)
                .await?
                .into_iter()
                .map(|n| (format!("{} {n}", if is_mod { "Module" } else { "Namespace" }), format!("{base}?{key}={}", util::q(&n))))
                .chain([(format!("All of {}", p.name), base.clone())])
                .collect();
            return Err(PageError::not_found_near(
                format!("{} has no {} {name} with verified theorems", p.name, if is_mod { "module" } else { "namespace" }),
                "Check the spelling. These are the closest names in the project.",
                links,
            ));
        }
        let mut filters_said: Vec<String> = Vec::new();
        if let Some(l) = &scope_label {
            filters_said.push(format!("in {l}"));
        }
        if let Some(s) = &status {
            filters_said.push(format!("with status {s}"));
        }
        if let Some(f) = &from {
            filters_said.push(format!("at or after the name {f}"));
        }
        let empty_note = if filters_said.is_empty() {
            "No verified theorem here yet.".to_string()
        } else {
            format!("No verified theorem of {} {}.", p.name, filters_said.join(", "))
        };
        let list_note = (!lists).then(|| {
            format!(
                "{} is a group of modules. Choose a module to list its theorems.",
                module.clone().unwrap_or_default()
            )
        });
        let builds = registry::builds(&st.db, p.id, 10).await?;
        if as_md {
            let mut md = format!("# {}\n\n{}\n\n{} listed. Source: {}.\n\n", p.name, p.description.clone().unwrap_or_default(), util::plural(p.theorems, "theorem", "theorems"), p.source_name);
            for r in &rows {
                let nonstandard: Vec<String> = r.axioms.iter().flatten().filter(|a| !qed_core::read::is_standard_axiom(a)).cloned().collect();
                md.push_str(&format!(
                    "- [{}]({}{}): {} `{}`\n",
                    crate::render::record_title(&r.name, r.polarity.as_deref()),
                    st.cfg.origin,
                    util::slug_path(&r.slug),
                    crate::render::record_summary(&r.name, &r.status, r.polarity.as_deref(), &util::day_opt(&r.last_verified_at), &nonstandard),
                    util::clip(r.type_text.as_deref().unwrap_or(""), 160)
                ));
            }
            if let Some(n) = &next {
                md.push_str(&format!("\nNext page: {}{}\n", st.cfg.origin, n));
            }
            return Ok(markdown(md, &st.cfg.url(&base), None));
        }
        let narrowed = q.after.is_some() || from.is_some() || status.is_some();
        let title = match &scope_label {
            Some(l) => format!("{}, {l}", p.name),
            None => p.name.clone(),
        };
        let description = format!(
            "{} verified theorems from {}{}, checked by QED with independent kernels. {}",
            util::n(p.theorems),
            p.name,
            p.latest_commit.as_deref().map(|c| format!(" at commit {}", util::short(c, 8))).unwrap_or_default(),
            p.description.clone().unwrap_or_default()
        );
        let description = match (&scope_label, &ns) {
            (Some(l), Some(n)) => match stats::namespace_count(&st.db, p.id, n).await? {
                Some(c) => format!("{} verified theorems of {} in {l}, listed by name. {description}", util::n(c), p.name),
                None => format!("The verified theorems of {} in {l}, listed by name. {description}", p.name),
            },
            (Some(l), None) => format!("The verified theorems of {} in {l}, listed by name. {description}", p.name),
            _ => description,
        };
        let mut meta = Meta::new(&st, &base, &title, &description);
        // A namespace or a module is a page of its own. A status filter, a jump or a later page is
        // a view of one and stays out of the index.
        meta.canonical = st.cfg.url(&format!(
            "{base}{}",
            match (&ns, &module) {
                (Some(n), _) => format!("?ns={}", util::q(n)),
                (None, Some(m)) => format!("?module={}", util::q(m)),
                _ => String::new(),
            }
        ));
        if narrowed || !lists {
            meta = meta.noindex();
        }
        meta.markdown = Some(format!("{base}.md"));
        meta.feed = Some((format!("{}: newly verified", p.name), format!("{base}/feed.xml")));
        meta.og_image = st.cfg.url(&format!("/og/p/{}.png", util::seg(&p.slug)));
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Projects".to_string(), "/p".to_string()), (p.name.clone(), base.clone())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "SoftwareSourceCode", "name": p.name, "url": st.cfg.url(&base), "codeRepository": p.repo_url,
             "programmingLanguage": "Lean 4", "description": description,
             "license": p.licence.as_ref().map(|l| format!("https://spdx.org/licenses/{l}.html"))},
            breadcrumb_ld(&st, &crumbs)]}));
        let robots = meta.robots;
        let page = ProjectPage {
            meta,
            chrome: Chrome::new(&st, "projects", crumbs),
            name: p.name.clone(),
            slug: p.slug.clone(),
            description: p.description.clone(),
            source: p.source_name.clone(),
            source_href: format!("/s/{}", util::seg(&p.source_id)),
            repo_url: p.repo_url.clone(),
            homepage: p.homepage.clone(),
            licence: p.licence.clone().unwrap_or_else(|| "not stated".into()),
            count: util::n(p.theorems),
            conditional: p.conditional,
            first: util::day_opt(&p.first_verified_at),
            last: util::day_opt(&p.last_verified_at),
            counted_at: st.counts().await.ok().and_then(|c| c.counted_at).map(|d| util::when(&d)).unwrap_or_default(),
            scope,
            scope_label,
            namespaces,
            namespaces_more,
            modules,
            modules_in: group_prefix,
            modules_more,
            ns: ns.unwrap_or_default(),
            module: module.unwrap_or_default(),
            status: status.unwrap_or_default(),
            from: from.unwrap_or_default(),
            list_note,
            rows: rows.iter().map(Row::from).collect(),
            first_page: (q.after.is_some() || q.from.is_some()).then(|| format!("{base}{}#theorems", q.scope(&[]))),
            empty_note,
            next,
            builds: builds
                .iter()
                .map(|b| BuildRow {
                    href: util::build_path(&p.slug, &b.commit, &b.toolchain),
                    commit: util::short(&b.commit, 12),
                    toolchain: util::lean_version(&b.toolchain),
                    date: util::day(&b.created_at),
                })
                .collect(),
            feed: format!("{base}/feed.xml"),
        };
        Ok(html(&page, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}

pub struct BuildRunRow {
    pub href: String,
    pub result: &'static str,
    pub result_class: &'static str,
    pub date: String,
    pub strip: String,
    pub declarations: String,
    pub seq: Option<i64>,
}

#[derive(Template)]
#[template(path = "build.html")]
pub struct BuildPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub project: String,
    pub project_href: String,
    pub commit: String,
    /// The toolchain as the heading names it: `Lean 4.36.0`.
    pub lean: String,
    pub commit_href: Option<String>,
    pub toolchain: String,
    pub environment: String,
    pub packages: Vec<(String, String)>,
    pub runs: Vec<BuildRunRow>,
}

#[derive(Deserialize, Default)]
pub struct BuildQuery {
    /// The toolchain of one build of the commit, as `leanprover/lean4:v4.36.0` or `v4.36.0`.
    /// Every link QED makes to a build carries it; a commit built with several toolchains needs it.
    pub toolchain: Option<String>,
}

pub async fn build(
    State(st): State<Shared>,
    Path((slug, commit)): Path<(String, String)>,
    Query(q): Query<BuildQuery>,
) -> Response {
    let path = format!("/p/{}/b/{}", util::seg(&slug), util::seg(&commit));
    let r: PageResult = async {
        let Some(p) = registry::project(&st.db, &slug).await? else {
            return Err(PageError::not_found(
                format!("QED has no project called {slug}"),
                "Check the project's name on the projects page.",
            ));
        };
        let toolchain = ProjectQuery::clean(&q.toolchain);
        let base = format!("/p/{}", util::seg(&p.slug));
        // Digits that fit several builds name no build: the reader chooses.
        let found = registry::find_build(&st.db, p.id, &commit, toolchain.as_deref()).await?;
        let b = match found {
            registry::BuildMatch::One(b) => *b,
            registry::BuildMatch::None => {
                // A toolchain the commit was not built with: offer the builds it has.
                let others = match &toolchain {
                    Some(_) => registry::find_build(&st.db, p.id, &commit, None).await?,
                    None => registry::BuildMatch::None,
                };
                let builds = match others {
                    registry::BuildMatch::One(b) => vec![*b],
                    registry::BuildMatch::Toolchains(bs) => bs,
                    registry::BuildMatch::Commits { builds, .. } => builds,
                    registry::BuildMatch::None => vec![],
                };
                let commits = builds
                    .iter()
                    .map(|b| b.commit.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                return Err(match (&toolchain, builds.is_empty()) {
                    (Some(t), false) => PageError::not_found_choose(
                        format!(
                            "QED has not built {} at {} with the toolchain {}",
                            p.name,
                            util::clip(&commit, 80),
                            util::clip(t, 80)
                        ),
                        if commits > 1 {
                            "These are the builds of the commits that start with it."
                        } else {
                            "These are the builds of that commit."
                        },
                        build_choices(&p, &builds),
                    ),
                    _ => PageError::not_found(
                        format!("QED has not built {} at {}", p.name, util::clip(&commit, 80)),
                        "The project page lists the commits QED has built.",
                    ),
                });
            }
            registry::BuildMatch::Commits { builds, more } => {
                let commits = builds
                    .iter()
                    .map(|b| b.commit.as_str())
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                return Err(PageError::choose(
                    format!(
                        "{} fits {}{} commits of {}",
                        util::clip(&commit, 80),
                        if more { "at least " } else { "" },
                        commits,
                        p.name
                    ),
                    "QED does not choose one. These are the builds whose commit starts with it, newest first.",
                    build_choices(&p, &builds),
                ));
            }
            registry::BuildMatch::Toolchains(builds) => {
                let full = builds.first().map(|b| b.commit.clone()).unwrap_or_default();
                return Err(PageError::choose(
                    format!(
                        "QED built {} at {} with {} toolchains",
                        p.name,
                        util::short(&full, 12),
                        builds.len()
                    ),
                    "QED does not choose one. Each toolchain is a build of its own.",
                    build_choices(&p, &builds),
                ));
            }
        };
        let runs = registry::build_runs(&st.db, b.id, None, None).await?;
        // Every link QED makes to a build names its toolchain (util::build_path), and so does
        // the page's own address.
        let canonical = util::build_path(&p.slug, &b.commit, &b.toolchain);
        // Two builds of one commit differ by their toolchain, so the title names it.
        let lean = util::lean_version(&b.toolchain);
        let title = format!("{} at {} with {lean}", p.name, util::short(&b.commit, 12));
        let meta = Meta::new(
            &st,
            &canonical,
            &title,
            &format!(
                "The build of {} at commit {} with {}, and its verification runs.",
                p.name,
                b.commit,
                util::lean_version(&b.toolchain)
            ),
        )
        .noindex();
        let crumbs = vec![
            ("QED".to_string(), "/".to_string()),
            (p.name.clone(), base.clone()),
            (
                format!("{} with {lean}", util::short(&b.commit, 12)),
                canonical.clone(),
            ),
        ];
        let page = BuildPage {
            meta,
            chrome: Chrome::new(&st, "projects", crumbs),
            project: p.name.clone(),
            project_href: base,
            commit_href: p
                .repo_url
                .as_deref()
                .and_then(|r| util::commit_url(r, &b.commit)),
            commit: b.commit.clone(),
            lean: lean.clone(),
            toolchain: b.toolchain.clone(),
            environment: b.environment_id.clone().unwrap_or_default(),
            packages: b
                .packages
                .as_ref()
                .and_then(|v| v.as_object())
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                v.as_str()
                                    .map(|s| s.to_string())
                                    .or_else(|| {
                                        v.get("rev").and_then(|r| r.as_str()).map(|s| s.to_string())
                                    })
                                    .unwrap_or_default(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            runs: runs
                .iter()
                .map(|r| {
                    let (result, class) = result_word(&r.result);
                    BuildRunRow {
                        href: format!("/v/{}", r.id),
                        result,
                        result_class: class,
                        date: util::when(&r.finished_at),
                        strip: strip_html(&marks(&r.kernels), false),
                        declarations: util::n(r.declarations),
                        seq: r.log_seq,
                    }
                })
                .collect(),
        };
        Ok(html(&page, Some("noindex, follow")))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}

/// The builds a reader chooses among, each named with its toolchain, the day QED recorded it and
/// its newest run's result.
fn build_choices(p: &registry::Project, builds: &[registry::Build]) -> Vec<super::Choice> {
    builds
        .iter()
        .map(|b| {
            let run = match (&b.result, &b.checked_at) {
                (Some(r), Some(at)) => format!(
                    "its newest run: {} on {}",
                    result_word(r).0.to_lowercase(),
                    util::day(at)
                ),
                _ => "no public run yet".to_string(),
            };
            super::Choice {
                label: format!(
                    "{} at {} with {}",
                    p.name,
                    b.commit,
                    util::lean_version(&b.toolchain)
                ),
                href: util::build_path(&p.slug, &b.commit, &b.toolchain),
                detail: format!("Recorded {}; {run}.", util::day(&b.created_at)),
            }
        })
        .collect()
}

/// The word and CSS class for a verification result.
pub fn result_word(r: &str) -> (&'static str, &'static str) {
    match r {
        "pass" => ("Passed", "pass"),
        "fail" => ("Failed", "fail"),
        "running" => ("Running", "run"),
        "queued" => ("Queued", "run"),
        "private" => ("Private run", ""),
        _ => ("No verdict", "fault"),
    }
}

pub struct SourceCard {
    pub name: String,
    pub href: String,
    pub kind: String,
    pub description: String,
    pub theorems: String,
    pub pending: String,
    pub url: Option<String>,
}

#[derive(Template)]
#[template(path = "sources.html")]
pub struct SourcesPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub sources: Vec<SourceCard>,
}

fn kind_word(k: &str) -> &'static str {
    match k {
        "library" => "Library",
        "catalogue" => "Collection of problems",
        "feed" => "Feed",
        "submissions" => "Direct submissions",
        "repository" => "Repository",
        _ => "Source",
    }
}

pub async fn sources(State(st): State<Shared>) -> Response {
    let r: PageResult = async {
        let ss = registry::sources(&st.db).await?;
        let meta = Meta::new(&st, "/s", "Sources", "Where QED's candidates come from: libraries, repositories and direct submissions. Each source is listed with what QED has verified from it so far.");
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Sources".to_string(), "/s".to_string())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [{"@type": "CollectionPage", "name": "Sources", "url": st.cfg.url("/s")}, breadcrumb_ld(&st, &crumbs)]}));
        let sources = ss
            .iter()
            .map(|s| SourceCard {
                name: s.name.clone(),
                href: format!("/s/{}", util::seg(&s.id)),
                kind: kind_word(&s.kind).into(),
                description: s.description.clone().unwrap_or_default(),
                theorems: util::plural(s.theorems, "verified theorem", "verified theorems"),
                pending: util::plural(s.candidates_pending, "candidate waiting", "candidates waiting"),
                url: s.url.clone(),
            })
            .collect();
        Ok(html(&SourcesPage { meta, chrome: Chrome::new(&st, "sources", crumbs), sources }, None))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/s"))
}

#[derive(Template)]
#[template(path = "source.html")]
pub struct SourcePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub name: String,
    pub kind: String,
    pub description: Option<String>,
    pub url: Option<String>,
    pub licence: Option<String>,
    pub theorems: String,
    pub candidates: String,
    pub pending: String,
    pub verified: String,
    pub failed: String,
    pub last: String,
    pub projects: Vec<ProjectCard>,
    pub rows: Vec<Row>,
}

pub async fn source(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let path = format!("/s/{}", util::seg(&id));
    let r: PageResult = async {
        let Some(s) = registry::source(&st.db, &id).await? else {
            return Err(PageError::not_found(format!("QED has no source called {id}"), "The sources page lists every source QED reads."));
        };
        let ps = registry::projects(&st.db, Some(&s.id)).await?;
        let mut rows = Vec::new();
        for p in ps.iter().take(3) {
            rows.extend(theorems::recent(&st.db, Some(p.id), 8).await?);
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.first_verified_at));
        rows.truncate(12);
        let description = format!(
            "{}: {}. QED has verified {} from this source; {} more are waiting.",
            s.name,
            s.description.clone().unwrap_or_else(|| kind_word(&s.kind).to_lowercase()),
            util::plural(s.theorems, "theorem", "theorems"),
            util::plural(s.candidates_pending, "candidate", "candidates")
        );
        let meta = Meta::new(&st, &path, &s.name, &description);
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Sources".to_string(), "/s".to_string()), (s.name.clone(), path.clone())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "CollectionPage", "name": s.name, "url": st.cfg.url(&path), "description": description,
             "isBasedOn": s.url}, breadcrumb_ld(&st, &crumbs)]}));
        let robots = if s.theorems == 0 { Some("noindex, follow") } else { None };
        let meta = if robots.is_some() { meta.noindex() } else { meta };
        let page = SourcePage {
            meta,
            chrome: Chrome::new(&st, "sources", crumbs),
            name: s.name.clone(),
            kind: kind_word(&s.kind).into(),
            description: s.description.clone(),
            url: s.url.clone(),
            licence: s.licence.clone(),
            theorems: util::n(s.theorems),
            candidates: util::n(s.candidates),
            pending: util::n(s.candidates_pending),
            verified: util::n(s.candidates_verified),
            failed: util::n(s.candidates_failed),
            last: util::day_opt(&s.last_verified_at),
            projects: ps.iter().map(card).collect(),
            rows: rows.iter().map(Row::from).collect(),
        };
        Ok(html(&page, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}

pub struct FieldCard {
    pub name: String,
    pub href: String,
    pub blurb: String,
    pub count: i64,
    pub count_text: String,
    pub areas: Vec<(String, String, String)>,
}

#[derive(Template)]
#[template(path = "fields.html")]
pub struct FieldsPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub fields: Vec<FieldCard>,
}

async fn field_counts(st: &Shared) -> Result<Vec<(String, i64)>, sqlx::Error> {
    registry::field_counts(&st.db).await
}

fn count_in(fc: &[(String, i64)], id: &str) -> i64 {
    qed_core::read::stats::count_in(fc, id)
}

pub async fn fields_index(State(st): State<Shared>) -> Response {
    let r: PageResult = async {
        let fc = field_counts(&st).await?;
        let cards = fields::FIELDS
            .iter()
            .filter(|f| f.is_top())
            .map(|f| {
                let n = count_in(&fc, f.id);
                FieldCard {
                    name: f.name.into(),
                    href: format!("/f/{}", f.id),
                    blurb: f.blurb.into(),
                    count: n,
                    count_text: util::plural(n, "verified theorem", "verified theorems"),
                    areas: fields::areas(f.id)
                        .map(|a| (a.name.to_string(), format!("/f/{}", a.id), util::n(count_in(&fc, a.id))))
                        .collect(),
                }
            })
            .collect();
        let meta = Meta::new(&st, "/f", "Fields", "Verified Lean theorems by field: mathematics by area, physics and computer science. Areas come from each theorem's Lean module path.");
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Fields".to_string(), "/f".to_string())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [{"@type": "CollectionPage", "name": "Fields", "url": st.cfg.url("/f")}, breadcrumb_ld(&st, &crumbs)]}));
        Ok(html(&FieldsPage { meta, chrome: Chrome::new(&st, "fields", crumbs), fields: cards }, None))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/f"))
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    /// Continue after this row: the `next` cursor of the previous page.
    pub after: Option<String>,
}

#[derive(Template)]
#[template(path = "field.html")]
pub struct FieldPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub name: String,
    pub blurb: String,
    pub parent: Option<(String, String)>,
    pub count: String,
    pub total: i64,
    pub areas: Vec<(String, String, String)>,
    pub rows: Vec<Row>,
    pub first_page: Option<String>,
    pub next: Option<String>,
    pub later: bool,
}

pub async fn field(
    State(st): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<PageQuery>,
) -> Response {
    let path = format!("/f/{id}");
    let r: PageResult = async {
        let Some(f) = fields::field(&id) else {
            return Err(PageError::not_found(format!("QED has no field called {id}"), "The fields page lists every field and area."));
        };
        let ids = fields::matching_ids(f.id);
        let total = stats::field(&st.db, f.id).await?;
        let after = q.after.as_deref().and_then(theorems::RecentKey::decode);
        let filter = theorems::RecentFilter { fields: Some(ids.clone()), ..Default::default() };
        let rows = theorems::recent_page(&st.db, &filter, theorems::Sort::FirstVerified, after, PAGE + 1).await?;
        let more = rows.len() as i64 > PAGE;
        let rows: Vec<_> = rows.into_iter().take(PAGE as usize).collect();
        let next = if more { rows.last().and_then(|r| theorems::RecentKey::of(r, theorems::Sort::FirstVerified)).map(|k| format!("{path}?after={}", k.encode())) } else { None };
        let fc = field_counts(&st).await?;
        let areas: Vec<(String, String, String)> = if f.is_top() {
            fields::areas(f.id).map(|a| (a.name.to_string(), format!("/f/{}", a.id), util::n(count_in(&fc, a.id)))).collect()
        } else {
            vec![]
        };
        let parent = if f.is_top() { None } else { fields::field(f.top()).map(|p| (p.name.to_string(), format!("/f/{}", p.id))) };
        let mut crumbs = vec![("QED".to_string(), "/".to_string()), ("Fields".to_string(), "/f".to_string())];
        if let Some(p) = &parent {
            crumbs.push(p.clone());
        }
        crumbs.push((f.name.to_string(), path.clone()));
        let title = match &parent {
            Some(p) => format!("{} ({})", f.name, p.0),
            None => f.name.to_string(),
        };
        let mut meta = Meta::new(&st, &path, &title, &format!("{} {} verified by QED in {}.", f.blurb, util::plural(total, "theorem", "theorems"), f.name.to_lowercase()));
        // Later pages move as theorems are verified, so only the first page is indexed.
        if after.is_some() || total == 0 {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "CollectionPage", "name": title, "url": st.cfg.url(&path), "about": {"@type": "Thing", "name": f.name}},
            breadcrumb_ld(&st, &crumbs)]}));
        let page_view = FieldPage {
            meta,
            chrome: Chrome::new(&st, "fields", crumbs),
            name: f.name.into(),
            blurb: f.blurb.into(),
            parent,
            count: util::plural(total, "verified theorem", "verified theorems"),
            total,
            areas,
            rows: rows.iter().map(Row::from).collect(),
            first_page: after.is_some().then(|| path.clone()),
            next,
            later: after.is_some(),
        };
        Ok(html(&page_view, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}
