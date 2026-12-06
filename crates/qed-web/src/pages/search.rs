//! `/search`: registry search, with PISA's declaration search mapped onto listed theorems when a
//! checker is configured.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use qed_core::read::theorems::{self, RecentKey, Sort};
use qed_core::read::{LISTED, fields, native_search, registry, search, stats};
use serde::Deserialize;

use super::{Chrome, Meta, PageResult, Row, html};
use crate::state::Shared;
use crate::util;

const PAGE: i64 = 25;

#[derive(Deserialize, Default, Clone)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub project: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    /// Where the page starts: the cursor of the previous page's last result.
    pub after: Option<String>,
    /// Continue the published QED proof results.
    pub native_after: Option<String>,
    /// `1` returns only the results fragment, for the search-as-you-type script.
    pub partial: Option<String>,
    /// `statement` asks "has this been proved already?" for `statement`.
    pub mode: Option<String>,
    pub statement: Option<String>,
}

/// The answer to "has this been proved already?". Every theorem in it is a candidate found from
/// the text, shown with its whole statement.
pub struct Found {
    pub answer: String,
    /// Theorems with a similar statement: the same shape first, then by score.
    pub similar: Vec<Row>,
    /// Theorems whose statement reads as the negation of the statement given, or the other way.
    pub negations: Vec<Row>,
}

/// Does a search look like a Lean statement rather than words?
pub(crate) fn looks_like_statement(q: &str) -> bool {
    let t = q.trim_start();
    t.starts_with("theorem ")
        || t.starts_with("lemma ")
        || (t.contains(" : ")
            && t.chars()
                .any(|c| matches!(c, '=' | '≤' | '<' | '→' | '↔' | '∀' | '∃' | '¬')))
}

/// "Has this been proved already?" for `text`. Close statements by score are listed only when the
/// person asked by statement, not when a search for words looked like one.
async fn find(st: &Shared, text: &str, close: bool) -> Result<Found, sqlx::Error> {
    let m = search::find_statement(&st.db, Some(text), None, None, 10).await?;
    let mut similar: Vec<Row> = m
        .by_shape
        .iter()
        .map(|r| {
            let mut row = Row::with_whole_statement(r);
            row.extra = Some("the same text apart from names".into());
            row
        })
        .collect();
    if close {
        similar.extend(m.similar.iter().map(|(r, score)| {
            let mut row = Row::with_whole_statement(r);
            row.extra = Some(format!("text similarity {score:.2}"));
            row
        }));
    }
    Ok(Found {
        answer: crate::api::answer_text(&m, true, crate::api::Surface::Site),
        similar,
        negations: m.negations.iter().map(Row::with_whole_statement).collect(),
    })
}

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub q: String,
    pub project: String,
    pub field: String,
    pub status: String,
    pub projects: Vec<(String, String)>,
    pub fields: Vec<(String, String)>,
    pub results: Results,
    pub statement_mode: bool,
    pub statement: String,
    pub found: Option<Found>,
    /// Whether search by meaning runs: only with a Lean checker configured.
    pub by_meaning: bool,
}

#[derive(Template)]
#[template(path = "parts/results.html")]
pub struct Results {
    pub searched: bool,
    pub count: String,
    pub rows: Vec<Row>,
    pub semantic: Vec<Row>,
    pub semantic_note: Option<String>,
    pub prev: Option<String>,
    pub next: Option<String>,
    pub native: Vec<NativeRow>,
    pub native_page: bool,
    pub native_prev: Option<String>,
    pub native_next: Option<String>,
}

pub struct NativeRow {
    href: String,
    name_html: String,
    statement: String,
    project: String,
    release: String,
    date: String,
    date_iso: String,
    conditional: bool,
}

impl From<native_search::Proof> for NativeRow {
    fn from(proof: native_search::Proof) -> Self {
        Self {
            href: crate::proof_graph::path(proof.release_id, &proof.name),
            name_html: super::name_html(&proof.name),
            statement: util::clip(super::list_statement(&proof.statement), 220),
            project: format!("{} / {}", proof.account, proof.project),
            release: format!("/r/{}", proof.release_id),
            date: util::day(&proof.verified_at),
            date_iso: util::rfc3339(&proof.verified_at),
            conditional: proof.status == "conditional",
        }
    }
}

pub async fn get(State(st): State<Shared>, Query(q): Query<SearchQuery>) -> Response {
    let r: PageResult = async {
        let statement_mode = q.mode.as_deref() == Some("statement");
        let statement = q.statement.clone().unwrap_or_default().chars().take(20_000).collect::<String>();
        let text = q.q.clone().unwrap_or_default().chars().take(300).collect::<String>();
        let found = if statement_mode && !statement.trim().is_empty() {
            Some(find(&st, &statement, true).await?)
        } else if !statement_mode && looks_like_statement(&text) {
            Some(find(&st, &text, false).await?).filter(|f| !f.similar.is_empty() || !f.negations.is_empty())
        } else {
            None
        };
        let filters = search::Filters {
            project: q.project.clone().filter(|p| !p.is_empty()),
            field: q.field.clone().filter(|f| !f.is_empty()).map(|f| fields::matching_ids(&f)),
            status: q.status.clone().filter(|s| !s.is_empty()),
            ..Default::default()
        };
        let searched = !text.trim().is_empty() || filters.project.is_some() || filters.field.is_some();
        let after = q.after.clone().filter(|a| !a.is_empty());
        let first_page = after.is_none();
        let native_after = q.native_after.as_deref().and_then(search::SearchKey::decode);
        let native_page = native_after.is_some();
        let native = if first_page && !statement_mode && !text.trim().is_empty()
            && filters.project.is_none() && filters.field.is_none()
        {
            let status = filters.status.as_deref().filter(|s| LISTED.contains(s));
            Some(native_search::search(&st.db, &text, status, native_after, PAGE).await?)
        } else {
            None
        };
        let has_native = native.as_ref().is_some_and(|page| !page.proofs.is_empty());
        // Words or a name: ranked matches. Filters alone: the newest verified theorems.
        let (rows, count, next) = if native_page {
            (vec![], String::new(), None)
        } else if !text.trim().is_empty() {
            let r = search::search(&st.db, &text, &filters, after.as_deref().and_then(search::SearchKey::decode), PAGE).await?;
            let kind = if has_native { "imported theorem" } else { "verified theorem" };
            let count = if r.capped {
                format!("More than {} {kind}s match. Add a word, or choose a project or a field, to narrow them.", util::n(search::MATCH_CAP))
            } else if r.partial && r.total > 0 {
                format!("No {kind} matches every word. {} match some of them.", util::n(r.total))
            } else if r.total == 0 && first_page {
                format!("No {kind} matches.")
            } else {
                format!("{} {kind}{} match{}.", util::n(r.total), if r.total == 1 { "" } else { "s" }, if r.total == 1 { "es" } else { "" })
            };
            (r.rows, count, r.next.map(|k| k.encode()))
        } else if searched {
            let project = match &filters.project {
                Some(slug) => registry::project(&st.db, slug).await?,
                None => None,
            };
            let filter = theorems::RecentFilter {
                project: project.as_ref().map(|p| p.id),
                fields: filters.field.clone(),
                status: filters.status.clone(),
                ..Default::default()
            };
            let rows = theorems::recent_page(&st.db, &filter, Sort::FirstVerified, after.as_deref().and_then(RecentKey::decode), PAGE + 1).await?;
            let more = rows.len() as i64 > PAGE;
            let rows: Vec<_> = rows.into_iter().take(PAGE as usize).collect();
            let next = if more { rows.last().and_then(|r| RecentKey::of(r, Sort::FirstVerified)).map(|k| k.encode()) } else { None };
            let total = match (&project, &q.field.as_ref().filter(|f| !f.is_empty()), &filters.status) {
                (Some(p), None, None) => Some(p.theorems),
                (None, Some(f), None) => Some(stats::field(&st.db, f).await?),
                _ => None,
            };
            let count = match total {
                Some(n) => format!("{}, newest first.", util::plural(n, "verified theorem", "verified theorems")),
                None => "Verified theorems, newest first.".to_string(),
            };
            (rows, count, next)
        } else {
            (vec![], String::new(), None)
        };
        // One theorem with exactly the name asked for: go to it.
        let exact: Vec<&theorems::TheoremRow> = rows.iter().filter(|r| r.name == text.trim()).collect();
        if first_page && !statement_mode && !has_native && q.partial.as_deref() != Some("1") && exact.len() == 1 {
            return Ok(axum::response::Redirect::to(&util::slug_path(&exact[0].slug)).into_response());
        }
        // PISA's semantic hits that QED lists and the registry search did not already return.
        let mut semantic = Vec::new();
        let mut semantic_note = None;
        if first_page && !native_page && text.trim().len() >= 3 && st.pisa.configured() {
            match st.pisa.search(&text, 10).await {
                Ok(hits) => {
                    let names: Vec<String> = hits.into_iter().map(|h| h.name).filter(|n| !rows.iter().any(|r| &r.name == n)).collect();
                    semantic = search::by_exact_names(&st.db, &names).await?;
                    if filters.project.is_some() {
                        semantic.retain(|r| Some(&r.project_slug) == filters.project.as_ref());
                    }
                    if st.pisa.is_fake() && !semantic.is_empty() {
                        semantic_note = Some("These come from the fake PISA search used in development.".into());
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "PISA search failed");
                    semantic_note = Some("Search by meaning is not available right now. The results above match names and words.".into());
                }
            }
        }
        let mut base = format!("/search?q={}", util::q(&text));
        for (k, v) in [("project", &filters.project), ("status", &filters.status)] {
            if let Some(v) = v {
                base.push_str(&format!("&{k}={}", util::q(v)));
            }
        }
        if let Some(f) = q.field.as_ref().filter(|f| !f.is_empty()) {
            base.push_str(&format!("&field={}", util::q(f)));
        }
        let native_next = native.as_ref().and_then(|page| page.next)
            .map(|key| format!("{base}&native_after={}", util::q(&key.encode())));
        let mut count = if has_native {
            let shown = native.as_ref().map_or(0, |page| page.proofs.len()) as i64;
            let shown = util::plural(shown, "published QED proof", "published QED proofs");
            if count.is_empty() {
                format!("{shown} on this page.")
            } else {
                format!("{count} {shown} on this page.")
            }
        } else {
            count
        };
        if native.as_ref().is_some_and(|page| page.capped) {
            if !count.is_empty() {
                count.push(' ');
            }
            count.push_str("More published QED proofs match than QED can rank. Add a word to narrow the results.");
        }
        let results = Results {
            searched,
            count,
            rows: rows.iter().map(Row::from).collect(),
            semantic: semantic.iter().map(Row::from).collect(),
            semantic_note,
            prev: (!first_page).then(|| base.clone()),
            next: next.map(|n| format!("{base}&after={}", util::q(&n))),
            native: native.into_iter().flat_map(|page| page.proofs).map(NativeRow::from).collect(),
            native_page,
            native_prev: native_page.then_some(base),
            native_next,
        };
        if q.partial.as_deref() == Some("1") {
            let body = results.render().unwrap_or_default();
            return Ok((
                [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"), (axum::http::header::CACHE_CONTROL, "no-cache")],
                [("x-robots-tag", "noindex")],
                body,
            )
                .into_response_parts());
        }
        let title = if statement_mode {
            "Has this been proved already?".to_string()
        } else if text.trim().is_empty() {
            "Search".to_string()
        } else {
            format!("Search: {}", util::clip(&text, 60))
        };
        let mut meta = Meta::new(&st, "/search", &title, if st.pisa.configured() {
            "Search the theorems QED has verified by Lean name, by words in the statement or docstring, or by meaning. Paste a Lean statement to see whether QED has verified it already."
        } else {
            "Search the theorems QED has verified by Lean name or by words in the statement or docstring. Paste a Lean statement to see whether QED has verified it already."
        });
        if statement_mode {
            meta.canonical = st.cfg.url("/search?mode=statement");
        }
        if searched || found.is_some() || statement_mode {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        let projects = registry::projects(&st.db, None).await?.into_iter().map(|p| (p.slug, p.name)).collect();
        let page_view = SearchPage {
            meta,
            chrome: Chrome::new(&st, "search", vec![]),
            q: text,
            project: q.project.clone().unwrap_or_default(),
            field: q.field.clone().unwrap_or_default(),
            status: q.status.clone().unwrap_or_default(),
            projects,
            fields: fields::FIELDS.iter().map(|f| (f.id.to_string(), if f.is_top() { f.name.to_string() } else { format!("  {}", f.name) })).collect(),
            results,
            statement_mode,
            statement,
            found,
            by_meaning: st.pisa.configured(),
        };
        Ok(html(&page_view, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/search"))
}

trait IntoParts {
    fn into_response_parts(self) -> Response;
}

impl<A, B, C> IntoParts for (A, B, C)
where
    (A, B, C): IntoResponse,
{
    fn into_response_parts(self) -> Response {
        IntoResponse::into_response(self)
    }
}
