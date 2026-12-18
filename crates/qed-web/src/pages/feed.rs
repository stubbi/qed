//! `/home`: what the people and owners an account follows verified lately, grouped by project
//! and day so that a library's batch of results reads as one entry. `POST /follows` follows and
//! unfollows.

use std::collections::BTreeMap;

use askama::Template;
use axum::Form;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::follows;
use qed_core::read::owners;
use serde::Deserialize;

use super::explore::Card;
use super::{Chrome, Meta, PageResult, html};
use crate::filters;
use crate::state::Shared;
use crate::util;

mod return_path;

/// The days Home looks back.
const DAYS: i32 = 30;
/// Results read for one Home page.
const READ: i64 = 400;
/// Results shown in one group before **and n more**.
const SHOWN: usize = 3;

/// The results one project gained on one day.
pub struct Group {
    pub owner: Option<(String, String)>,
    /// The repository's name and address.
    pub repo: (String, Option<String>),
    pub day: String,
    pub day_iso: String,
    pub count: String,
    pub cards: Vec<Card>,
    /// The owner's name and page, when the group shows only some of its results.
    pub more: Option<(String, String)>,
}

pub struct Suggestion {
    pub handle: String,
    pub count: String,
}

#[derive(Template)]
#[template(path = "feed.html")]
pub struct FeedPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub handle: String,
    pub following: Vec<String>,
    pub groups: Vec<Group>,
    pub suggestions: Vec<Suggestion>,
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

pub async fn get(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return private(Redirect::to("/auth").into_response());
    };
    let r: PageResult = async {
        let selves = follows::selves(&st.db, account.id).await?;
        let following: Vec<String> = follows::following(&st.db, account.id)
            .await?
            .into_iter()
            .filter(|h| !selves.contains(h))
            .collect();
        let rows = follows::feed(&st.db, account.id, DAYS, READ).await?;
        // Group by repository and day, keeping the newest first.
        let mut order: Vec<(String, String)> = Vec::new();
        let mut by: BTreeMap<(String, String), Vec<&qed_core::read::theorems::TheoremRow>> =
            BTreeMap::new();
        for r in &rows {
            let key = (r.project_slug.clone(), util::day_opt(&r.first_verified_at));
            if !by.contains_key(&key) {
                order.push(key.clone());
            }
            by.entry(key).or_default().push(r);
        }
        let groups = order
            .into_iter()
            .filter_map(|key| {
                let rs = by.remove(&key)?;
                let first = rs.first()?;
                let n = rs.len();
                Some(Group {
                    owner: owners::of(first.project_repo_url.as_deref()),
                    repo: super::repository(&first.project_name, first.project_repo_url.as_deref()),
                    day: key.1.clone(),
                    day_iso: first
                        .first_verified_at
                        .as_ref()
                        .map(util::rfc3339)
                        .unwrap_or_default(),
                    count: util::plural(n as i64, "new result", "new results"),
                    cards: rs.iter().take(SHOWN).map(|&r| Card::plain(r)).collect(),
                    more: (n > SHOWN)
                        .then(|| owners::of(first.project_repo_url.as_deref()))
                        .flatten(),
                })
            })
            .collect::<Vec<_>>();
        let suggestions = if groups.is_empty() {
            owners::listed(&st.db)
                .await?
                .into_iter()
                .filter(|(l, _)| {
                    let l = l.to_ascii_lowercase();
                    !following.contains(&l) && !selves.contains(&l)
                })
                .take(8)
                .map(|(handle, n)| Suggestion {
                    handle,
                    count: util::plural(n, "verified result", "verified results"),
                })
                .collect()
        } else {
            Vec::new()
        };
        let page = FeedPage {
            meta: Meta::new(
                &st,
                "/home",
                "Home",
                "What the people you follow verified lately.",
            )
            .noindex(),
            chrome: Chrome::new(&st, "home"),
            handle: account.name.clone(),
            following,
            groups,
            suggestions,
        };
        Ok(html(&page, Some("noindex")))
    }
    .await;
    private(r.unwrap_or_else(|e| e.render(&st, "/home")))
}

#[derive(Deserialize)]
pub struct FollowForm {
    handle: String,
    /// `1` follows, `0` unfollows.
    follow: String,
    /// Where to go after: a path on this site.
    back: Option<String>,
}

pub async fn post(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<FollowForm>,
) -> Response {
    if crate::workspace::verify_origin(&st, &headers).is_err() {
        return private(Redirect::to("/auth").into_response());
    }
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return private(Redirect::to("/auth").into_response());
    };
    let handle = f.handle.trim().trim_start_matches('@').to_ascii_lowercase();
    let done = if f.follow == "1" {
        follows::follow(&st.db, account.id, &handle)
            .await
            .map(|_| ())
    } else {
        follows::unfollow(&st.db, account.id, &handle).await
    };
    if let Err(e) = done {
        tracing::warn!(error = %e, "follow failed");
    }
    // Only a path on this site, never another host.
    let back = f
        .back
        .filter(|b| return_path::allowed(b, &st.cfg.origin))
        .unwrap_or_else(|| qed_core::read::owners::page(&handle));
    private(Redirect::to(&back).into_response())
}
