//! `/search`: registry search, with PISA's declaration search mapped onto listed theorems.

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use qed_core::read::{fields, registry, search};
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
    pub page: Option<i64>,
    /// `1` returns only the results fragment, for the search-as-you-type script.
    pub partial: Option<String>,
    /// `statement` asks "has this been proved already?" for `statement`.
    pub mode: Option<String>,
    pub statement: Option<String>,
}

/// The answer to "has this been proved already?".
pub struct Found {
    pub answer: String,
    pub exact: Vec<(Row, &'static str)>,
    pub similar: Vec<Row>,
}

/// Does a search look like a Lean statement rather than words?
fn looks_like_statement(q: &str) -> bool {
    let t = q.trim_start();
    t.starts_with("theorem ")
        || t.starts_with("lemma ")
        || (t.contains(" : ")
            && t.chars()
                .any(|c| matches!(c, '=' | '≤' | '<' | '→' | '↔' | '∀' | '∃' | '¬')))
}

async fn find(st: &Shared, text: &str) -> Result<Found, sqlx::Error> {
    let m = search::find_statement(&st.db, Some(text), None, 10).await?;
    let mut exact: Vec<(Row, &'static str)> = m
        .by_hash
        .iter()
        .map(|r| (Row::from(r), "same type"))
        .collect();
    exact.extend(
        m.by_text
            .iter()
            .map(|r| (Row::from(r), "same statement text")),
    );
    let mut similar: Vec<Row> = m.similar.iter().map(Row::from).collect();
    if let Ok(hits) = st.pisa.search(text, 8).await {
        let seen: Vec<String> = m
            .by_hash
            .iter()
            .chain(&m.by_text)
            .chain(&m.similar)
            .map(|r| r.name.clone())
            .collect();
        let names: Vec<String> = hits
            .into_iter()
            .map(|h| h.name)
            .filter(|n| !seen.contains(n))
            .collect();
        similar.extend(
            search::by_exact_names(&st.db, &names)
                .await?
                .iter()
                .map(Row::from),
        );
    }
    let answer = if !m.by_hash.is_empty() {
        "Yes. QED has verified a theorem with exactly this type."
    } else if !m.by_text.is_empty() {
        "Probably. QED has verified a theorem whose statement reads the same. The same text can elaborate differently under other imports, so compare the type on its page."
    } else {
        "QED has not verified this statement. The closest verified statements follow."
    };
    Ok(Found {
        answer: answer.into(),
        exact,
        similar,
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
}

pub async fn get(State(st): State<Shared>, Query(q): Query<SearchQuery>) -> Response {
    let r: PageResult = async {
        let statement_mode = q.mode.as_deref() == Some("statement");
        let statement = q.statement.clone().unwrap_or_default().chars().take(20_000).collect::<String>();
        let text = q.q.clone().unwrap_or_default().chars().take(300).collect::<String>();
        let found = if statement_mode && !statement.trim().is_empty() {
            Some(find(&st, &statement).await?)
        } else if !statement_mode && looks_like_statement(&text) {
            Some(find(&st, &text).await?).filter(|f| !f.exact.is_empty())
        } else {
            None
        };
        let page = q.page.unwrap_or(1).clamp(1, 400);
        let filters = search::Filters {
            project: q.project.clone().filter(|p| !p.is_empty()),
            field: q.field.clone().filter(|f| !f.is_empty()).map(|f| fields::matching_ids(&f)),
            status: q.status.clone().filter(|s| !s.is_empty()),
        };
        let searched = !text.trim().is_empty() || filters.project.is_some() || filters.field.is_some();
        let (rows, total) = if searched {
            let r = search::search(&st.db, &text, &filters, PAGE, (page - 1) * PAGE).await?;
            (r.rows, r.total)
        } else {
            (vec![], 0)
        };
        // PISA's semantic hits that QED lists and the registry search did not already return.
        let mut semantic = Vec::new();
        let mut semantic_note = None;
        if page == 1 && text.trim().len() >= 3 {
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
        let pages = (total + PAGE - 1) / PAGE;
        let results = Results {
            searched,
            count: if searched {
                if total == 0 {
                    "No verified theorem matches.".into()
                } else {
                    format!("{} verified theorem{} match{}.", util::n(total), if total == 1 { "" } else { "s" }, if total == 1 { "es" } else { "" })
                }
            } else {
                String::new()
            },
            rows: rows.iter().map(Row::from).collect(),
            semantic: semantic.iter().map(Row::from).collect(),
            semantic_note,
            prev: (page > 1).then(|| format!("{base}&page={}", page - 1)),
            next: (page < pages).then(|| format!("{base}&page={}", page + 1)),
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
        let mut meta = Meta::new(&st, "/search", &title, "Search the theorems QED has verified by Lean name, by words in the statement or docstring, or by meaning. Paste a Lean statement to see whether QED has verified it already.");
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
    (A, B, C): axum::response::IntoResponse,
{
    fn into_response_parts(self) -> Response {
        axum::response::IntoResponse::into_response(self)
    }
}
