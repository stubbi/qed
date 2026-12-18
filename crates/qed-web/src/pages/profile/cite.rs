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

/// `/{handle}/cite.bib`: one `@misc` entry. The author is braced so that BibTeX keeps the name
/// as written.
pub(super) fn bibtex(st: &Shared, who: &Who) -> Response {
    let today = Utc::now().format("%Y-%m-%d");
    let name = tex(&who.name());
    let body = format!(
        "@misc{{qed-{key},\n  author = {{{{{name}}}}},\n  title = {{{title}}},\n  publisher = {{QED}},\n  url = {{{url}}},\n  note = {{Accessed {today}}}\n}}\n",
        key = who.login.to_ascii_lowercase(),
        title = tex(&title(who)),
        url = st.cfg.url(&who.page),
    );
    seo::text(body, "application/x-bibtex; charset=utf-8", 3600)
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
}
