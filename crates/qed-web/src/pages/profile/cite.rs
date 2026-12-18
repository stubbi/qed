//! `cite.bib` and `cite.json`: the profile's verified results as one dataset, for a CV or a
//! paper; `feed.xml`: its newest results as an Atom feed. Entries for single results stay on
//! result pages.

use axum::response::Response;
use chrono::{Datelike, Utc};
use qed_core::read::theorems::{self, RecentFilter, Sort};

use super::super::PageResult;
use super::{Sub, Who};
use crate::seo;
use crate::state::Shared;

/// Results in the feed.
const FEED: i64 = 50;

/// A name as BibTeX text: braces and backslashes dropped, its special characters escaped.
fn tex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '{' | '}' | '\\' => {}
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

fn title(who: &Who) -> String {
    format!("Verified Lean results of {}", who.name())
}

/// The profile's `@misc` entry, as `cite.bib` serves it and the side column shows it.
pub(super) fn entry(st: &crate::state::AppState, who: &Who) -> String {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    misc(
        &who.login.to_ascii_lowercase(),
        &who.name(),
        &title(who),
        &st.cfg.url(&who.page),
        &today,
    )
}

/// One `@misc` entry. The author is braced so that BibTeX keeps the name as written; every
/// field is escaped, so no name can end a field or the entry early.
fn misc(key: &str, name: &str, title: &str, url: &str, today: &str) -> String {
    format!(
        "@misc{{qed-{key},\n  author = {{{{{name}}}}},\n  title = {{{title}}},\n  publisher = {{QED}},\n  url = {{{url}}},\n  note = {{Accessed {today}}}\n}}\n",
        key = tex(key),
        name = tex(name),
        title = tex(title),
        url = tex_url(url),
    )
}

/// An address in a BibTeX field: braces and backslashes cannot occur in it unescaped.
fn tex_url(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '{' | '}' | '\\') && !c.is_control())
        .collect()
}

/// `/{handle}/cite.bib`: the profile's `@misc` entry.
pub(super) fn bibtex(st: &Shared, who: &Who) -> Response {
    seo::text(entry(st, who), "application/x-bibtex; charset=utf-8", 3600)
}

/// `/{handle}/cite.json`: the same entry in CSL-JSON, as a dataset.
pub(super) fn csl(st: &Shared, who: &Who) -> Response {
    let today = Utc::now().date_naive();
    let body = serde_json::json!([{
        "id": format!("qed-{}", who.login.to_ascii_lowercase()),
        "type": "dataset",
        "title": title(who),
        "author": [{"literal": who.name()}],
        "publisher": "QED",
        "URL": st.cfg.url(&who.page),
        "accessed": {"date-parts": [[today.year(), today.month(), today.day()]]},
    }]);
    seo::text(
        body.to_string(),
        "application/vnd.citationstyles.csl+json; charset=utf-8",
        3600,
    )
}

/// `/{handle}/feed.xml`: the profile's results QED verified most recently for the first time.
pub(super) async fn feed(st: &Shared, who: &Who) -> PageResult {
    let rows = if who.projects.is_empty() {
        Vec::new()
    } else {
        let filter = RecentFilter {
            projects: Some(who.projects.iter().map(|p| p.id).collect()),
            ..Default::default()
        };
        theorems::recent_page(&st.db, &filter, Sort::FirstVerified, None, FEED).await?
    };
    let body = seo::atom(
        st,
        &format!("QED: results of {}", who.name()),
        &Sub::Feed.path(&who.page),
        &who.page,
        &rows,
    );
    Ok(seo::text(body, "application/atom+xml; charset=utf-8", 600))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_break_out_of_a_bibtex_field() {
        assert_eq!(tex("Ada } @misc{x"), "Ada  @miscx");
        assert_eq!(tex("R&D_lab 100%"), "R\\&D\\_lab 100\\%");
        assert_eq!(tex("a\\b\nc"), "ab c");
    }

    #[test]
    fn an_entry_escapes_every_field() {
        let e = misc(
            "r-d",
            "R&D }Lab{ 100% \\end",
            "Verified Lean results of R&D }Lab{",
            "https://qedsquare.com/r-d",
            "2026-12-18",
        );
        assert_eq!(
            e,
            "@misc{qed-r-d,\n  author = {{R\\&D Lab 100\\% end}},\n  title = {Verified Lean results of R\\&D Lab},\n  publisher = {QED},\n  url = {https://qedsquare.com/r-d},\n  note = {Accessed 2026-12-18}\n}\n"
        );
        // Braces balance, so the entry ends where it should.
        let depth = e.chars().fold(0i32, |d, c| match c {
            '{' => d + 1,
            '}' => d - 1,
            _ => d,
        });
        assert_eq!(depth, 0);
    }
}
