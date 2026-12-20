//! `/search`: search by Lean statement ("has this been proved already?"). A search by words lives
//! in Explore; `/search?q=` keeps its old links working by sending them there.

use askama::Template;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_core::read::search;
use qed_core::read::statement::MAX_STATEMENT_BYTES;
use serde::Deserialize;

use super::explore::Card;
use super::{Chrome, Meta, PageResult, html};
use crate::state::Shared;
use crate::util;

#[derive(Deserialize, Default, Clone)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    /// `statement` asks "has this been proved already?" for `statement`.
    pub mode: Option<String>,
    pub statement: Option<String>,
}

/// The answer to "has this been proved already?". Every theorem in it is a candidate found from
/// the text, shown with its whole statement.
pub struct Found {
    pub answer: String,
    /// Theorems with a similar statement: the same shape first, then by score.
    pub similar: Vec<Card>,
    /// Theorems whose statement reads as the negation of the statement given, or the other way.
    pub negations: Vec<Card>,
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

/// "Has this been proved already?" for `text`.
async fn find(st: &Shared, text: &str) -> Result<Found, sqlx::Error> {
    let m = search::find_statement(&st.db, Some(text), None, None, 10).await?;
    let card = |r: &qed_core::read::theorems::TheoremRow, why: String| {
        let mut c = Card::whole(r);
        c.used = Some(why);
        c
    };
    let mut similar: Vec<Card> = m
        .by_shape
        .iter()
        .map(|r| card(r, "Same text apart from names".into()))
        .collect();
    similar.extend(
        m.similar
            .iter()
            .map(|(r, score)| card(r, format!("Text similarity {score:.2}"))),
    );
    Ok(Found {
        answer: crate::api::answer_text(&m, true, crate::api::Surface::Site),
        similar,
        negations: m
            .negations
            .iter()
            .map(|r| card(r, "Reads as the negation".into()))
            .collect(),
    })
}

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub statement: String,
    pub found: Option<Found>,
}

pub async fn get(State(st): State<Shared>, Query(q): Query<SearchQuery>) -> Response {
    if q.mode.as_deref() != Some("statement") && q.statement.is_none() {
        return to_explore(&q);
    }
    let r: PageResult = async {
        let mut statement = q.statement.unwrap_or_default();
        statement.truncate(statement.floor_char_boundary(MAX_STATEMENT_BYTES));
        let found = if statement.trim().is_empty() {
            None
        } else {
            Some(find(&st, &statement).await?)
        };
        let mut meta = Meta::new(
            &st,
            "/search",
            "Search by Lean statement",
            "Paste a Lean statement to see whether QED has verified it, a similar statement or its negation.",
        );
        meta.canonical = st.cfg.url("/search?mode=statement");
        if found.is_some() {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        Ok(html(
            &SearchPage {
                meta,
                chrome: Chrome::new(&st, "explore"),
                statement,
                found,
            },
            robots,
        ))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/search"))
}

/// A search by words, field or status: Explore answers it.
fn to_explore(q: &SearchQuery) -> Response {
    let mut parts = Vec::new();
    for (key, value) in [("q", &q.q), ("field", &q.field), ("status", &q.status)] {
        if let Some(v) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            parts.push(format!("{key}={}", util::q(v)));
        }
    }
    let to = if parts.is_empty() {
        "/explore".to_string()
    } else {
        format!("/explore?{}", parts.join("&"))
    };
    let mut r = StatusCode::PERMANENT_REDIRECT.into_response();
    if let Ok(v) = HeaderValue::from_str(&to) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}
