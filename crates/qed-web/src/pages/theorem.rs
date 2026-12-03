//! The theorem page: `/t/{project}/{Lean.Name}`.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use qed_core::read::kernels;
use qed_core::read::theorems::{self, TheoremDetail, TheoremLink};
use qed_core::read::versions;
use qed_core::read::{fields, is_standard_axiom};

use super::{
    Chrome, Mark, Meta, PageError, PageResult, breadcrumb_ld, html, markdown, marks, redirect,
    strip_html, wants_markdown,
};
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

/// The source's own `deprecated` attribute, shown as the project's.
pub struct DeprecationView {
    pub since: Option<String>,
    pub replacement: Option<String>,
    /// The replacement's page, when QED lists it in the same project.
    pub replacement_href: Option<String>,
    /// The listed replacement has this theorem's type hash.
    pub same_type: bool,
}

/// A name the theorem had at an earlier commit, and what its address does now.
pub struct FormerNameView {
    pub name: String,
    /// The commit that no longer declared the old name.
    pub commit_short: Option<String>,
    /// [`Former::old_address`].
    pub old_address: &'static str,
    /// For `redirects_elsewhere`: the name the old address leads to, and its page.
    pub elsewhere: Option<(String, String)>,
    /// The old record's version address, when the old address shows something else now.
    pub old_record_href: Option<String>,
}

/// A former name with what its address does now: `redirects_here`, `redirects_elsewhere`,
/// `listed` (a later commit declares it again) or `not_listed`.
pub struct Former {
    pub row: versions::RenameRow,
    pub old_address: &'static str,
    /// For `redirects_elsewhere`: where the old address leads.
    pub leads_to: Option<String>,
    /// The old record's statement, when it keeps a version address the old address no longer shows.
    pub old_record: Option<String>,
}

/// An earlier statement of the theorem, at its version address.
pub struct EarlierView {
    pub href: String,
    pub statement: String,
    /// "verified" or "verified, conditional", as the listing rule judged it in that run.
    pub status: &'static str,
    pub commit_short: Option<String>,
    pub date: String,
    pub date_iso: String,
}

/// What a version page says about the record it shows.
pub struct VersionView {
    pub statement_sha256: String,
    /// The current record of the name, or of the name its type continues under.
    pub current_href: String,
    pub current_name: String,
    /// The rename this statement went through, when there is one ([`RenameNow`]).
    pub rename: Option<RenameNow>,
    /// The name is listed now (with another statement).
    pub listed: bool,
}

/// A rename of a name that once had a statement, and where its type is now, for a version page and
/// record: from [`versions::statement_leads`], or for a renamed name [`versions::leads`].
pub struct RenameNow {
    /// The name it was renamed to.
    pub first: String,
    /// The commit of the run that showed the rename, shortened.
    pub commit_short: Option<String>,
    /// The listed theorem later renames with the same type carry it to; `None` when none does.
    pub end: Option<String>,
}

impl RenameNow {
    pub fn of(l: versions::Leads) -> RenameNow {
        RenameNow {
            first: l.first,
            commit_short: l.commit.as_deref().map(|c| util::short(c, 12)),
            end: l.end,
        }
    }

    /// The name a reader should go to: where the type is, else the name it was renamed to.
    pub fn current(&self) -> &str {
        self.end.as_deref().unwrap_or(&self.first)
    }

    /// "`A` was renamed to `B` at commit `c`; its type continues as `C` now.", names written by
    /// `code`.
    pub fn sentence(&self, name: &str, code: &dyn Fn(&str) -> String) -> String {
        let at = self
            .commit_short
            .as_deref()
            .map(|c| format!(" at commit {}", code(c)))
            .unwrap_or_default();
        let now = match &self.end {
            Some(e) if *e == self.first => ", which has its type now".to_string(),
            Some(e) => format!("; its type continues as {} now", code(e)),
            None => ", and no later rename carries its type to a listed theorem".to_string(),
        };
        format!(
            "{} was renamed to {}{at}{now}.",
            code(name),
            code(&self.first)
        )
    }
}

/// Where the statement `h` of `t`'s name went: its own rename, else, for a renamed name, the
/// name's rename.
pub async fn rename_now(
    st: &crate::state::AppState,
    t: &TheoremDetail,
    h: &str,
) -> Result<Option<RenameNow>, sqlx::Error> {
    if let Some(l) = versions::statement_leads(&st.db, t.project_id, &t.name, h).await? {
        return Ok(Some(RenameNow::of(l)));
    }
    if t.status == "renamed" {
        return Ok(versions::leads(&st.db, t.project_id, &t.name)
            .await?
            .map(RenameNow::of));
    }
    Ok(None)
}

impl VersionView {
    /// One sentence on the name today, with names written by `code`.
    pub fn now(&self, name: &str, code: &dyn Fn(&str) -> String) -> String {
        match (&self.rename, self.listed) {
            (Some(r), _) => r.sentence(name, code),
            (None, true) => format!("{} states something else now.", code(name)),
            (None, false) => format!("QED does not list {} now.", code(name)),
        }
    }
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
    pub bibtex: String,
    pub plain_cite: String,
    pub badge_url: String,
    pub badge_alt: &'static str,
    pub badge_md: String,
    pub badge_html: String,
    pub check: String,
    /// How to depend on it from another Lake project (`crate::lake`).
    pub use_it: crate::lake::Use,
    /// For a pair: its files, each with a label, a path and the absolute address to read it at.
    pub use_files: Vec<(String, String, String)>,
    pub api_href: String,
    pub md_href: String,
    pub pair: bool,
    /// The declaration's `deprecated` attribute.
    pub deprecation: Option<DeprecationView>,
    /// Names the theorem had before, from renames QED derived.
    pub former_names: Vec<FormerNameView>,
    /// Statements the name had at earlier commits, each at its version address.
    pub earlier: Vec<EarlierView>,
    /// More former names or earlier statements exist than the page shows.
    pub former_more: bool,
    pub earlier_more: bool,
    /// Set on a version page: an earlier statement of the name.
    pub version: Option<VersionView>,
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

/// The `statement` a theorem address names, the first if a link repeats it: an earlier statement
/// by its SHA-256. Every other parameter (a tracking tag, say) is ignored, so a link that carries
/// one still shows the page.
pub fn statement_of(query: Option<&str>) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(k, _)| k == "statement")
        .map(|(_, v)| v.into_owned())
}

/// How long a client keeps a redirect from a renamed address: a later commit may declare the old
/// name again.
pub const RENAMED_MAX_AGE: u32 = 3600;

pub async fn get(
    State(st): State<Shared>,
    Path((project, name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let path = util::theorem_path(&project, &name);
    let statement = statement_of(query.as_deref());
    match inner(&st, &project, &name, statement.as_deref(), &headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, &path),
    }
}

/// A version address: `/t/{project}/{name}?statement={sha256}`.
pub fn version_path(project: &str, name: &str, statement: &str) -> String {
    format!(
        "{}?statement={}",
        util::theorem_path(project, name),
        util::q(statement)
    )
}

async fn inner(
    st: &Shared,
    project: &str,
    name: &str,
    statement: Option<&str>,
    headers: &HeaderMap,
) -> PageResult {
    let mut as_markdown = wants_markdown(headers);
    let mut md_suffix = false;
    let mut found = theorems::detail(&st.db, &format!("{project}/{name}")).await?;
    if found.is_none()
        && let Some(stem) = name.strip_suffix(".md")
    {
        found = theorems::detail(&st.db, &format!("{project}/{stem}")).await?;
        as_markdown = found.is_some();
        md_suffix = found.is_some();
    }
    let Some(t) = found else {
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
        return Err(PageError::not_found_near(
            format!("QED has no theorem {name} in {project}"),
            "Only theorems that QED verified have pages. Check the spelling of the Lean name. These are the closest names QED has.",
            links,
        ));
    };
    if let Some(h) = statement {
        return version(st, &t, h, as_markdown).await;
    }
    // A renamed address answers 301 to the name the same type continues under. When the type
    // is carried by no later rename to a listed theorem, it shows the old record at its version
    // address.
    if t.status == "renamed"
        && let Some(l) = versions::leads(&st.db, t.project_id, &t.name).await?
    {
        if let Some(to) = l.end {
            let mut to_path = util::theorem_path(&t.project_slug, &to);
            if md_suffix {
                to_path.push_str(".md");
            }
            return Ok(redirect(
                StatusCode::MOVED_PERMANENTLY,
                &to_path,
                RENAMED_MAX_AGE,
            ));
        }
        if let Some(h) = t.current_statement_sha256.as_deref()
            && versions::record_run(&st.db, t.project_id, &t.name, h, t.kind_is_pair())
                .await?
                .is_some()
        {
            let mut to_path = version_path(&t.project_slug, &t.name, h);
            if md_suffix {
                to_path = format!(
                    "{}.md?statement={}",
                    util::theorem_path(&t.project_slug, &t.name),
                    util::q(h)
                );
            }
            return Ok(redirect(StatusCode::FOUND, &to_path, RENAMED_MAX_AGE));
        }
    }
    let listed = t.status == "verified" || t.status == "conditional";
    if !listed {
        return Ok(unlisted(st, &t));
    }
    let page = build(st, &t, None).await?;
    if as_markdown {
        return Ok(markdown(
            theorem_markdown(st, &t, &page),
            &page.meta.canonical,
            None,
        ));
    }
    Ok(html(&page, None))
}

/// The page of an earlier statement of a theorem. The current statement redirects to the theorem's
/// own address; a statement no public run of the project listed under the name is a 404.
async fn version(st: &Shared, t: &TheoremDetail, statement: &str, as_markdown: bool) -> PageResult {
    let h = statement.trim().to_ascii_lowercase();
    let path = util::theorem_path(&t.project_slug, &t.name);
    if !qed_core::read::search::is_sha256(&h) {
        return Err(PageError::NotFound {
            what: format!("{} is not a statement hash", util::clip(&h, 80)),
            hint: format!(
                "A version address names a statement by its SHA-256, 64 hexadecimal digits. The current record of {} is linked below.",
                t.name
            ),
            links: vec![(format!("{} in {}", t.name, t.project_name), path)],
        });
    }
    let listed = t.status == "verified" || t.status == "conditional";
    // The statement the name has now is shown at the name's own address, listed or not. A renamed
    // theorem's last statement keeps its version address: the old address leads elsewhere.
    if t.status != "renamed" && t.current_statement_sha256.as_deref() == Some(h.as_str()) {
        return Ok(redirect(StatusCode::FOUND, &path, 300));
    }
    let Some((v, page)) = version_page(st, t, &h, listed).await? else {
        return Err(PageError::NotFound {
            what: format!("QED has no earlier statement of {} with this hash", t.name),
            hint: "Only statements that a passing run of the project listed under this name have version addresses. The current record is linked below.".into(),
            links: vec![(format!("{} in {}", t.name, t.project_name), path)],
        });
    };
    if as_markdown {
        return Ok(markdown(
            theorem_markdown(st, &v, &page),
            &page.meta.canonical,
            Some("noindex, follow"),
        ));
    }
    Ok(html(&page, Some("noindex, follow")))
}

/// The page of the statement `h` the name of `t` had, with what the name is now; `None` when no
/// public run listed it.
async fn version_page(
    st: &Shared,
    t: &TheoremDetail,
    h: &str,
    listed: bool,
) -> Result<Option<(TheoremDetail, TheoremPage)>, PageError> {
    let Some(v) = versions::version_detail(&st.db, &t.slug, h).await? else {
        return Ok(None);
    };
    let rename = rename_now(st, t, h).await?;
    let current_name = rename
        .as_ref()
        .map(|r| r.current().to_string())
        .unwrap_or_else(|| t.name.clone());
    let view = VersionView {
        statement_sha256: h.to_string(),
        current_href: util::theorem_path(&t.project_slug, &current_name),
        current_name,
        rename,
        listed,
    };
    let page = build(st, &v, Some(view)).await?;
    Ok(Some((v, page)))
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
        "renamed" => {
            "A later commit of the project no longer declares it, so QED does not list it."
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

/// How many former names and earlier statements a page and a record show, newest first.
pub const HISTORY_LIMIT: i64 = 10;

/// The deprecation, former names and earlier statements a theorem page and its record show.
pub struct History {
    pub deprecation: Option<qed_core::deprecation::Deprecation>,
    /// The replacement's slug, when QED lists it in the same project.
    pub replacement_slug: Option<String>,
    pub former: Vec<Former>,
    pub earlier: Vec<versions::Version>,
    /// More exist than [`HISTORY_LIMIT`].
    pub former_more: bool,
    pub earlier_more: bool,
}

/// Read a theorem's [`History`]. A version record has no former names and no earlier statements of
/// its own: its notice links the current record, which has them.
pub async fn history(
    st: &crate::state::AppState,
    t: &TheoremDetail,
    is_version: bool,
) -> Result<History, sqlx::Error> {
    let deprecation = t.deprecated.get();
    let replacement_slug = t.deprecated.replacement_slug.clone();
    if is_version {
        return Ok(History {
            deprecation,
            replacement_slug,
            former: vec![],
            earlier: vec![],
            former_more: false,
            earlier_more: false,
        });
    }
    let mut former = Vec::new();
    let mut rows = versions::former_names(&st.db, t.project_id, &t.name, HISTORY_LIMIT + 1).await?;
    let former_more = rows.len() as i64 > HISTORY_LIMIT;
    rows.truncate(HISTORY_LIMIT as usize);
    for row in rows {
        let (old_address, leads_to) = match row.from_status.as_deref() {
            Some("renamed") => match versions::leads(&st.db, t.project_id, &row.from_name).await? {
                Some(versions::Leads { end: Some(n), .. }) if n == t.name => {
                    ("redirects_here", None)
                }
                Some(versions::Leads { end: Some(n), .. }) => ("redirects_elsewhere", Some(n)),
                Some(versions::Leads { end: None, .. }) => ("old_record", None),
                None => ("not_listed", None),
            },
            Some("verified" | "conditional") => ("listed", None),
            _ => ("not_listed", None),
        };
        // The old record keeps its version address; it is linked whenever the old address, or this
        // page, shows another statement than the old one.
        let shows_something_else = match old_address {
            "listed" => row.from_current_statement_sha256 != row.from_statement_sha256,
            "redirects_here" => {
                t.current_statement_sha256.is_some()
                    && row.from_statement_sha256 != t.current_statement_sha256
            }
            "redirects_elsewhere" => false,
            _ => true,
        };
        let old_record = match &row.from_statement_sha256 {
            Some(h)
                if shows_something_else
                    && versions::record_run(&st.db, t.project_id, &row.from_name, h, false)
                        .await?
                        .is_some() =>
            {
                Some(h.clone())
            }
            _ => None,
        };
        former.push(Former {
            row,
            old_address,
            leads_to,
            old_record,
        });
    }
    let mut earlier = versions::earlier(
        &st.db,
        t.project_id,
        &t.name,
        t.current_statement_sha256
            .as_deref()
            .or(t.statement_sha256.as_deref()),
        t.kind_is_pair(),
        HISTORY_LIMIT + 1,
    )
    .await?;
    let earlier_more = earlier.len() as i64 > HISTORY_LIMIT;
    earlier.truncate(HISTORY_LIMIT as usize);
    Ok(History {
        deprecation,
        replacement_slug,
        former,
        earlier,
        former_more,
        earlier_more,
    })
}

/// Build the page's view model. Shared with the markdown form. `version` is set for an earlier
/// statement's page.
pub async fn build(
    st: &Shared,
    t: &TheoremDetail,
    version: Option<VersionView>,
) -> Result<TheoremPage, PageError> {
    let path = match &version {
        Some(v) => version_path(&t.project_slug, &t.name, &v.statement_sha256),
        None => util::theorem_path(&t.project_slug, &t.name),
    };
    let hist = history(st, t, version.is_some()).await?;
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
                note = if version.is_some() {
                    "Statement differed from this one".into()
                } else {
                    "Statement differed from the current one".into()
                };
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
    let year = t
        .last_verified_at
        .map(|d| d.format("%Y").to_string())
        .unwrap_or_default();
    let commit_short = commit
        .as_deref()
        .map(|c| util::short(c, 12))
        .unwrap_or_default();
    let pair = t.candidate_kind.as_deref() == Some("pair");
    let where_text = match (&t.module, pair) {
        (Some(m), false) => format!("module {m}"),
        (_, true) => "challenge and solution files".into(),
        _ => "project".into(),
    };
    let key = format!("qed:{}:{}", t.project_slug, t.name).replace(['{', '}', ',', ' '], "");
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
    let doi_line = doi
        .as_ref()
        .map(|d| format!("  doi          = {{{d}}},\n"))
        .unwrap_or_default();
    let bibtex = format!(
        "@misc{{{key},\n  title        = {{{{{}}}}},\n  author       = {{{{{} contributors}}}},\n  howpublished = {{Lean 4 theorem in {}, {}, commit {}}},\n  note         = {{Verified by QED on {}{}, verification {}{}. QED checked the Lean statement only.}},\n  year         = {{{year}}},\n{doi_line}  url          = {{{url}}}\n}}",
        render::tex(&heading),
        render::tex(&t.project_name),
        render::tex(&t.project_name),
        render::tex(&where_text),
        commit_short,
        t.last_verified_at
            .as_ref()
            .map(util::iso_day)
            .unwrap_or_default(),
        render::tex(&condition),
        t.verification_id.map(|v| v.to_string()).unwrap_or_default(),
        t.log_seq
            .map(|s| format!(", log entry {s}"))
            .unwrap_or_default(),
    );
    let plain_cite = format!(
        "{}. Lean 4 theorem in {} ({}, commit {}). Verified by QED on {}{condition}. {}",
        heading, t.project_name, where_text, commit_short, verified_on, url
    );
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
    if version.is_some() {
        description = format!(
            "An earlier statement of {} in {}, verified by QED on {}. Lean statement: {}",
            t.name,
            t.project_name,
            verified_on,
            util::clip(t.type_text.as_deref().unwrap_or(""), 140)
        );
        if t.status == "conditional" {
            description.push_str(&format!(" Conditional on {}.", other_axioms.join(", ")));
        }
    }
    let mut meta = Meta::new(st, &path, &heading, &description);
    meta.title = match &version {
        Some(_) => format!("{} (earlier statement) · {} · QED", heading, t.project_name),
        None => format!("{} · {} · QED", heading, t.project_name),
    };
    if version.is_some() {
        meta = meta.noindex();
    }
    meta.og_type = "article";
    // A version page keeps the site's card: the theorem's card shows its current statement.
    if version.is_none() {
        meta.og_image = st.cfg.url(&format!(
            "/og/t/{}/{}.png",
            util::seg(&t.project_slug),
            util::seg(&t.name)
        ));
    }
    meta.og_image_alt = format!(
        "QED. {} in {}, verified on {}.",
        heading, t.project_name, verified_on
    );
    let md_href = match &version {
        Some(v) => format!(
            "{}.md?statement={}",
            util::theorem_path(&t.project_slug, &t.name),
            util::q(&v.statement_sha256)
        ),
        None => format!("{path}.md"),
    };
    meta.markdown = Some(md_href.clone());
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
        bibtex,
        plain_cite,
        badge_url,
        badge_alt,
        badge_md,
        badge_html,
        check,
        use_it,
        use_files,
        api_href: match &version {
            Some(v) => format!(
                "/api/v1/theorems/{}/{}?statement={}",
                util::seg(&t.project_slug),
                util::seg(&t.name),
                util::q(&v.statement_sha256)
            ),
            None => format!(
                "/api/v1/theorems/{}/{}",
                util::seg(&t.project_slug),
                util::seg(&t.name)
            ),
        },
        md_href,
        pair,
        deprecation: hist.deprecation.map(|d| DeprecationView {
            since: d.since,
            replacement_href: hist.replacement_slug.as_deref().map(util::slug_path),
            replacement: d.replacement,
            same_type: t.deprecated.replacement_same_type.unwrap_or(false),
        }),
        former_names: hist
            .former
            .iter()
            .map(|f| FormerNameView {
                name: f.row.from_name.clone(),
                commit_short: f.row.commit.as_deref().map(|c| util::short(c, 12)),
                old_address: f.old_address,
                elsewhere: f
                    .leads_to
                    .as_ref()
                    .map(|n| (n.clone(), util::theorem_path(&t.project_slug, n))),
                old_record_href: f
                    .old_record
                    .as_deref()
                    .map(|h| version_path(&t.project_slug, &f.row.from_name, h)),
            })
            .collect(),
        earlier: hist
            .earlier
            .iter()
            .map(|e| EarlierView {
                href: version_path(&t.project_slug, &t.name, &e.statement_sha256),
                statement: util::clip(super::list_statement(&e.type_text), 120),
                status: if e.status == "conditional" {
                    "verified, conditional"
                } else {
                    "verified"
                },
                commit_short: e.commit.as_deref().map(|c| util::short(c, 12)),
                date: util::day(&e.finished_at),
                date_iso: util::rfc3339(&e.finished_at),
            })
            .collect(),
        former_more: hist.former_more,
        earlier_more: hist.earlier_more,
        version,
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
    if let Some(v) = &p.version {
        md.push_str(&format!(
            "{}\n\n",
            version_sentence(&t.name, &t.project_name, p, v, &|h| st.cfg.url(h))
        ));
    }
    if let Some(d) = &p.deprecation {
        md.push_str(&format!(
            "{}\n\n",
            deprecation_sentence(&t.project_name, d, &|h| st.cfg.url(h))
        ));
    }
    for f in &p.former_names {
        md.push_str(&format!(
            "{}{}\n\n",
            former_sentence(f, &t.project_name, &md_code),
            f.old_record_href
                .as_deref()
                .map(|h| format!(" The old record: {}", st.cfg.url(h)))
                .unwrap_or_default()
        ));
    }
    if p.former_more {
        md.push_str(&format!(
            "These are its newest {HISTORY_LIMIT} former names. It had more.\n\n"
        ));
    }
    if !p.earlier.is_empty() {
        md.push_str(&format!(
            "{} had other statements at earlier commits{}:\n\n",
            md_code(&t.name),
            if p.earlier_more {
                format!(", more than {HISTORY_LIMIT}; these are the newest")
            } else {
                String::new()
            }
        ));
        for e in &p.earlier {
            md.push_str(&format!(
                "- {} {}{}: {}\n",
                e.status,
                e.date,
                e.commit_short
                    .as_deref()
                    .map(|c| format!(", commit {c}"))
                    .unwrap_or_default(),
                st.cfg.url(&e.href)
            ));
        }
        md.push('\n');
    }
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
    md.push_str(&format!(
        "\n## Cite\n\n```bibtex\n{}\n```\n\n## Check it yourself\n\n```sh\n{}```\n",
        p.bibtex, p.check
    ));
    md
}

/// What a former name's notice says, with names written by `code`.
fn former_sentence(f: &FormerNameView, project: &str, code: &dyn Fn(&str) -> String) -> String {
    let at = f
        .commit_short
        .as_deref()
        .map(|c| format!(", renamed at commit {c}"))
        .unwrap_or_default();
    let now = match (f.old_address, &f.elsewhere) {
        ("redirects_here", _) => "The old address leads here.".to_string(),
        ("redirects_elsewhere", Some((n, _))) => {
            format!("The old address leads to {} now.", code(n))
        }
        ("listed", _) => format!("QED lists {} again.", code(&f.name)),
        ("old_record", _) => format!(
            "No later rename carries its type to a listed theorem, so the old address shows the old record of {}.",
            code(&f.name)
        ),
        _ => format!("QED does not list {} now.", code(&f.name)),
    };
    format!("Formerly {} in {project}{at}. {now}", code(&f.name))
}

/// Text from a source as a markdown code span: fenced with one backtick more than the longest run of
/// backticks in it, so that nothing in it reads as markdown (CommonMark, "Code spans").
fn md_code(s: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in s.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let pad = if s.starts_with('`') || s.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{s}{pad}{fence}")
}

/// "Deprecated in Mathlib since `2025-01-15`. The project names `Nat.foo` instead." for the
/// markdown form.
fn deprecation_sentence(
    project: &str,
    d: &DeprecationView,
    url: &dyn Fn(&str) -> String,
) -> String {
    let mut out = format!("Deprecated in {project}");
    if let Some(s) = &d.since {
        out.push_str(&format!(" since {}", md_code(s)));
    }
    out.push('.');
    if let Some(r) = &d.replacement {
        out.push_str(&format!(" The project names {}", md_code(r)));
        if let Some(h) = &d.replacement_href {
            out.push_str(&format!(" ({})", url(h)));
        }
        out.push_str(" instead.");
        match (&d.replacement_href, d.same_type) {
            (None, _) => out.push_str(&format!(" QED lists no theorem of that name in {project}.")),
            (Some(_), false) => {
                out.push_str(" It states something else; read its statement before you use it.")
            }
            (Some(_), true) => {}
        }
    }
    out.push_str(" (From the project's own `deprecated` attribute.)");
    out
}

/// What a version page says first, for the markdown form.
fn version_sentence(
    name: &str,
    project: &str,
    p: &TheoremPage,
    v: &VersionView,
    url: &dyn Fn(&str) -> String,
) -> String {
    let at = if p.commit_short.is_empty() {
        String::new()
    } else {
        format!(" at commit {}", p.commit_short)
    };
    format!(
        "This is an earlier statement of {} in {project}, {} by QED on {}{at}. {} The current record of {}: {}",
        md_code(name),
        if p.conditional {
            "verified, conditional,"
        } else {
            "verified"
        },
        p.verified_on,
        v.now(name, &md_code),
        md_code(&v.current_name),
        url(&v.current_href)
    )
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
    if let Some(tc) = &u.lean_toolchain {
        md.push_str(&format!(
            "Lake builds a dependency with your project's Lean version. {} at this commit needs `{tc}`, the line in its own lean-toolchain file, so put that line in your project's lean-toolchain first.\n\n",
            p.project
        ));
    }
    if let (Some(toml), Some(lean), Some(pkg)) = (&u.require_toml, &u.require_lean, &u.package) {
        md.push_str(&format!(
            "Add {} to your Lake project at the commit QED verified, with the entry for the lakefile your project has. The lakefile.toml entry goes at the end of the file. Remove any other entry that requires `{pkg}` first: Lake uses the last one it reads.\n\nlakefile.toml:\n\n```toml\n{toml}\n```\n\nlakefile.lean:\n\n```lean\n{lean}\n```\n",
            p.project
        ));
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
        md.push_str(&format!(
            "\nIn a Lean file of your project:\n\n```lean\n{}\n```\n",
            file.join("\n")
        ));
    }
    if let Some(why) = u.missing_lines() {
        md.push_str(&format!("\n{why}\n"));
    }
    md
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
    let Some(mut t) = theorems::detail(&st.db, &format!("{project}/{name}")).await? else {
        return Ok(None);
    };
    // A renamed address gives the new name's page, as the page's 301 would; when no rename carries
    // its type on, the old record's page, as the page's 302 would.
    if t.status == "renamed" {
        if let Some(to) = versions::current_name(&st.db, t.project_id, &t.name).await?
            && let Some(n) = theorems::detail(&st.db, &format!("{}/{to}", t.project_slug)).await?
        {
            t = n;
        } else if let Some(h) = t.current_statement_sha256.clone() {
            return match version_page(st, &t, &h, false).await {
                Ok(Some((v, page))) => Ok(Some(theorem_markdown(st, &v, &page))),
                Ok(None) => Ok(None),
                Err(PageError::Db(e)) => Err(e),
                Err(_) => Ok(None),
            };
        }
    }
    if t.status != "verified" && t.status != "conditional" {
        return Ok(None);
    }
    match build(st, &t, None).await {
        Ok(page) => Ok(Some(theorem_markdown(st, &t, &page))),
        Err(PageError::Db(e)) => Err(e),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::md_code;

    #[test]
    fn source_text_is_a_code_span_in_markdown() {
        assert_eq!(md_code("2025-01-15"), "`2025-01-15`");
        assert_eq!(
            md_code("[x](https://e.example)"),
            "`[x](https://e.example)`"
        );
        assert_eq!(md_code("a`b"), "``a`b``");
        assert_eq!(md_code("`a``"), "``` `a`` ```");
    }
}
