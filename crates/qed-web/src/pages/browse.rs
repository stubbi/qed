//! Browsing: projects (`/p`), sources (`/s`), fields (`/f`) and builds.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use qed_core::read::{fields, registry, theorems};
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
    pub after: Option<String>,
    pub ns: Option<String>,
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
    pub namespaces: Vec<(String, String, String)>,
    pub ns: Option<String>,
    pub rows: Vec<Row>,
    pub next: Option<String>,
    pub builds: Vec<BuildRow>,
    pub feed: String,
}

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
        let rows = theorems::by_project(&st.db, p.id, q.ns.as_deref(), q.after.as_deref(), PAGE + 1).await?;
        let more = rows.len() as i64 > PAGE;
        let rows: Vec<_> = rows.into_iter().take(PAGE as usize).collect();
        let base = format!("/p/{}", util::seg(&p.slug));
        let next = if more {
            rows.last().map(|r| {
                let mut u = format!("{base}?after={}", util::q(&r.name));
                if let Some(ns) = &q.ns {
                    u.push_str(&format!("&ns={}", util::q(ns)));
                }
                u
            })
        } else {
            None
        };
        let nss = theorems::namespaces(&st.db, p.id, 40).await?;
        let builds = registry::builds(&st.db, p.id, 10).await?;
        if as_md {
            let mut md = format!("# {}\n\n{}\n\n{} verified theorems. Source: {}.\n\n", p.name, p.description.clone().unwrap_or_default(), p.theorems, p.source_name);
            for r in &rows {
                md.push_str(&format!("- [{}]({}{}): `{}`\n", r.name, st.cfg.origin, util::slug_path(&r.slug), util::clip(r.type_text.as_deref().unwrap_or(""), 160)));
            }
            if let Some(n) = &next {
                md.push_str(&format!("\nNext page: {}{}\n", st.cfg.origin, n));
            }
            return Ok(markdown(md, &st.cfg.url(&base), None));
        }
        let paged = q.after.is_some() || q.ns.is_some();
        let title = match &q.ns {
            Some(ns) => format!("{}: theorems in {ns}", p.name),
            None => p.name.clone(),
        };
        let description = format!(
            "{} verified theorems from {}{}, checked by QED with six kernels. {}",
            util::n(p.theorems),
            p.name,
            p.latest_commit.as_deref().map(|c| format!(" at commit {}", util::short(c, 8))).unwrap_or_default(),
            p.description.clone().unwrap_or_default()
        );
        let mut meta = Meta::new(&st, &base, &title, &description);
        if paged {
            // Deeper pages and namespace filters canonicalise to themselves but stay out of the index.
            meta.canonical = st.cfg.url(&format!(
                "{base}{}",
                match (&q.ns, &q.after) {
                    (Some(ns), _) => format!("?ns={}", util::q(ns)),
                    _ => String::new(),
                }
            ));
            if q.after.is_some() {
                meta = meta.noindex();
            }
        }
        meta.markdown = Some(format!("{base}.md"));
        meta.feed = Some((format!("{}: recently verified", p.name), format!("{base}/feed.xml")));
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
            namespaces: nss.iter().map(|(ns, n)| (ns.clone(), format!("{base}?ns={}", util::q(ns)), util::n(*n))).collect(),
            ns: q.ns.clone(),
            rows: rows.iter().map(Row::from).collect(),
            next,
            builds: builds
                .iter()
                .map(|b| BuildRow {
                    href: format!("{base}/b/{}", b.commit),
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
    pub commit_href: Option<String>,
    pub toolchain: String,
    pub environment: String,
    pub packages: Vec<(String, String)>,
    pub runs: Vec<BuildRunRow>,
}

pub async fn build(
    State(st): State<Shared>,
    Path((slug, commit)): Path<(String, String)>,
) -> Response {
    let path = format!("/p/{}/b/{}", util::seg(&slug), util::seg(&commit));
    let r: PageResult = async {
        let Some(p) = registry::project(&st.db, &slug).await? else {
            return Err(PageError::not_found(
                format!("QED has no project called {slug}"),
                "Check the project's name on the projects page.",
            ));
        };
        let Some(b) = registry::build(&st.db, p.id, &commit).await? else {
            return Err(PageError::not_found(
                format!("QED has not built {} at {commit}", p.name),
                "The project page lists the commits QED has built.",
            ));
        };
        let runs = registry::build_runs(&st.db, b.id).await?;
        let base = format!("/p/{}", util::seg(&p.slug));
        let canonical = format!("{base}/b/{}", b.commit);
        let title = format!("{} at {}", p.name, util::short(&b.commit, 12));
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
            (util::short(&b.commit, 12), canonical.clone()),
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

/// The word and CSS class for a verification result.
pub fn result_word(r: &str) -> (&'static str, &'static str) {
    match r {
        "pass" => ("Passed", "pass"),
        "fail" => ("Failed", "fail"),
        "running" => ("Running", "run"),
        "queued" => ("Queued", "run"),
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
        "catalogue" => "Catalogue of problems",
        "feed" => "Feed",
        "submissions" => "Direct submissions",
        "repository" => "Repository",
        _ => "Source",
    }
}

pub async fn sources(State(st): State<Shared>) -> Response {
    let r: PageResult = async {
        let ss = registry::sources(&st.db).await?;
        let meta = Meta::new(&st, "/s", "Sources", "Where QED's candidates come from: libraries, catalogues of problems, feeds and direct submissions. Each source is listed with what QED has verified from it so far.");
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
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_verified_at));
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
    let ids = fields::matching_ids(id);
    fc.iter()
        .filter(|(f, _)| ids.contains(f))
        .map(|(_, n)| *n)
        .sum()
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
    pub page: Option<i64>,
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
    pub prev: Option<String>,
    pub next: Option<String>,
    pub page: i64,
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
        let total = theorems::count_by_fields(&st.db, &ids).await?;
        let page = q.page.unwrap_or(1).max(1);
        let rows = theorems::by_fields(&st.db, &ids, PAGE, (page - 1) * PAGE).await?;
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
        if page > 1 {
            meta.canonical = st.cfg.url(&format!("{path}?page={page}"));
            meta.title = format!("{title}, page {page} · QED");
        }
        if total == 0 {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "CollectionPage", "name": title, "url": st.cfg.url(&path), "about": {"@type": "Thing", "name": f.name}},
            breadcrumb_ld(&st, &crumbs)]}));
        let pages = (total + PAGE - 1) / PAGE;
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
            prev: (page > 1).then(|| if page == 2 { path.clone() } else { format!("{path}?page={}", page - 1) }),
            next: (page < pages).then(|| format!("{path}?page={}", page + 1)),
            page,
        };
        Ok(html(&page_view, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}
