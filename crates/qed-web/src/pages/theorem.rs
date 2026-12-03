//! The theorem page: `/t/{project}/{Lean.Name}`.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use qed_core::read::kernels;
use qed_core::read::theorems::{self, TheoremDetail, TheoremLink};
use qed_core::read::{fields, is_standard_axiom};

use super::{
    Chrome, Mark, Meta, PageError, PageResult, breadcrumb_ld, html, markdown, marks, strip_html,
};
use crate::cite::{Citation, Format};
use crate::render;
use crate::state::Shared;
use crate::util::{self, esc};

pub struct RunRow {
    pub href: String,
    pub date: String,
    pub date_iso: String,
    pub result: String,
    pub result_class: &'static str,
    pub env: String,
    pub strip: String,
    pub seq: Option<i64>,
    pub note: String,
    pub is_latest: bool,
}

/// One format of the Cite block: a tab with JavaScript, a section of its own without.
pub struct CiteView {
    /// The element id of the block, `cite-bib`.
    pub id: &'static str,
    pub label: &'static str,
    pub text: String,
    /// The format's address and the name a saved file takes; none for plain text.
    pub file: Option<(String, String)>,
    /// Long lines wrap: plain text does, the formats keep their lines.
    pub wrap: bool,
}

pub struct LinkView {
    pub href: String,
    pub name_html: String,
    pub statement: String,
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
    pub name: String,
    pub name_html: String,
    pub title: Option<String>,
    pub conditional: bool,
    /// Kernels that declined an axiom they do not support.
    pub declined: usize,
    pub fixture: bool,
    pub project: String,
    pub project_href: String,
    pub source: String,
    pub source_href: String,
    pub verified_on: String,
    pub verified_iso: String,
    pub first_verified: String,
    pub statement_html: String,
    pub statement_text: String,
    pub doc_html: Option<String>,
    pub marks: Vec<Mark>,
    pub strip_lg: String,
    /// "6 of 6 counted kernels accepted", with the advisory kernels that also ran.
    pub kernels_sentence: String,
    /// A disproof: the record refutes the statement its name refers to.
    pub disproof: bool,
    pub axioms: Vec<String>,
    pub other_axioms: Vec<String>,
    pub axiom_views: Vec<AxiomView>,
    pub toolchain: String,
    pub environment_id: String,
    pub image_digest: Option<String>,
    pub verifier_version: String,
    pub packages: Vec<Pkg>,
    pub commit: Option<String>,
    pub commit_short: String,
    pub commit_href: Option<String>,
    pub run_href: Option<String>,
    pub log_seq: Option<i64>,
    pub runs: Vec<RunRow>,
    pub module: Option<String>,
    /// The namespace the name sits in, `Nat.Prime` for `Nat.Prime.two_le`.
    pub namespace: Option<String>,
    pub module_field: Option<(String, String)>,
    pub source_link: Option<String>,
    pub file_line: Option<String>,
    pub deps: Vec<LinkView>,
    pub deps_other: Vec<String>,
    pub deps_other_more: usize,
    /// Definitions it uses, from the same run, with their source at the verified commit.
    pub definitions: Vec<DefView>,
    /// For a pair read from a repository: its statement and proof files at the commit.
    pub pair_files: Vec<(String, String, Option<String>)>,
    pub dependents: Vec<LinkView>,
    pub dependents_total: i64,
    pub related: Vec<LinkView>,
    pub project_licence: String,
    pub repo_url: Option<String>,
    /// Who the repository credits, as it records it.
    pub credit: Option<String>,
    /// The record's DOI, once registered.
    pub doi: Option<String>,
    /// Model reviews of the statement, shown apart from the verdict (ADR 0001).
    pub reviews: Vec<ReviewView>,
    pub reviews_agree: Option<bool>,
    /// The citation in each format the Cite block offers, with the address of its file.
    pub cites: Vec<CiteView>,
    /// The `Link` header: FAIR Signposting for the page (`Citation::signposting`).
    pub signposting: String,
    pub badge_url: String,
    pub badge_alt: &'static str,
    pub badge_md: String,
    pub badge_html: String,
    pub check: String,
    /// How to depend on it from another Lake project (`crate::lake`).
    pub use_it: crate::lake::Use,
    /// What happens to a package the reader's project requires too, when the environment lists
    /// packages besides the project's own.
    pub use_shared: Option<String>,
    /// For a pair: its files, each with a label, a path and the absolute address to read it at.
    pub use_files: Vec<(String, String, String)>,
    pub api_href: String,
    pub md_href: String,
    pub pair: bool,
}

#[derive(Template)]
#[template(path = "theorem_unlisted.html")]
pub struct UnlistedPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub name: String,
    pub project: String,
    pub project_href: String,
    pub status: String,
    pub run_href: Option<String>,
    pub run_date: Option<String>,
    pub reason: Option<String>,
}

/// What the page's own address answers by `Accept`: the page first, then markdown and the citation
/// formats (docs/web.md, "Addresses").
const OFFERS: &[&str] = &[
    "text/html",
    "text/markdown",
    "application/x-bibtex",
    "application/x-research-info-systems",
    "application/vnd.citationstyles.csl+json",
];

pub async fn get(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    // A citation file, `/t/{project}/{name}/cite.bib`: a Lean name is one percent-encoded segment,
    // so a slash in the raw path before the file name is the address's own, never the name's.
    let file = Format::ALL.into_iter().find_map(|f| {
        let suffix = format!("/{}", f.file());
        let stem = name.strip_suffix(&suffix)?;
        uri.path().ends_with(&suffix).then(|| (f, stem.to_string()))
    });
    // An error answers for the theorem's page, never for a theorem named `…/cite.bib`.
    let path = match &file {
        Some((_, stem)) => util::theorem_path(&project, stem),
        None => util::theorem_path(&project, &name),
    };
    let r = match &file {
        Some((format, stem)) => citation_file(&st, &project, stem, *format).await,
        None => inner(&st, &project, &name, &headers).await,
    };
    r.unwrap_or_else(|e| e.render(&st, &path))
}

/// The theorem by project and name, or the 404 that offers the nearest names.
async fn find(st: &Shared, project: &str, name: &str) -> Result<TheoremDetail, PageError> {
    if let Some(t) = theorems::detail(&st.db, &format!("{project}/{name}")).await? {
        return Ok(t);
    }
    Err(not_found(st, project, name).await?)
}

/// `/t/{project}/{name}/cite.bib`, `cite.ris` and `cite.csl.json`: a listed theorem's citation.
/// A theorem QED does not list has none, and the 404 links its page, which says why.
async fn citation_file(st: &Shared, project: &str, name: &str, format: Format) -> PageResult {
    let t = find(st, project, name).await?;
    if !read_listed(&t) {
        let page = util::theorem_path(&t.project_slug, &t.name);
        return Err(PageError::not_found_near(
            format!(
                "QED does not list {} in {}, so it offers no citation",
                t.name, t.project_name
            ),
            "QED offers citations of verified theorems only. The theorem's page says where it stands.",
            vec![(format!("{} in {}", t.name, t.project_name), page)],
        ));
    }
    let c = citation(st, &t).await?;
    Ok(citation_response(&c, format, false))
}

fn read_listed(t: &TheoremDetail) -> bool {
    qed_core::read::LISTED.contains(&t.status.as_str())
}

/// A listed theorem's citation, with its DOI once QED registered one.
pub async fn citation(st: &Shared, t: &TheoremDetail) -> Result<Citation, sqlx::Error> {
    let doi = match &t.statement_sha256 {
        Some(h) => qed_core::read::trust::theorem_doi(&st.db, t.id, h).await?,
        None => None,
    };
    Ok(Citation::of(
        t,
        st.cfg.url(&util::theorem_path(&t.project_slug, &t.name)),
        doi,
    ))
}

/// A citation as a response. At the page's own address (`negotiated`) it varies by `Accept` and
/// names its own address in `Content-Location`. It points back to the page it describes (FAIR
/// Signposting) and is kept out of search engines: the page is what they index.
fn citation_response(c: &Citation, format: Format, negotiated: bool) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=60"),
    );
    headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    let file_url = format!("{}/{}", c.url, format.file());
    for (name, value) in [
        (
            header::LINK,
            format!("<{}>; rel=\"describes\"; type=\"text/html\"", c.url),
        ),
        (
            header::CONTENT_DISPOSITION,
            format!("inline; filename=\"{}\"", c.file_name(format)),
        ),
    ] {
        if let Ok(v) = HeaderValue::from_str(&value) {
            headers.insert(name, v);
        }
    }
    if negotiated {
        headers.insert(
            header::VARY,
            HeaderValue::from_static("Accept, Accept-Encoding"),
        );
        if let Ok(v) = HeaderValue::from_str(&file_url) {
            headers.insert(header::CONTENT_LOCATION, v);
        }
    }
    (StatusCode::OK, headers, c.render(format)).into_response()
}

async fn not_found(st: &Shared, project: &str, name: &str) -> Result<PageError, PageError> {
    let filters = qed_core::read::search::Filters::default();
    let near = qed_core::read::search::search(&st.db, name, &filters, None, 3).await?;
    let mut links: Vec<(String, String)> = near
        .rows
        .iter()
        .map(|r| {
            (
                format!("{} in {}", r.name, r.project_name),
                util::slug_path(&r.slug),
            )
        })
        .collect();
    links.push((
        format!("Search for {name}"),
        format!("/search?q={}", util::q(name)),
    ));
    Ok(PageError::not_found_near(
        format!("QED has no theorem {name} in {project}"),
        "Only theorems that QED verified have pages. Check the spelling of the Lean name. These are the closest names QED has.",
        links,
    ))
}

async fn inner(st: &Shared, project: &str, name: &str, headers: &HeaderMap) -> PageResult {
    let wanted = super::accept(headers, OFFERS);
    let mut as_markdown = wanted == "text/markdown";
    let mut found = theorems::detail(&st.db, &format!("{project}/{name}")).await?;
    if found.is_none()
        && let Some(stem) = name.strip_suffix(".md")
    {
        found = theorems::detail(&st.db, &format!("{project}/{stem}")).await?;
        as_markdown = found.is_some();
    }
    let Some(t) = found else {
        return Err(not_found(st, project, name).await?);
    };
    if !read_listed(&t) {
        return Ok(unlisted(st, &t));
    }
    if !as_markdown && let Some(format) = Format::of_media_type(wanted) {
        let c = citation(st, &t).await?;
        return Ok(citation_response(&c, format, true));
    }
    let page = build(st, &t).await?;
    if as_markdown {
        return Ok(markdown(
            theorem_markdown(st, &t, &page),
            &page.meta.canonical,
            None,
        ));
    }
    let mut r = html(&page, None);
    if let Ok(v) = HeaderValue::from_str(&page.signposting) {
        r.headers_mut().insert(header::LINK, v);
    }
    Ok(r)
}

fn unlisted(st: &Shared, t: &TheoremDetail) -> Response {
    let path = util::theorem_path(&t.project_slug, &t.name);
    let status = match t.status.as_str() {
        "failed" => match (&t.last_verified_at, &t.finished_at) {
            (Some(passed), Some(failed)) if t.first_verified_at.is_some() => format!(
                "QED verified it on {}. A re-check of the same source in the same environment on {} did not pass, so QED no longer lists it.",
                util::when(passed),
                util::when(failed)
            ),
            _ => "Its latest verification did not pass, so QED does not list it.".to_string(),
        },
        "incomplete" => "Its proof uses sorry, so QED does not list it.".to_string(),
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
        chrome: Chrome::new(
            st,
            "",
            vec![
                ("QED".into(), "/".into()),
                (
                    t.project_name.clone(),
                    format!("/p/{}", util::seg(&t.project_slug)),
                ),
                (t.name.clone(), path.clone()),
            ],
        ),
        name: t.name.clone(),
        project: t.project_name.clone(),
        project_href: format!("/p/{}", util::seg(&t.project_slug)),
        status,
        run_href: t.verification_id.map(|v| format!("/v/{v}")),
        run_date: t.finished_at.as_ref().map(util::when),
        reason: t.verification_reason.clone(),
    };
    html(&page, Some("noindex, follow"))
}

fn link_view(l: &TheoremLink) -> LinkView {
    LinkView {
        href: util::slug_path(&l.slug),
        name_html: super::name_html(&l.name),
        statement: util::clip(
            super::list_statement(l.type_text.as_deref().unwrap_or("")),
            120,
        ),
    }
}

/// Build the page's view model. Shared with the markdown form.
pub async fn build(st: &Shared, t: &TheoremDetail) -> Result<TheoremPage, PageError> {
    let path = util::theorem_path(&t.project_slug, &t.name);
    let uses = t.uses.clone().unwrap_or_default();
    let dep_links = theorems::by_names(&st.db, &uses, t.project_id).await?;
    let mut links: HashMap<String, String> = HashMap::new();
    for l in &dep_links {
        if l.name != t.name {
            links.insert(l.name.clone(), util::slug_path(&l.slug));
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
    let tally = kernels::tally(&kernels::from_json(&kernels_json));
    let axioms = t.axioms.clone().unwrap_or_default();
    let other_axioms: Vec<String> = axioms
        .iter()
        .filter(|a| !is_standard_axiom(a))
        .cloned()
        .collect();
    let conditional = t.status == "conditional";
    let declined = kernels::from_json(&kernels_json)
        .iter()
        .filter(|k| k.verdict == kernels::Verdict::Declined)
        .count();
    let (dependents, dependents_total) = theorems::dependents(&st.db, &t.name, 24).await?;
    let related = theorems::related(&st.db, t.id, &t.name, t.module.as_deref(), 8).await?;
    let runs = theorems::runs(
        &st.db,
        t.project_id,
        &t.name,
        t.verification_id,
        t.candidate_kind.as_deref() == Some("pair") || t.polarity.is_some(),
    )
    .await?;
    let latest_hash = t.type_sha256.clone();
    let run_rows: Vec<RunRow> = runs
        .iter()
        .map(|r| {
            let rm = marks(&r.kernels);
            let (cls, label) = match r.result.as_str() {
                "pass" => ("pass", "Passed"),
                "fail" => ("fail", "Failed"),
                _ => ("fault", "No verdict"),
            };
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
            RunRow {
                href: format!("/v/{}", r.verification_id),
                date: util::when(&r.finished_at),
                date_iso: util::rfc3339(&r.finished_at),
                result: label.into(),
                result_class: cls,
                env: r
                    .toolchain
                    .as_deref()
                    .map(util::lean_version)
                    .unwrap_or_else(|| r.environment_id.clone().unwrap_or_default()),
                strip: strip_html(&rm, false),
                seq: r.log_seq,
                note,
                is_latest: Some(r.verification_id) == t.verification_id,
            }
        })
        .collect();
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
    let definitions: Vec<DefView> = match t.verification_id {
        Some(v) => theorems::definitions(&st.db, v, &deps_other, 30)
            .await?
            .into_iter()
            .map(|d| {
                let href = match (&t.repository(), &t.commit(), &d.file, &d.module) {
                    (Some(r), Some(c), Some(f), _) => util::source_url(r, c, f, d.line),
                    (Some(r), Some(c), None, Some(m)) => {
                        util::source_url(r, c, &util::module_file(m), d.line)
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
    let axiom_views: Vec<AxiomView> = other_axioms
        .iter()
        .map(|a| AxiomView {
            name: a.clone(),
            statement: declared_axioms
                .iter()
                .find(|d| &d.name == a && d.kind == "axiom")
                .map(|d| crate::render::lean_statement(&d.kind, &d.name, &d.type_text)),
            meaning: qed_core::read::axiom_meaning(a),
        })
        .collect();
    let deps_other_more = deps_other.len().saturating_sub(60);
    deps_other.truncate(60);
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
    let packages: Vec<Pkg> = t
        .packages
        .as_ref()
        .and_then(|p| p.as_object())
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
        .unwrap_or_default();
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
                .or_else(|| t.module.as_deref().map(util::module_file)),
            t.line,
        ),
    };
    let source_link = match (&repo, &commit, &file) {
        (Some(r), Some(c), Some(f)) => util::source_url(r, c, f, line),
        _ => None,
    };
    let file_line = file.as_ref().map(|f| match line {
        Some(l) => format!("{f}, line {l}"),
        None => f.clone(),
    });
    let module_field = t
        .module
        .as_deref()
        .and_then(fields::field_for_module)
        .or_else(|| t.fields.first().map(|s| s.as_str()))
        .and_then(fields::field)
        .map(|f| (f.name.to_string(), format!("/f/{}", f.id)));
    let verified_on = util::day_opt(&t.last_verified_at);
    let url = st.cfg.url(&path);
    let pair = t.candidate_kind.as_deref() == Some("pair");
    let (doi, reviews) = match &t.statement_sha256 {
        Some(h) => (
            qed_core::read::trust::theorem_doi(&st.db, t.id, h).await?,
            qed_core::read::trust::model_reviews(&st.db, t.id, h).await?,
        ),
        _ => (None, vec![]),
    };
    let citation = Citation::of(t, url.clone(), doi.clone());
    let api_path = format!(
        "/api/v1/theorems/{}/{}",
        util::seg(&t.project_slug),
        util::seg(&t.name)
    );
    let signposting = citation.signposting(
        &st.cfg.url(&api_path),
        &st.cfg
            .url("/api/openapi.json#/components/schemas/TheoremRecord"),
        t.project_licence.as_deref(),
    );
    let cites: Vec<CiteView> = Format::ALL
        .into_iter()
        .map(|f| CiteView {
            id: match f {
                Format::Bibtex => "cite-bib",
                Format::Ris => "cite-ris",
                Format::CslJson => "cite-csl",
            },
            label: f.label(),
            text: citation.render(f),
            file: Some((format!("{path}/{}", f.file()), citation.file_name(f))),
            wrap: false,
        })
        .chain(std::iter::once(CiteView {
            id: "cite-text",
            label: "Plain text",
            text: citation.text(),
            file: None,
            wrap: true,
        }))
        .collect();
    let badge_path = format!(
        "/badge/{}/{}.svg",
        util::seg(&t.project_slug),
        util::seg(&t.name)
    );
    let badge_url = st.cfg.url(&badge_path);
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
    let use_it = crate::lake::for_theorem(t);
    let use_files: Vec<(String, String, String)> = if !use_it.pair() {
        vec![]
    } else if t.candidate_has_files == Some(true) {
        let v = t.verification_id.map(|v| v.to_string()).unwrap_or_default();
        [
            ("Statement file", "Challenge.lean"),
            ("Proof file", "Solution.lean"),
        ]
        .iter()
        .map(|(label, f)| {
            (
                label.to_string(),
                f.to_string(),
                st.cfg.url(&format!("/api/v1/verifications/{v}/files/{f}")),
            )
        })
        .collect()
    } else {
        // Addresses at the repository's host, as `util::source_url` writes them.
        pair_files
            .iter()
            .filter_map(|(label, path, href)| Some((label.clone(), path.clone(), href.clone()?)))
            .collect()
    };
    let title_text = t
        .title
        .clone()
        .or_else(|| t.docstring.as_deref().map(first_sentence));
    let crumbs = vec![
        ("QED".to_string(), "/".to_string()),
        (
            t.project_name.clone(),
            format!("/p/{}", util::seg(&t.project_slug)),
        ),
        (heading.clone(), path.clone()),
    ];
    let mut description = format!(
        "{} in {}, verified by QED on {}. Lean statement: {}",
        heading,
        t.project_name,
        verified_on,
        util::clip(t.type_text.as_deref().unwrap_or(""), 140)
    );
    if t.status == "conditional" {
        description.push_str(&format!(" Conditional on {}.", other_axioms.join(", ")));
    }
    let mut meta = Meta::new(st, &path, &heading, &description);
    meta.title = format!("{} · {} · QED", heading, t.project_name);
    meta.og_type = "article";
    meta.og_image = st.cfg.url(&format!(
        "/og/t/{}/{}.png",
        util::seg(&t.project_slug),
        util::seg(&t.name)
    ));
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
                "alternativeHeadline": title_text,
                "description": description,
                "url": url,
                "programmingLanguage": {"@type": "ComputerLanguage", "name": "Lean 4", "url": "https://lean-lang.org"},
                "text": statement_text,
                "codeRepository": repo,
                "isPartOf": {"@type": "SoftwareSourceCode", "name": t.project_name, "url": st.cfg.url(&format!("/p/{}", util::seg(&t.project_slug))), "codeRepository": t.repository()},
                "license": t.project_licence.as_ref().map(|l| format!("https://spdx.org/licenses/{l}.html")),
                "dateModified": t.last_verified_at.as_ref().map(util::rfc3339),
                "datePublished": t.first_verified_at.as_ref().map(util::rfc3339),
                "about": module_field.as_ref().map(|f| serde_json::json!({"@type": "Thing", "name": f.0})),
                "subjectOf": t.verification_id.map(|v| serde_json::json!({"@type": "CreativeWork", "name": format!("QED verification {v}"), "url": st.cfg.url(&format!("/v/{v}"))})),
                "identifier": doi.as_ref().map(|d| format!("https://doi.org/{d}")),
                "isAccessibleForFree": true
            },
            breadcrumb_ld(st, &crumbs)
        ]
    });
    let mut meta = meta.ld(ld);
    meta.dublin_core = citation.dublin_core();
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
    Ok(TheoremPage {
        meta,
        chrome: Chrome::new(st, "", crumbs),
        name: t.name.clone(),
        name_html: if disproof {
            format!("Disproof of {}", super::name_html(&t.name))
        } else {
            super::name_html(&t.name)
        },
        title: title_text,
        conditional,
        declined,
        fixture: t.fixture.unwrap_or(false),
        project: t.project_name.clone(),
        project_href: format!("/p/{}", util::seg(&t.project_slug)),
        source: t.source_name.clone(),
        source_href: format!("/s/{}", util::seg(&t.source_id)),
        verified_on,
        verified_iso: t
            .last_verified_at
            .as_ref()
            .map(util::rfc3339)
            .unwrap_or_default(),
        first_verified: util::day_opt(&t.first_verified_at),
        statement_html,
        statement_text,
        doc_html: t
            .docstring
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(render::docstring),
        kernels_sentence: tally.sentence(),
        disproof,
        strip_lg: strip_html(&mk, true),
        marks: mk,
        axioms,
        other_axioms,
        axiom_views,
        toolchain,
        environment_id: t.environment_id.clone().unwrap_or_default(),
        image_digest: t.image_digest.clone(),
        verifier_version: t.verifier_version.clone().unwrap_or_default(),
        packages,
        commit_href: match (&repo, &commit) {
            (Some(r), Some(c)) => util::commit_url(r, c),
            _ => None,
        },
        commit_short: commit
            .as_deref()
            .map(|c| util::short(c, 12))
            .unwrap_or_default(),
        commit,
        run_href: t.verification_id.map(|v| format!("/v/{v}")),
        log_seq: t.log_seq,
        runs: run_rows,
        module: t.module.clone(),
        namespace: t.name.rsplit_once('.').map(|(ns, _)| ns.to_string()),
        module_field,
        source_link,
        file_line,
        deps,
        deps_other,
        deps_other_more,
        definitions,
        pair_files,
        dependents: dependents.iter().map(link_view).collect(),
        dependents_total,
        related: related.iter().map(link_view).collect(),
        project_licence: t
            .project_licence
            .clone()
            .or_else(|| t.source_licence.clone())
            .unwrap_or_else(|| "not stated".into()),
        repo_url: repo,
        credit: t.candidate_credit.as_ref().and_then(credit_text),
        doi,
        reviews,
        reviews_agree,
        cites,
        signposting,
        badge_url,
        badge_alt,
        badge_md,
        badge_html,
        check,
        use_shared: crate::lake::shares_packages(t).then(|| shared_sentence(&t.project_name)),
        use_it,
        use_files,
        api_href: api_path,
        md_href: format!("{path}.md"),
        pair,
    })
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

fn first_sentence(doc: &str) -> String {
    let d = doc.replace(['\n'], " ");
    let d = d.replace("**", "").replace('`', "");
    let end = d.find(". ").map(|i| i + 1).unwrap_or(d.len());
    util::clip(d[..end].trim(), 160)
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
        s.push_str(&format!(
            "# Fetch the project at the commit QED verified\ngit clone {} && cd {}\ngit checkout {}\n# Build the module with the project's own toolchain ({toolchain})\n{cache}lake build {}\n",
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
            crate::shell::lean_name(&module, t.toolchain.as_deref())
        };
        match (import, crate::shell::lean_term(&t.name)) {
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
        "Status: {}. Verified by QED on {}. Project: {} ({}{}).\n\n",
        if p.disproof {
            "verified disproof: the statement below is the negation of this name's statement"
        } else if p.conditional {
            "verified, conditional"
        } else {
            "verified"
        },
        p.verified_on,
        t.project_name,
        st.cfg.url(&p.project_href),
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
    md.push_str(&format!(
        "\n## Axioms\n\n{}\n\n",
        if p.axioms.is_empty() {
            "None.".to_string()
        } else {
            p.axioms.join(", ")
        }
    ));
    md.push_str(&format!("## Environment\n\n- Toolchain: {}\n", p.toolchain));
    for pk in &p.packages {
        md.push_str(&format!("- {}: {}\n", pk.name, pk.rev));
    }
    if let Some(r) = &p.run_href {
        md.push_str(&format!(
            "\n## Verification\n\n- Record: {}\n",
            st.cfg.url(r)
        ));
    }
    if let Some(s) = p.log_seq {
        md.push_str(&format!(
            "- Log entry: {}\n",
            st.cfg.url(&format!("/log/{s}"))
        ));
    }
    if !p.deps.is_empty() {
        md.push_str("\n## Uses these listed theorems\n\n");
        for d in &p.deps {
            md.push_str(&format!("- {}{}\n", st.cfg.origin, d.href));
        }
    }
    md.push_str(&use_markdown(p));
    md.push_str(&cite_markdown(st, p));
    md.push_str(&format!(
        "\n## Check it yourself\n\n```sh\n{}```\n",
        p.check
    ));
    md
}

/// The "Cite" section of the markdown form: BibTeX, the plain text, and the address of each file.
fn cite_markdown(st: &Shared, p: &TheoremPage) -> String {
    let mut md = String::from("\n## Cite\n\n");
    let files: Vec<String> = p
        .cites
        .iter()
        .filter_map(|c| {
            let (href, _) = c.file.as_ref()?;
            Some(format!("- {}: {}", c.label, st.cfg.url(href)))
        })
        .collect();
    for c in &p.cites {
        match c.id {
            "cite-bib" => md.push_str(&format!("```bibtex\n{}```\n\n", c.text)),
            "cite-text" => md.push_str(&format!("{}\n\n", c.text)),
            _ => {}
        }
    }
    md.push_str(&format!(
        "The citation as a file for a reference manager:\n\n{}\n",
        files.join("\n")
    ));
    md
}

/// The "Use it" section of the markdown form, with the lines the page shows, in its order.
fn use_markdown(p: &TheoremPage) -> String {
    let u = &p.use_it;
    let mut md = String::from("\n## Use it\n\n");
    if u.pair() {
        md.push_str("This record is a challenge and a solution that QED checked against each other. Their files are not a Lean library, so another project cannot require them.\n");
        for (label, path, href) in &p.use_files {
            md.push_str(&format!("\n- {label}: {path}, {href}"));
        }
        if !p.use_files.is_empty() {
            md.push('\n');
        }
        return md;
    }
    let no_repository = u.why() == "no_repository";
    if let Some(tc) = &u.lean_toolchain {
        md.push_str(&if no_repository {
            format!(
                "QED verified {} at this commit with `{tc}`, the line in its own lean-toolchain file. Lake builds a dependency with your project's Lean version, so a project that depends on it needs the same line.\n\n",
                p.project
            )
        } else {
            format!(
                "Lake builds a dependency with your project's Lean version. {} at this commit needs `{tc}`, the line in its own lean-toolchain file, so put that line in your project's lean-toolchain first.\n\n",
                p.project
            )
        });
    }
    if let (Some(toml), Some(lean), Some(pkg)) = (&u.require_toml, &u.require_lean, &u.package) {
        md.push_str(&format!(
            "Add {} to your Lake project at the commit QED verified, with the entry for the lakefile your project has. The lakefile.toml entry goes at the end of the file. Remove any other entry that requires `{pkg}` first. In lakefile.toml, Lake would use the last one it reads. In lakefile.lean, a second entry is an error.\n\nlakefile.toml:\n\n```toml\n{toml}\n```\n\nlakefile.lean:\n\n```lean\n{lean}\n```\n",
            p.project
        ));
        if let Some(shared) = &p.use_shared {
            md.push_str(&format!("\n{shared}\n"));
        }
        if let Some(up) = &u.update {
            md.push_str(&format!(
                "\nThen fetch it: run this in your project's directory.\n\n```sh\n{up}\n```\n"
            ));
        }
    }
    match u.why() {
        "no_package" => md.push_str(&format!(
            "The run behind this record has no package name for {}: it ran before QED recorded one, or QED could not read the name from the project's lakefile. QED does not guess it, so there is no require entry here. The name is the `name` in lakefile.toml, or the name after `package` in lakefile.lean, at commit {}.\n",
            p.project,
            p.commit.as_deref().unwrap_or_default()
        )),
        "no_repository" => md.push_str(&format!(
            "QED has no repository address for {}, so it shows no require entry.\n",
            p.project
        )),
        "no_commit" => {
            md.push_str("QED has no commit for this record, so it shows no require entry.\n")
        }
        _ => {}
    }
    let file: Vec<&str> = [&u.import, &u.check]
        .into_iter()
        .filter_map(|l| l.as_deref())
        .collect();
    if !file.is_empty() {
        let lead = if no_repository {
            format!(
                "Once {} is a dependency of your project, in a Lean file",
                p.project
            )
        } else {
            "In a Lean file of your project".to_string()
        };
        md.push_str(&format!("\n{lead}:\n\n```lean\n{}\n```\n", file.join("\n")));
    }
    if let Some(why) = u.missing_lines() {
        md.push_str(&format!("\n{why}\n"));
    }
    md
}

/// What happens to a package the reader's project already requires, after the `require` entries.
fn shared_sentence(project: &str) -> String {
    format!(
        "If your project already requires a package that {project} depends on, Lake keeps your revision of that package, which may differ from the one QED verified {project} with. The Environment section lists the revisions QED used."
    )
}

/// Escape a string for an HTML attribute; used by the template for data attributes.
pub fn attr(s: &str) -> String {
    esc(s)
}

/// The markdown form of a listed theorem's page, for MCP resources. `None` when not listed.
pub async fn markdown_for(
    st: &Shared,
    project: &str,
    name: &str,
) -> Result<Option<String>, sqlx::Error> {
    let Some(t) = theorems::detail(&st.db, &format!("{project}/{name}")).await? else {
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
