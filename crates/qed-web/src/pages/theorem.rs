//! The theorem page: `/{address}/{Lean.Name}` (`qed_core::address::theorem_path`).

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use qed_core::read::kernels;
use qed_core::read::theorems::{self, TheoremDetail, TheoremLink};
use qed_core::read::{fields, is_standard_axiom};

use super::{
    Chrome, Mark, Meta, PageError, PageResult, breadcrumb_ld, html, markdown, marks, strip_html,
    wants_markdown,
};
use crate::render;
use crate::state::Shared;
use crate::util::{self, esc};
use uuid::Uuid;

/// The tab of a theorem page, from `?tab=`. Tabs are views of one page: each has the theorem's
/// address as its canonical, so search engines see one entry per theorem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Statement,
    Runs,
    Uses,
    UsedBy,
    Discussion,
}

impl Tab {
    /// The tab a query string names: `tab=runs`, `tab=used-by`. Anything else is the Statement.
    pub fn from_query(query: Option<&str>) -> Tab {
        let value = query
            .unwrap_or("")
            .split('&')
            .find_map(|kv| kv.strip_prefix("tab="))
            .unwrap_or("");
        match value {
            "runs" => Tab::Runs,
            "uses" => Tab::Uses,
            "used-by" => Tab::UsedBy,
            "discussion" => Tab::Discussion,
            _ => Tab::Statement,
        }
    }
}

/// One run of the theorem, as the Runs tab lists it.
pub struct RunRow {
    pub href: String,
    pub short: String,
    pub title: String,
    pub date: String,
    pub date_iso: String,
    pub date_title: String,
    pub result: String,
    pub result_class: &'static str,
    pub env: String,
    /// One small square per counted kernel.
    pub strip: String,
    pub kernels: String,
    pub commit: String,
    pub duration: String,
    pub note: String,
    pub is_latest: bool,
}

/// The newest run of the theorem, as the bar on top of the statement shows it. It may have failed
/// while the record still rests on an earlier passing run.
pub struct LatestRun {
    pub result_text: String,
    pub result_class: &'static str,
    /// "2 of 2 kernels accepted · 5 advisory".
    pub kernels_line: String,
    pub run_href: String,
    pub run_short: String,
    pub when: String,
    pub when_title: String,
    pub when_iso: String,
    /// "3 runs", or "50+ runs" when there are more than the tab shows.
    pub runs_label: String,
}

/// One citation of the record in four formats, all from the same facts. With a DOI each carries
/// it, and the BibTeX key is its suffix; without one they cite the canonical URL.
pub struct Citation {
    pub bibtex: String,
    pub apa: String,
    pub ris: String,
    pub csl: String,
}

/// The facts a citation is made of.
pub struct CiteFacts<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub author: &'a str,
    pub howpublished: &'a str,
    pub note: &'a str,
    pub year: &'a str,
    pub doi: Option<&'a str>,
    pub url: &'a str,
}

impl Citation {
    pub fn new(f: &CiteFacts) -> Citation {
        // A BibTeX key ends at a comma or a brace, and `%` starts a comment: only plain
        // characters stay.
        let key: String = match f.doi {
            Some(d) => d.rsplit('/').next().unwrap_or(d),
            None => f.key,
        }
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
        let link = match f.doi {
            Some(d) => format!("https://doi.org/{d}"),
            None => f.url.to_string(),
        };
        let doi_line = f
            .doi
            .map(|d| format!("  doi          = {{{d}}},\n"))
            .unwrap_or_default();
        let bibtex = format!(
            "@misc{{{key},\n  title        = {{{{{}}}}},\n  author       = {{{{{}}}}},\n  howpublished = {{{}}},\n  note         = {{{}}},\n  year         = {{{}}},\n{doi_line}  url          = {{{}}}\n}}",
            render::tex(f.title),
            render::tex(f.author),
            render::tex(f.howpublished),
            render::tex(f.note),
            f.year,
            f.url
        );
        let year = if f.year.is_empty() { "n.d." } else { f.year };
        let apa = format!(
            "{}. ({year}). {} [Lean 4 theorem]. QED. {link}",
            f.author, f.title
        );
        let mut ris = format!(
            "TY  - COMP\nTI  - {}\nAU  - {}\nPY  - {}\nPB  - QED\nN1  - {}\n",
            f.title, f.author, f.year, f.note
        );
        if let Some(d) = f.doi {
            ris.push_str(&format!("DO  - {d}\n"));
        }
        ris.push_str(&format!("UR  - {}\nER  - ", f.url));
        let mut csl = serde_json::json!({
            "id": key,
            "type": "software",
            "title": f.title,
            "author": [{"literal": f.author}],
            "publisher": "QED",
            "note": f.note,
            "URL": f.url,
        });
        if let Ok(y) = f.year.parse::<i32>() {
            csl["issued"] = serde_json::json!({"date-parts": [[y]]});
        }
        if let Some(d) = f.doi {
            csl["DOI"] = serde_json::json!(d);
        }
        Citation {
            bibtex,
            apa,
            ris,
            csl: serde_json::to_string_pretty(&csl).unwrap_or_default(),
        }
    }
}

/// The Reproduce menu: one-line commands with the project's own tools, and the check of QED's
/// record with the hash it should print.
pub struct Repro {
    pub lake: Vec<String>,
    pub record: String,
    pub expect: Option<String>,
}

pub struct LinkView {
    pub href: String,
    /// `cond` for a conditional record, for the colour of its square.
    pub class: &'static str,
    /// The name, as "Disproof of …" for a disproof.
    pub name_html: String,
    pub statement: String,
    /// "Verified", "Verified, conditional" or "Disproof verified", with the date beside it.
    pub status: &'static str,
    pub date: String,
    pub date_iso: String,
}

pub struct Pkg {
    pub name: String,
    pub rev: String,
    pub short: String,
    pub href: Option<String>,
}

/// A definition the theorem uses.
pub struct DefView {
    pub name: String,
    pub kind: String,
    pub statement: String,
    pub href: Option<String>,
}

/// An axiom outside the standard three: its statement when the run declared it, and what it means
/// when QED knows (`read::axiom_meaning`).
pub struct AxiomView {
    pub name: String,
    pub statement: Option<String>,
    pub meaning: Option<&'static str>,
}

/// One model review, in the words docs/reviews.md allows.
pub struct ReviewView {
    pub who: String,
    pub says: &'static str,
    pub summary: String,
    pub prompt: String,
    pub date: String,
}

#[derive(Template)]
#[template(path = "theorem.html")]
pub struct TheoremPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub tab: Tab,
    /// The theorem's address, which every tab link starts from.
    pub path: String,
    /// `project/Lean.Name`, for the discussion form and the fork link.
    pub slug: String,
    pub discussions: Vec<super::discussion::ThreadRow>,
    /// The tab counts: a number, or "50+" past what the tab shows.
    pub runs_n: String,
    pub discussions_n: String,
    pub name: String,
    pub name_html: String,
    /// The breadcrumb: the owner, the repository and the directory, each with its page on QED.
    pub crumbs: Vec<(String, Option<String>)>,
    /// "Verified", "Conditional", "Disproof verified" or "Conditional disproof".
    pub pill: &'static str,
    /// The first paragraph of the docstring, as plain text.
    pub title: Option<String>,
    /// The first paragraph of the docstring, rendered.
    pub title_html: Option<String>,
    pub conditional: bool,
    pub fixture: bool,
    /// The repository's owner and their page, when the repository is on GitHub.
    pub owner: Option<(String, String)>,
    /// The repository's name and its project's page on QED.
    pub repo: (String, String),
    pub verified_on: String,
    pub verified_iso: String,
    pub first_verified: String,
    pub first_iso: String,
    pub first_title: String,
    /// The day of the latest passing run, when it is not the day of the first.
    pub rechecked: Option<(String, String, String)>,
    pub statement_html: String,
    pub statement_text: String,
    /// The whole docstring, rendered, when it says more than its first paragraph.
    pub doc_html: Option<String>,
    pub marks: Vec<Mark>,
    /// What the run took as given under its own modules, when it took a library's compiled
    /// modules as given (ADR 0058, ADR 0048).
    pub library_note: Option<String>,
    /// A disproof: the record refutes the statement its name refers to.
    pub disproof: bool,
    pub axioms: Vec<String>,
    pub other_axioms: Vec<String>,
    pub axiom_views: Vec<AxiomView>,
    pub toolchain: String,
    /// "Lean 4.36.0".
    pub lean: String,
    pub packages: Vec<Pkg>,
    pub commit: Option<String>,
    pub commit_short: String,
    pub run_href: Option<String>,
    pub latest: Option<LatestRun>,
    pub runs: Vec<RunRow>,
    pub module: Option<String>,
    /// "QedRegistryFinal · line 5", over the statement.
    pub module_line: Option<String>,
    pub fields: Vec<(String, String)>,
    /// External links to the source at the verified commit: its label and address.
    pub sources: Vec<(String, String)>,
    pub deps: Vec<LinkView>,
    pub deps_other: Vec<String>,
    pub deps_other_more: usize,
    /// Definitions it uses, from the same run, with their source at the verified commit.
    pub definitions: Vec<DefView>,
    /// Statement modules the latest run reused (ADR 0023): the module, the short attestation
    /// SHA-256 of the run that compiled it, and that run's page.
    pub reused: Vec<(String, String, Option<String>)>,
    pub dependents: Vec<LinkView>,
    pub dependents_total: i64,
    pub related: Vec<LinkView>,
    pub licence: Option<String>,
    /// The licence file at the commit, for a published item (ADR 0045).
    pub licence_href: Option<String>,
    /// Who the repository credits, as it records it.
    pub credit: Option<String>,
    /// Contributors a verification client reported for a published item (ADR 0045): each handle
    /// and the page of the account that claimed it, if one did.
    pub reported_credit: Vec<(String, Option<String>)>,
    /// Who reported them.
    pub reported_by: String,
    /// The repository's notice at the commit, for a published item: its path and text.
    pub notice: Option<(String, String)>,
    /// The record's DOI, once registered.
    pub doi: Option<String>,
    /// Model reviews of the statement, shown apart from the verdict (ADR 0001).
    pub reviews: Vec<ReviewView>,
    pub reviews_agree: Option<bool>,
    pub citation: Citation,
    pub url: String,
    pub badge_url: String,
    pub badge_alt: &'static str,
    pub badge_md: String,
    pub badge_html: String,
    pub check: String,
    pub repro: Repro,
    pub api_href: String,
    pub md_href: String,
}

impl TheoremPage {
    /// The address of a tab.
    pub fn tab_href(&self, tab: &str) -> String {
        if tab == "statement" {
            self.path.clone()
        } else {
            format!("{}?tab={tab}", self.path)
        }
    }
    /// Whether the axioms are only the standard three, if any.
    pub fn standard_axioms(&self) -> bool {
        self.other_axioms.is_empty()
    }
}

#[derive(Template)]
#[template(path = "theorem_unlisted.html")]
pub struct UnlistedPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub name: String,
    pub owner: Option<(String, String)>,
    /// The repository's name and its project's page on QED.
    pub repo: (String, String),
    pub status: String,
    pub run_href: Option<String>,
    pub run_date: Option<String>,
    pub reason: Option<String>,
}

/// `/t/{project}/{name}`, the old address of a theorem page, and its `.md`: moves to the
/// theorem's address (`qed_core::address::theorem_path`).
pub async fn moved_from_slug(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
) -> Response {
    let path = format!("/t/{}/{}", util::seg(&project), util::seg(&name));
    let mut found = theorems::address_of_slug(&st.db, &format!("{project}/{name}"))
        .await
        .map(|f| f.map(|f| (f, false)));
    if let (Ok(None), Some(stem)) = (&found, name.strip_suffix(".md")) {
        found = theorems::address_of_slug(&st.db, &format!("{project}/{stem}"))
            .await
            .map(|f| f.map(|f| (f, true)));
    }
    match found {
        Ok(Some(((address, name), md))) => {
            let mut to = qed_core::address::theorem_path(&address, &name);
            if md {
                to.push_str(".md");
            }
            crate::moved(&to)
        }
        Ok(None) => match missing(&st, &project, &name).await {
            Ok(e) | Err(e) => e.render(&st, &path),
        },
        Err(e) => PageError::Db(e).render(&st, &path),
    }
}

/// The page of theorem `name` in the project at `address`, and its Markdown at `{name}.md`.
pub async fn at_address(
    st: &Shared,
    project_id: Uuid,
    address: &str,
    name: &str,
    headers: &HeaderMap,
    query: Option<&str>,
) -> Response {
    let path = qed_core::address::theorem_path(address, name);
    match inner(
        st,
        project_id,
        address,
        name,
        headers,
        Tab::from_query(query),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => e.render(st, &path),
    }
}

/// The theorem at a page path (`/{address}/{name}`, without `.md`), whatever its status, in
/// any spelling of its owner and repository: for its picture and its badge.
pub async fn at_path(st: &Shared, path: &str) -> Result<Option<TheoremDetail>, sqlx::Error> {
    let Some(segments) = util::segments(path) else {
        return Ok(None);
    };
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match qed_core::read::resolve::resolve(&st.db, &parts).await? {
        Some(qed_core::read::resolve::Resolved::Theorem {
            project_id, name, ..
        }) => theorems::detail_by_project(&st.db, project_id, &name).await,
        _ => Ok(None),
    }
}

/// The not-found page of a theorem QED does not have, with the names nearest to it.
async fn missing(st: &Shared, project: &str, name: &str) -> Result<PageError, PageError> {
    let filters = qed_core::read::search::Filters::default();
    let typed: String = name
        .chars()
        .take(qed_core::read::search::QUERY_CHARS)
        .collect();
    let near = qed_core::read::search::search(&st.db, &typed, &filters, None, 3).await?;
    let mut links: Vec<(String, String)> = near
        .rows
        .iter()
        .map(|r| {
            (
                format!("{} in {}", r.name, r.project_name),
                qed_core::address::theorem_path(&r.project_address, &r.name),
            )
        })
        .collect();
    links.push((
        format!("Search for {name}"),
        format!("/explore?q={}", util::q(name)),
    ));
    Ok(PageError::not_found_near(
        format!("QED has no theorem {name} in {project}"),
        "Only theorems that QED verified have pages. Check the spelling of the Lean name. These are the closest names QED has.",
        links,
    ))
}

async fn inner(
    st: &Shared,
    project_id: Uuid,
    address: &str,
    name: &str,
    headers: &HeaderMap,
    tab: Tab,
) -> PageResult {
    let mut as_markdown = wants_markdown(headers);
    let mut found = theorems::detail_by_project(&st.db, project_id, name).await?;
    if found.is_none()
        && let Some(stem) = name.strip_suffix(".md")
    {
        found = theorems::detail_by_project(&st.db, project_id, stem).await?;
        as_markdown = found.is_some();
    }
    let Some(t) = found else {
        return Err(missing(st, address, name).await?);
    };
    let listed = t.status == "verified" || t.status == "conditional";
    if !listed {
        let library_without_basis = t.status == "unchecked"
            && crate::library::of_run(&st.db, t.packages.as_ref(), t.verification_id, true).await?
                == qed_core::read::verifications::RunLibrary::WithoutBasis;
        return Ok(unlisted(st, &t, library_without_basis));
    }
    let mut page = build(st, &t).await?;
    page.tab = tab;
    if as_markdown {
        return Ok(markdown(
            theorem_markdown(st, &t, &page),
            &page.meta.canonical,
            None,
        ));
    }
    Ok(html(&page, None))
}

fn unlisted(st: &Shared, t: &TheoremDetail, library_without_basis: bool) -> Response {
    let path = qed_core::address::theorem_path(&t.project_address, &t.name);
    let status = match t.status.as_str() {
        "failed" => match (&t.last_verified_at, &t.finished_at) {
            (Some(passed), Some(failed)) if t.first_verified_at.is_some() => format!(
                "QED verified it on {}. A re-check of the same source in the same environment on {} did not pass, so QED no longer lists it.",
                util::when(passed),
                util::when(failed)
            ),
            _ => "Its latest verification did not pass, so QED does not list it.".to_string(),
        },
        "open" => "An open statement: its proof is sorry. Lean's kernels accept it with sorry, so the statement is well formed, but nothing proves it yet.".to_string(),
        "incomplete" => "Its proof uses sorry, so QED does not list it.".to_string(),
        "unchecked" if library_without_basis => crate::library::UNCHECKED_PAGE.to_string(),
        "unchecked" => {
            "Fewer kernels accepted it than QED's listing rule needs, so QED does not list it."
                .to_string()
        }
        _ => "It has not been verified yet, so QED does not list it.".to_string(),
    };
    let meta = Meta::new(
        st,
        &path,
        &format!("{} (not listed)", t.name),
        &format!("{} in {} is not listed. {}", t.name, t.project_name, status),
    )
    .noindex();
    let page = UnlistedPage {
        meta,
        chrome: Chrome::new(st, "explore"),
        name: t.name.clone(),
        owner: qed_core::read::owners::of(t.project_repo_url.as_deref()),
        repo: (
            super::repository(&t.project_name, t.project_repo_url.as_deref()),
            qed_core::address::project_path(&t.project_address),
        ),
        status,
        run_href: t.verification_id.map(qed_core::address::run_path),
        run_date: t.finished_at.as_ref().map(util::when),
        reason: t.verification_reason.clone(),
    };
    html(&page, Some("noindex, follow"))
}

fn link_view(l: &TheoremLink) -> LinkView {
    let disproof = qed_core::read::is_disproof(l.polarity.as_deref());
    let conditional = l.status == "conditional";
    let at = l.first_verified_at.or(l.last_verified_at);
    LinkView {
        href: qed_core::address::theorem_path(&l.project_address, &l.name),
        class: if conditional { "cond" } else { "" },
        name_html: if disproof {
            format!("Disproof of {}", super::name_html(&l.name))
        } else {
            super::name_html(&l.name)
        },
        statement: util::clip(
            super::list_statement(l.type_text.as_deref().unwrap_or("")),
            120,
        ),
        status: match (disproof, conditional) {
            (true, true) => "Disproof verified, conditional",
            (true, false) => "Disproof verified",
            (false, true) => "Verified, conditional",
            (false, false) => "Verified",
        },
        date: at.as_ref().map(util::day).unwrap_or_default(),
        date_iso: at.as_ref().map(util::rfc3339).unwrap_or_default(),
    }
}

/// Build the page's view model. Shared with the markdown form.
pub async fn build(st: &Shared, t: &TheoremDetail) -> Result<TheoremPage, PageError> {
    let library =
        crate::library::of_run(&st.db, t.packages.as_ref(), t.verification_id, false).await?;
    let library_note =
        crate::library::listed_note(t.environment_id.as_deref().unwrap_or_default(), &library);
    let (reported_credit, published_from) = match t.candidate_id {
        Some(c) => crate::api::published(st, c).await?,
        None => (Vec::new(), None),
    };
    let path = qed_core::address::theorem_path(&t.project_address, &t.name);
    let uses = t.uses.clone().unwrap_or_default();
    let dep_links = theorems::by_names(&st.db, &uses, t.project_id).await?;
    let mut links: HashMap<String, String> = HashMap::new();
    for l in &dep_links {
        if l.name != t.name {
            links.insert(
                l.name.clone(),
                qed_core::address::theorem_path(&l.project_address, &l.name),
            );
        }
    }
    let kind = t.kind.clone().unwrap_or_else(|| "theorem".into());
    let disproof = qed_core::read::is_disproof(t.polarity.as_deref());
    let heading = render::record_title(&t.name, t.polarity.as_deref());
    let statement_text = render::record_statement(
        &kind,
        &t.name,
        t.declaration_name.as_deref(),
        t.type_text.as_deref().unwrap_or(""),
        t.polarity.as_deref(),
    );
    let statement_html = render::link_statement(&statement_text, &links, &uses);
    let kernels_json = t.kernels.clone().unwrap_or(serde_json::Value::Null);
    let mk = marks(&kernels_json);
    let axioms = t.axioms.clone().unwrap_or_default();
    let other_axioms: Vec<String> = axioms
        .iter()
        .filter(|a| !is_standard_axiom(a))
        .cloned()
        .collect();
    let conditional = t.status == "conditional";
    let (dependents, dependents_total) = theorems::dependents(&st.db, &t.name, 24).await?;
    let pair = t.candidate_kind.as_deref() == Some("pair") || t.polarity.is_some();
    // Every pair's solution is compiled as one module, so a pair's module relates it to nothing.
    let module = t.module.as_deref().filter(|_| !pair);
    let related = theorems::related(&st.db, t.id, &t.name, module, 8).await?;
    let mut runs = theorems::runs_limited(
        &st.db,
        t.project_id,
        &t.name,
        t.verification_id,
        pair,
        RUNS_SHOWN as i64 + 1,
    )
    .await?;
    let runs_n = count_label(runs.len(), RUNS_SHOWN);
    runs.truncate(RUNS_SHOWN);
    let latest_hash = t.type_sha256.clone();
    let ids: Vec<uuid::Uuid> = runs.iter().map(|r| r.verification_id).collect();
    let histories: std::collections::HashMap<uuid::Uuid, super::run::History> =
        qed_core::read::verifications::contexts(&st.db, &ids)
            .await?
            .iter()
            .map(|c| (c.id, super::run::History::of(c)))
            .collect();
    let run_rows: Vec<RunRow> = runs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let rm = marks(&r.kernels);
            let (label, cls) = super::run::result_word(&r.result);
            let mut note = String::new();
            if let (Some(a), Some(b)) = (&r.type_sha256, &latest_hash)
                && a != b
            {
                note = "Statement differed from the current one".into();
            }
            if r.fixture {
                note = if note.is_empty() {
                    "Development fixture".into()
                } else {
                    format!("{note}. Development fixture")
                };
            }
            let counted: Vec<Mark> = rm.iter().filter(|m| m.counts).cloned().collect();
            let tally = kernels::tally(&kernels::from_json(&r.kernels));
            RunRow {
                href: qed_core::address::run_path(r.verification_id),
                short: util::short(&r.verification_id.simple().to_string(), 7),
                title: super::run::run_title(
                    histories
                        .get(&r.verification_id)
                        .unwrap_or(&super::run::History::Unknown),
                    r.toolchain.as_deref().unwrap_or(""),
                    r.commit.is_some(),
                    &r.result,
                    r.reason.as_deref(),
                ),
                date: util::day(&r.finished_at),
                date_iso: util::rfc3339(&r.finished_at),
                date_title: util::when(&r.finished_at),
                result: label.into(),
                result_class: cls,
                env: r
                    .toolchain
                    .as_deref()
                    .map(util::lean_version)
                    .unwrap_or_else(|| r.environment_id.clone().unwrap_or_default()),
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
                note,
                is_latest: i == 0,
            }
        })
        .collect();
    let latest = runs.first().zip(run_rows.first()).map(|(r, row)| {
        let tally = kernels::tally(&kernels::from_json(&r.kernels));
        let mut kernels_line = format!("{} of {} kernels accepted", tally.accepted, tally.counted);
        if tally.advisory > 0 {
            kernels_line.push_str(&format!(" · {} advisory", tally.advisory));
        }
        let declined = kernels::from_json(&r.kernels)
            .iter()
            .filter(|k| k.verdict == kernels::Verdict::Declined)
            .count();
        if declined > 0 {
            kernels_line.push_str(&format!(" · {declined} declined an axiom"));
        }
        LatestRun {
            result_text: row.result.clone(),
            result_class: row.result_class,
            kernels_line,
            run_href: row.href.clone(),
            run_short: row.short.clone(),
            when: util::day(&r.finished_at),
            when_title: row.date_title.clone(),
            when_iso: row.date_iso.clone(),
            runs_label: format!("{runs_n} run{}", if runs.len() == 1 { "" } else { "s" }),
        }
    });
    let deps: Vec<LinkView> = dep_links
        .iter()
        .filter(|l| l.name != t.name)
        .map(link_view)
        .collect();
    let linked: Vec<&str> = dep_links.iter().map(|l| l.name.as_str()).collect();
    let mut deps_other: Vec<String> = uses
        .iter()
        .filter(|u| !linked.contains(&u.as_str()) && *u != &t.name && !is_noise(u))
        .cloned()
        .collect();
    // An axiom it rests on has its own row under Axioms.
    deps_other.retain(|n| !other_axioms.contains(n));
    let definitions: Vec<DefView> = match t.verification_id {
        Some(v) => theorems::definitions(&st.db, v, &deps_other, 30)
            .await?
            .into_iter()
            .map(|d| {
                let href = match (&t.repository(), &t.commit(), &d.file, &d.module) {
                    (Some(r), Some(c), Some(f), _) => {
                        util::source_url(r, c, &t.repo_file(f), d.line)
                    }
                    (Some(r), Some(c), None, Some(m)) => {
                        util::source_url(r, c, &t.repo_file(&util::module_file(m)), d.line)
                    }
                    _ => None,
                };
                DefView {
                    statement: crate::render::lean_statement(&d.kind, &d.name, &d.type_text),
                    name: d.name,
                    kind: d.kind,
                    href,
                }
            })
            .collect(),
        None => vec![],
    };
    deps_other.retain(|n| !definitions.iter().any(|d| &d.name == n));
    let declared_axioms = match t.verification_id {
        Some(v) if !other_axioms.is_empty() => {
            theorems::definitions(&st.db, v, &other_axioms, 30).await?
        }
        _ => vec![],
    };
    let parents: Vec<String> = other_axioms
        .iter()
        .filter_map(|a| qed_core::read::native_decide_parent(a).map(str::to_string))
        .collect();
    let parent_rows = match t.verification_id {
        Some(v) => theorems::lines_using(&st.db, v, &parents, &other_axioms).await?,
        None => vec![],
    };
    let axiom_views: Vec<AxiomView> = other_axioms
        .iter()
        .map(|a| {
            let d = declared_axioms
                .iter()
                .find(|d| &d.name == a && d.kind == "axiom");
            let parent = qed_core::read::native_decide_parent(a).and_then(|p| {
                parent_rows
                    .iter()
                    .find(|(n, _, _)| n == p)
                    .map(|(_, line, uses)| (*line, *uses))
            });
            AxiomView {
                name: a.clone(),
                statement: d.map(|d| crate::render::lean_statement(&d.kind, &d.name, &d.type_text)),
                meaning: qed_core::read::axiom_meaning(
                    a,
                    d.map(|d| qed_core::read::AxiomSource {
                        statement: &d.type_text,
                        line: d.line,
                        parent,
                    }),
                ),
            }
        })
        .collect();
    let deps_other_more = deps_other.len().saturating_sub(60);
    deps_other.truncate(60);
    // Only a pair's run builds challenge modules, so only a pair's can have reused one.
    let reused: Vec<(String, String, Option<String>)> = match t.verification_id {
        // A pair's record has a polarity; a project's theorem has none.
        Some(v) if t.kind.as_deref() == Some("pair") || t.polarity.is_some() => {
            qed_core::read::verifications::reused_modules(&st.db, v).await?
        }
        _ => vec![],
    }
    .into_iter()
    .map(|m| {
        (
            m.module,
            m.attestation_sha256.chars().take(12).collect(),
            m.verification.map(qed_core::address::run_path),
        )
    })
    .collect();
    let pair_files: Vec<(String, String, Option<String>)> =
        match (&t.candidate_upstream, t.repository(), t.commit()) {
            (Some(up), Some(r), Some(c)) => [
                ("Statement file", "statement_path"),
                ("Proof file", "proof_path"),
            ]
            .iter()
            .filter_map(|(label, key)| {
                let path = up.get(*key)?.as_str()?.to_string();
                Some((
                    label.to_string(),
                    path.clone(),
                    util::source_url(&r, &c, &path, None),
                ))
            })
            .collect(),
            _ => vec![],
        };
    let packages = packages_of(t.packages.as_ref());
    let toolchain = t.toolchain.clone().unwrap_or_default();
    let commit = t.commit();
    let repo = t.repository();
    // A pair read from a repository: its proof file there. The declaration's own file and line
    // are those of the module QED compiled, which the repository does not have.
    let proof_path = t
        .candidate_upstream
        .as_ref()
        .and_then(|u| u.get("proof_path"))
        .and_then(|p| p.as_str())
        .map(String::from);
    let (file, line) = match proof_path {
        Some(p) => (Some(p), None),
        None => (
            t.file
                .clone()
                .or_else(|| t.module.as_deref().map(util::module_file))
                .map(|f| t.repo_file(&f)),
            t.line,
        ),
    };
    let source_link = match (&repo, &commit, &file) {
        (Some(r), Some(c), Some(f)) => util::source_url(r, c, f, line),
        _ => None,
    };
    let on = |href: &str| {
        if href.starts_with("https://github.com/") {
            " on GitHub"
        } else {
            ""
        }
    };
    let sources: Vec<(String, String)> = if pair_files.is_empty() {
        source_link
            .map(|h| (format!("Source{}", on(&h)), h))
            .into_iter()
            .collect()
    } else {
        pair_files
            .iter()
            .filter_map(|(label, _, h)| {
                h.as_ref().map(|h| (format!("{label}{}", on(h)), h.clone()))
            })
            .collect()
    };
    let module_line = match (&t.module, line) {
        (Some(m), Some(l)) if !pair => Some(format!("{m} · line {l}")),
        (Some(m), None) if !pair => Some(m.clone()),
        _ => None,
    };
    let module_field = t
        .module
        .as_deref()
        .and_then(fields::field_for_module)
        .or_else(|| t.fields.first().map(|s| s.as_str()))
        .and_then(fields::field)
        .map(|f| (f.name.to_string(), format!("/explore?field={}", f.id)));
    let mut field_chips: Vec<(String, String)> = t
        .fields
        .iter()
        .filter_map(|id| fields::field(id))
        .map(|f| (f.name.to_string(), format!("/explore?field={}", f.id)))
        .collect();
    if field_chips.is_empty()
        && let Some(f) = &module_field
    {
        field_chips.push(f.clone());
    }
    let verified_on = util::day_opt(&t.last_verified_at);
    let url = st.cfg.url(&path);
    let year = t
        .last_verified_at
        .map(|d| d.format("%Y").to_string())
        .unwrap_or_default();
    let commit_short = commit
        .as_deref()
        .map(|c| util::short(c, 7))
        .unwrap_or_default();
    let pair = t.candidate_kind.as_deref() == Some("pair");
    let where_text = match (&t.module, pair) {
        (Some(m), false) => format!("module {m}"),
        (_, true) => "challenge and solution files".into(),
        _ => "project".into(),
    };
    let key = format!("qed:{}:{}", t.project_slug, t.name);
    let condition = if conditional {
        format!(", conditional on {}", other_axioms.join(", "))
    } else {
        String::new()
    };
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) => (
            qed_core::read::trust::theorem_doi(&st.db, t.id, h).await?,
            qed_core::read::trust::model_reviews(&st.db, t.id, h).await?,
        ),
        _ => (None, vec![]),
    };
    let author = format!("{} contributors", t.project_name);
    let howpublished = format!(
        "Lean 4 theorem in {}, {}, commit {}",
        t.project_name, where_text, commit_short
    );
    let note = format!(
        "Verified by QED on {}{condition}, verification {}. QED checked the Lean statement only.",
        t.last_verified_at
            .as_ref()
            .map(util::iso_day)
            .unwrap_or_default(),
        t.verification_id.map(|v| v.to_string()).unwrap_or_default(),
    );
    let citation = Citation::new(&CiteFacts {
        key: &key,
        title: &heading,
        author: &author,
        howpublished: &howpublished,
        note: &note,
        year: &year,
        doi: doi.as_deref(),
        url: &url,
    });
    let badge_url = st.cfg.url(&format!("/badge{path}.svg"));
    let badge_alt = if disproof {
        "Disproof verified by QED"
    } else if conditional {
        "Verified by QED, conditional"
    } else {
        "Verified by QED"
    };
    let badge_md = format!("[![{badge_alt}]({badge_url})]({url})");
    let badge_html = format!(
        "<a href=\"{url}\"><img src=\"{badge_url}\" alt=\"{badge_alt}\" height=\"20\"></a>"
    );
    let check = check_commands(st, t, &toolchain, pair);
    let repro = repro(st, t, pair);
    // The docstring's first paragraph is the page's description line, in the author's words.
    let first_para = t
        .title
        .clone()
        .or_else(|| {
            t.docstring
                .as_deref()
                .and_then(|d| d.trim().split("\n\n").next())
                .map(str::to_string)
        })
        .filter(|p| !p.trim().is_empty());
    let title_text = first_para
        .as_deref()
        .map(|p| util::clip(&util::doc_plain(p), 400));
    // The whole docstring is shown below the statement only when it says more than that line.
    let doc_adds = t.docstring.as_deref().is_some_and(|d| {
        !d.trim().is_empty()
            && first_para.as_deref().map(util::doc_plain) != Some(util::doc_plain(d))
    });
    let crumbs = vec![
        ("QED".to_string(), "/".to_string()),
        ("Explore".to_string(), "/explore".to_string()),
        (heading.clone(), path.clone()),
    ];
    // Facts first: the name, where it lives, the status and the date. The Lean statement fills
    // what is left of the length search results show: 17 characters of label, one of ellipsis.
    let mut description = format!(
        "{} in {}, verified by QED on {}.",
        heading, t.project_name, verified_on
    );
    if t.status == "conditional" {
        description.push_str(&format!(" Conditional on {}.", other_axioms.join(", ")));
    }
    let room = super::DESCRIPTION_MAX.saturating_sub(description.chars().count() + 18);
    if let Some(ty) = t.type_text.as_deref().filter(|_| room >= 30) {
        description.push_str(&format!(" Lean statement: {}", util::clip(ty, room)));
    }
    let mut meta = Meta::new(st, &path, &heading, &description).in_context(&t.project_name);
    meta.og_type = "article";
    meta.og_image = st.cfg.url(&format!("/og{path}.png"));
    meta.og_image_alt = format!(
        "QED. {} in {}, verified on {}.",
        heading, t.project_name, verified_on
    );
    meta.markdown = Some(format!("{path}.md"));
    let ld = serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": ["CreativeWork", "SoftwareSourceCode"],
                "@id": format!("{url}#theorem"),
                "name": heading,
                "headline": heading,
                "description": description,
                "url": url,
                "programmingLanguage": {"@type": "ComputerLanguage", "name": "Lean 4", "url": "https://lean-lang.org"},
                "text": statement_text,
                "codeRepository": repo,
                "license": t.project_licence.as_ref().map(|l| format!("https://spdx.org/licenses/{l}.html")),
                "dateModified": t.last_verified_at.as_ref().map(util::rfc3339),
                "datePublished": t.first_verified_at.as_ref().map(util::rfc3339),
                "about": module_field.as_ref().map(|f| serde_json::json!({"@type": "Thing", "name": f.0})),
                "subjectOf": t.verification_id.map(|v| serde_json::json!({"@type": "CreativeWork", "name": format!("QED verification {v}"), "url": st.cfg.url(&qed_core::address::run_path(v))})),
                "identifier": doi.as_ref().map(|d| format!("https://doi.org/{d}")),
                "isAccessibleForFree": true
            },
            breadcrumb_ld(st, &crumbs)
        ]
    });
    let mut meta = meta.ld(ld);
    meta.dc_identifier = doi.as_ref().map(|d| format!("https://doi.org/{d}"));
    let reviews_agree = qed_core::read::trust::agree(&reviews);
    let reviews: Vec<ReviewView> = reviews
        .iter()
        .map(|r| ReviewView {
            who: format!("{} {} ({})", r.provider, r.model, r.model_version),
            says: r.says(),
            summary: r.summary(),
            prompt: r.prompt_version.clone(),
            date: util::day(&r.completed_at),
        })
        .collect();
    let listed = qed_core::read::registry::repository_projects(&st.db, t.project_id).await?;
    let threads = qed_core::db::discussions::on(&st.db, t.id, THREADS_SHOWN as i64 + 1).await?;
    let discussions_n = count_label(threads.len(), THREADS_SHOWN);
    let discussions = threads
        .iter()
        .take(THREADS_SHOWN)
        .map(super::discussion::ThreadRow::from)
        .collect();
    let first_at = t.first_verified_at.or(t.last_verified_at);
    let rechecked = match (&t.first_verified_at, &t.last_verified_at) {
        (Some(a), Some(b)) if util::day(a) != util::day(b) => {
            Some((util::day(b), util::rfc3339(b), util::when(b)))
        }
        _ => None,
    };
    let licence = published_from
        .as_ref()
        .and_then(|p| p.licence.clone())
        .or_else(|| t.project_licence.clone())
        .or_else(|| t.source_licence.clone())
        .filter(|l| !l.trim().is_empty());
    Ok(TheoremPage {
        tab: Tab::Statement,
        path: path.clone(),
        slug: format!("{}/{}", t.project_slug, t.name),
        discussions,
        discussions_n,
        runs_n,
        meta,
        chrome: Chrome::new(st, "explore"),
        name: t.name.clone(),
        name_html: if disproof {
            format!("Disproof of {}", super::name_html(&t.name))
        } else {
            super::name_html(&t.name)
        },
        crumbs: crumbs_of(&t.project_address, &t.project_name, &listed),
        pill: pill(disproof, conditional),
        title_html: first_para.as_deref().map(render::docstring),
        title: title_text,
        conditional,
        fixture: t.fixture.unwrap_or(false),
        owner: qed_core::read::owners::of(t.project_repo_url.as_deref()),
        repo: (
            super::repository(&t.project_name, t.project_repo_url.as_deref()),
            qed_core::address::project_path(&t.project_address),
        ),
        verified_on,
        verified_iso: t
            .last_verified_at
            .as_ref()
            .map(util::rfc3339)
            .unwrap_or_default(),
        first_verified: util::day_opt(&first_at),
        first_iso: first_at.as_ref().map(util::rfc3339).unwrap_or_default(),
        first_title: first_at.as_ref().map(util::when).unwrap_or_default(),
        rechecked,
        statement_html,
        statement_text,
        doc_html: t
            .docstring
            .as_deref()
            .filter(|_| doc_adds)
            .map(render::docstring),
        disproof,
        marks: mk,
        library_note,
        axioms,
        other_axioms,
        axiom_views,
        lean: if toolchain.is_empty() {
            String::new()
        } else {
            util::lean_version(&toolchain)
        },
        toolchain,
        packages,
        commit_short,
        commit,
        run_href: t.verification_id.map(qed_core::address::run_path),
        latest,
        runs: run_rows,
        module: t.module.clone(),
        module_line,
        fields: field_chips,
        sources,
        deps,
        deps_other,
        deps_other_more,
        definitions,
        reused,
        dependents: dependents.iter().map(link_view).collect(),
        dependents_total,
        related: related.iter().map(link_view).collect(),
        licence_href: published_from.as_ref().and_then(|p| p.licence_url.clone()),
        licence,
        credit: t.candidate_credit.as_ref().and_then(credit_text),
        reported_by: reported_credit
            .iter()
            .flat_map(|c| c.reported_by.iter().map(String::as_str))
            .collect::<std::collections::BTreeSet<&str>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", "),
        reported_credit: reported_credit
            .iter()
            .map(|c| {
                let shown = if c.provider == "github" {
                    format!("@{}", c.handle)
                } else {
                    format!("{} {}", c.provider, c.handle)
                };
                (shown, c.claimed_by_url.clone().or_else(|| c.url.clone()))
            })
            .collect(),
        notice: published_from
            .and_then(|p| p.notice)
            .map(|n| (n.path, n.text)),
        doi,
        reviews,
        reviews_agree,
        citation,
        url,
        badge_url,
        badge_alt,
        badge_md,
        badge_html,
        check,
        repro,
        api_href: format!(
            "/api/v1/theorems/{}/{}",
            util::seg(&t.project_slug),
            util::seg(&t.name)
        ),
        md_href: format!("{path}.md"),
    })
}

/// The breadcrumb of a project's address: its owner's profile, the segments between, and the
/// project's page. An address under `p/` or a host has no owner on QED: the project alone.
fn crumbs_of(address: &str, name: &str, listed: &[String]) -> Vec<(String, Option<String>)> {
    let project = Some(qed_core::address::project_path(address));
    let segments: Vec<&str> = address.split('/').collect();
    match segments.as_slice() {
        [first, middle @ .., last] if *first != "p" && *first != "src" => {
            let mut out = vec![(first.to_string(), Some(qed_core::read::owners::page(first)))];
            // A directory links to the Lake project at it, when the repository has one there.
            out.extend(middle.iter().enumerate().map(|(i, s)| {
                let prefix = segments[..i + 2].join("/");
                let page = listed
                    .contains(&prefix)
                    .then(|| qed_core::address::project_path(&prefix));
                (s.to_string(), page)
            }));
            out.push((last.to_string(), project));
            out
        }
        _ => vec![(name.to_string(), project)],
    }
}

/// The Reproduce menu's commands, each one line, from the same facts as [`check_commands`].
fn repro(st: &Shared, t: &TheoremDetail, pair: bool) -> Repro {
    use crate::shell::quote;
    let v = t.verification_id.map(|v| v.to_string()).unwrap_or_default();
    let mut lake = Vec::new();
    let dir_of = |repo: &str| {
        repo.trim_end_matches('/')
            .trim_end_matches(".git")
            .rsplit('/')
            .next()
            .unwrap_or("project")
            .to_string()
    };
    if pair && t.candidate_has_files == Some(true) {
        lake.push(format!(
            "curl -sO {o}/api/v1/verifications/{v}/files/Challenge.lean && curl -sO {o}/api/v1/verifications/{v}/files/Solution.lean",
            o = st.cfg.origin
        ));
        lake.push("lake env lean Solution.lean".into());
    } else if pair {
        let up = t.candidate_upstream.clone().unwrap_or_default();
        let get = |k: &str| up.get(k).and_then(|r| r.as_str()).map(String::from);
        if let (Some(repo), Some(commit), Some(proof)) =
            (get("repo"), get("commit"), get("proof_path"))
        {
            let dir = dir_of(&repo);
            lake.push(format!(
                "git clone --filter=blob:none {} && git -C {} checkout {}",
                quote(&repo),
                quote(&dir),
                quote(&commit)
            ));
            lake.push(format!(
                "cd {} && lake env lean {}",
                quote(&dir),
                quote(&proof)
            ));
        }
    } else if let (Some(repo), Some(commit), Some(module)) = (t.repository(), t.commit(), &t.module)
    {
        let dir = dir_of(&repo);
        let into = match &t.project_path {
            Some(p) => format!("{dir}/{p}"),
            None => dir.clone(),
        };
        lake.push(format!(
            "git clone {} && git -C {} checkout {}",
            quote(&repo),
            quote(&dir),
            quote(&commit)
        ));
        let cache = if t.project_slug == "mathlib" {
            "lake exe cache get && "
        } else {
            ""
        };
        lake.push(format!(
            "cd {} && {cache}lake build {m} && lake env leanchecker {m}",
            quote(&into),
            m = quote(module)
        ));
    }
    Repro {
        lake,
        record: format!(
            "curl -s {}/api/v1/verifications/{v} | jq -cjS '.attestation | del(.attestation_sha256)' | sha256sum",
            st.cfg.origin
        ),
        expect: t.attestation_sha256.clone(),
    }
}

/// Names of instances, structures and notation classes that clutter a dependency list.
fn is_noise(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    last.starts_with("inst")
        || last.starts_with("_")
        || name.starts_with("Lean.")
        || last.contains("_proof_")
        || matches!(
            name,
            "Eq" | "Eq.refl"
                | "Eq.mpr"
                | "Eq.mp"
                | "id"
                | "congrArg"
                | "Iff"
                | "And"
                | "Or"
                | "Not"
                | "True"
                | "False"
                | "Exists"
                | "Nat"
                | "Int"
                | "Real"
                | "OfNat.ofNat"
                | "HAdd.hAdd"
                | "HMul.hMul"
                | "HSub.hSub"
                | "HDiv.hDiv"
                | "HPow.hPow"
                | "LE.le"
                | "LT.lt"
                | "Ne"
                | "of_eq_true"
                | "eq_self"
                | "Eq.trans"
                | "Eq.symm"
        )
}

/// The status pill's words. A conditional result says so, a disproof too.
fn pill(disproof: bool, conditional: bool) -> &'static str {
    match (disproof, conditional) {
        (true, true) => "Conditional disproof",
        (true, false) => "Disproof verified",
        (false, true) => "Conditional",
        (false, false) => "Verified",
    }
}

/// The runs and threads a tab shows. The page reads one more, so that a full tab says "50+".
const RUNS_SHOWN: usize = 50;
const THREADS_SHOWN: usize = 20;

/// A count read with one row more than `shown`: the number, or "{shown}+" when there are more.
pub(super) fn count_label(read: usize, shown: usize) -> String {
    if read > shown {
        format!("{shown}+")
    } else {
        read.to_string()
    }
}

/// The package revisions an environment records, each linked to its commit when its repository
/// is known.
pub fn packages_of(json: Option<&serde_json::Value>) -> Vec<Pkg> {
    json.and_then(|p| p.as_object())
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    let rev = v
                        .as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.get("rev").and_then(|r| r.as_str()).map(|s| s.to_string()))
                        .unwrap_or_default();
                    let url = v
                        .get("url")
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| known_repo(k));
                    Pkg {
                        href: url.and_then(|u| util::commit_url(&u, &rev)),
                        name: k.clone(),
                        short: util::short(&rev, 12),
                        rev,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn known_repo(pkg: &str) -> Option<String> {
    Some(match pkg.to_ascii_lowercase().as_str() {
        "mathlib" => "https://github.com/leanprover-community/mathlib4".into(),
        "batteries" => "https://github.com/leanprover-community/batteries".into(),
        "aesop" => "https://github.com/leanprover-community/aesop".into(),
        "physlib" => "https://github.com/leanprover-community/physlib".into(),
        "cslib" => "https://github.com/leanprover/cslib".into(),
        "qq" => "https://github.com/leanprover-community/quote4".into(),
        "plausible" => "https://github.com/leanprover-community/plausible".into(),
        "proofwidgets" => "https://github.com/leanprover-community/ProofWidgets4".into(),
        "importgraph" => "https://github.com/leanprover-community/import-graph".into(),
        "leansearchclient" => "https://github.com/leanprover-community/LeanSearchClient".into(),
        _ => return None,
    })
}

/// `solver Ada, agent x, model y` from a repository's own credit record.
fn credit_text(c: &serde_json::Value) -> Option<String> {
    let parts: Vec<String> = ["author", "authors", "solver", "agent", "model"]
        .iter()
        .filter_map(|k| {
            let v = c.get(*k)?;
            let text = match v {
                serde_json::Value::String(s) => s.trim().to_string(),
                serde_json::Value::Array(a) => a
                    .iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => return None,
            };
            (!text.is_empty()).then(|| format!("{} {text}", k.trim_end_matches('s')))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

pub fn check_commands(st: &Shared, t: &TheoremDetail, toolchain: &str, pair: bool) -> String {
    use crate::shell::{comment, quote, write_file};
    let commit = t.commit().unwrap_or_else(|| "<commit>".into());
    let repo = t.repository().unwrap_or_else(|| "<repository>".into());
    let dir = repo
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit('/')
        .next()
        .unwrap_or("project")
        .to_string();
    let module = t.module.clone().unwrap_or_else(|| "<Module>".into());
    let toolchain = comment(toolchain);
    let v = t.verification_id.map(|v| v.to_string()).unwrap_or_default();
    let mut s = String::new();
    if pair && t.candidate_has_files == Some(true) {
        s.push_str(&format!(
            "# Download the challenge and the solution QED checked\ncurl -sO {origin}/api/v1/verifications/{v}/files/Challenge.lean\ncurl -sO {origin}/api/v1/verifications/{v}/files/Solution.lean\n# Check the solution with the same toolchain ({toolchain})\nlake env lean Solution.lean\n",
            origin = st.cfg.origin
        ));
    } else if pair {
        let up = t.candidate_upstream.clone().unwrap_or_default();
        let repo = up
            .get("repo")
            .and_then(|r| r.as_str())
            .unwrap_or("<repository>");
        let commit = up
            .get("commit")
            .and_then(|r| r.as_str())
            .unwrap_or("<commit>");
        let dir = repo
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("project");
        let proof = up
            .get("proof_path")
            .and_then(|p| p.as_str())
            .map(String::from)
            .unwrap_or_else(|| "<proof file>".into());
        let mathlib = t
            .packages
            .as_ref()
            .and_then(|p| p.as_object())
            .is_some_and(|p| p.keys().any(|k| k.eq_ignore_ascii_case("mathlib")));
        s.push_str(&format!(
            "# Fetch the repository at the commit QED read\ngit clone --filter=blob:none {} && cd {}\ngit checkout {}\n# Check the proof file against its statement with the same toolchain ({toolchain})\n{cache}lake env lean {}\n",
            quote(repo),
            quote(dir),
            quote(commit),
            quote(&proof),
            cache = if mathlib { "lake exe cache get\n" } else { "" }
        ));
    } else {
        let into_project = match &t.project_path {
            Some(p) => format!(
                "# The Lake project sits in a directory of the repository\ncd {}\n",
                quote(&format!("./{p}"))
            ),
            None => String::new(),
        };
        s.push_str(&format!(
            "# Fetch the project at the commit QED verified\ngit clone {} && cd {}\ngit checkout {}\n{into_project}# Build the module with the project's own toolchain ({toolchain})\n{cache}lake build {}\n",
            quote(&repo),
            quote(&dir),
            quote(&commit),
            quote(&module),
            cache = if t.project_slug == "mathlib" { "lake exe cache get\n" } else { "" }
        ));
    }
    // A pair read from a repository is checked by compiling its proof file above; the others get a
    // separate file that prints the statement and its axioms. The file is written through a quoted
    // here-document, so nothing in a name reaches the shell.
    if !pair || t.candidate_has_files == Some(true) {
        let import = if pair {
            Some("Solution".to_string())
        } else {
            crate::shell::lean_name(&module)
        };
        match (import, crate::shell::lean_name(&t.name)) {
            (Some(import), Some(name)) => {
                s.push_str("# Print the statement and the axioms it rests on\n");
                s.push_str(&write_file(
                    "Check.lean",
                    &[
                        format!("import {import}"),
                        format!("#check @{name}"),
                        format!("#print axioms {name}"),
                    ],
                ));
                s.push_str("lake env lean Check.lean\n");
            }
            _ => s.push_str(
                "# This name holds a line break or a » sign, which Lean source cannot spell, so there is no Check.lean for it\n",
            ),
        }
    }
    if !pair {
        s.push_str(&format!(
            "# Replay the module's declarations through Lean's kernel\nlake env leanchecker {}\n",
            quote(&module)
        ));
    }
    s.push_str(&format!(
        "# Check QED's record: this prints the attestation's SHA-256\ncurl -s {origin}/api/v1/verifications/{v} | jq -cjS '.attestation | del(.attestation_sha256)' | sha256sum\n",
        origin = st.cfg.origin
    ));
    if let Some(h) = &t.attestation_sha256 {
        s.push_str(&format!("# It should equal {}\n", comment(h)));
    }
    s
}

/// The markdown form of the page.
fn theorem_markdown(st: &Shared, t: &TheoremDetail, p: &TheoremPage) -> String {
    let mut md = format!(
        "# {}\n\n",
        render::record_title(&t.name, t.polarity.as_deref())
    );
    md.push_str(&format!(
        "Status: {}. Verified by QED on {}. Repository: {}{}.\n\n",
        if p.disproof {
            "verified disproof. The statement below is the negation of this name's statement"
        } else if p.conditional {
            "verified, conditional"
        } else {
            "verified"
        },
        p.verified_on,
        t.repository().unwrap_or_else(|| t.project_name.clone()),
        p.commit
            .as_deref()
            .map(|c| format!(", commit {c}"))
            .unwrap_or_default()
    ));
    md.push_str("QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.\n\n");
    md.push_str(&format!(
        "## Statement\n\n```lean\n{}\n```\n\n",
        p.statement_text
    ));
    if let Some(d) = &t.docstring {
        md.push_str(&format!("## The author's docstring\n\n{}\n\n", d.trim()));
    }
    md.push_str("## Kernels\n\n");
    for m in &p.marks {
        md.push_str(&format!(
            "- {}: {}{}\n",
            m.name,
            m.verdict,
            if m.detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", m.detail)
            }
        ));
    }
    if let Some(note) = &p.library_note {
        md.push_str(&format!("\n{note}\n"));
    }
    md.push_str(&format!(
        "\n## Axioms\n\n{}\n\n",
        if p.axioms.is_empty() {
            "None.".to_string()
        } else {
            p.axioms.join(", ")
        }
    ));
    if !p.reported_credit.is_empty() {
        let names: Vec<&str> = p.reported_credit.iter().map(|c| c.0.as_str()).collect();
        md.push_str(&format!(
            "## Reported credit\n\n{}, as {} reported it. QED did not check it.\n\n",
            names.join(", "),
            p.reported_by
        ));
    }
    md.push_str(&format!("## Environment\n\n- Toolchain: {}\n", p.toolchain));
    for pk in &p.packages {
        md.push_str(&format!("- {}: {}\n", pk.name, pk.rev));
    }
    if let Some(r) = &p.run_href {
        md.push_str(&format!(
            "\n## Verification\n\n- Record: {}\n",
            st.cfg.url(r)
        ));
        for (module, short, href) in &p.reused {
            let from = href.as_deref().map(|h| st.cfg.url(h)).unwrap_or_default();
            md.push_str(&format!(
                "- Reused {module}, compiled in an earlier run (attestation {short}) {from}. Later checks use the reused module if they run. The latest run shows their results.\n"
            ));
        }
    }
    if !p.deps.is_empty() {
        md.push_str("\n## Uses these listed theorems\n\n");
        for d in &p.deps {
            md.push_str(&format!("- {}{}\n", st.cfg.origin, d.href));
        }
    }
    md.push_str(&format!(
        "\n## Cite\n\n```bibtex\n{}\n```\n\n## Check it yourself\n\n```sh\n{}```\n",
        p.citation.bibtex, p.check
    ));
    md
}

/// Escape a string for an HTML attribute; used by the template for data attributes.
pub fn attr(s: &str) -> String {
    esc(s)
}

/// The markdown form of a listed theorem's page, for MCP resources. `None` when not listed.
/// The Markdown of the listed theorem whose page is at `path` (`/{address}/{name}`), or at the
/// old `/t/{project}/{name}`, which MCP clients may still hold.
pub async fn markdown_at(st: &Shared, path: &str) -> Result<Option<String>, sqlx::Error> {
    let found = match path.strip_prefix("/t/") {
        Some(old) => match old
            .split_once('/')
            .map(|(p, n)| (util::decode(p), util::decode(n)))
        {
            Some((Some(project), Some(name))) => {
                theorems::detail(&st.db, &format!("{project}/{name}")).await?
            }
            _ => None,
        },
        None => at_path(st, path).await?,
    };
    let Some(t) = found else {
        return Ok(None);
    };
    if t.status != "verified" && t.status != "conditional" {
        return Ok(None);
    }
    match build(st, &t).await {
        Ok(page) => Ok(Some(theorem_markdown(st, &t, &page))),
        Err(PageError::Db(e)) => Err(e),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_tab_says_there_are_more() {
        assert_eq!(count_label(3, 50), "3");
        assert_eq!(count_label(50, 50), "50");
        assert_eq!(count_label(51, 50), "50+");
    }

    #[test]
    fn a_conditional_disproof_says_it_is_conditional() {
        assert_eq!(pill(true, true), "Conditional disproof");
        assert_eq!(pill(true, false), "Disproof verified");
        assert_eq!(pill(false, true), "Conditional");
    }

    #[test]
    fn citations_keep_bibtex_keys_plain_and_apa_dated() {
        let c = Citation::new(&CiteFacts {
            key: "qed:x:«a%b #c\\\"d»",
            title: "t",
            author: "a",
            howpublished: "h",
            note: "n",
            year: "",
            doi: None,
            url: "https://qedsquare.com/x",
        });
        let head = c.bibtex.lines().next().unwrap_or_default();
        assert_eq!(head, "@misc{qed:x:_a_b__c__d_,");
        assert!(c.apa.contains("(n.d.)"), "{}", c.apa);
        assert!(!c.apa.contains("()"), "{}", c.apa);
    }

    #[test]
    fn directory_crumbs_link_the_projects_that_exist() {
        let listed = vec!["o/r".to_string(), "o/r/d".to_string()];
        let crumbs = crumbs_of("o/r/d", "D", &listed);
        assert_eq!(crumbs[1], ("r".to_string(), Some("/o/r".to_string())));
        assert_eq!(crumbs_of("o/r/d", "D", &[])[1].1, None);
    }
}
