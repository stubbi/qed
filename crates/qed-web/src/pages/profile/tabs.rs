//! The lists under a profile: results, projects, certificates, followers and following. Each is
//! a page of its own with the side column and the tabs.

use askama::Template;
use axum::http::HeaderMap;
use qed_core::db::follows::{self, Person};
use qed_core::read::owners;
use qed_core::read::theorems::{self, RecentFilter, RecentKey, Sort};

use super::super::certificates::Badge;
use super::super::explore::Card;
use super::super::{Chrome, Meta, PageError, PageResult, html};
use super::{ProfileQuery, Side, Sub, TabLink, Who};
use crate::filters;
use crate::state::Shared;
use crate::util;

/// Results per page.
const PAGE: i64 = 20;

/// A project of the profile.
pub struct ProjectView {
    pub name: String,
    pub href: Option<String>,
    pub counts: String,
    pub description: Option<String>,
    pub last: Option<(String, String)>,
    pub toolchain: Option<String>,
    pub licence: Option<String>,
}

/// Someone in a list of followers or follows.
pub struct PersonView {
    pub handle: String,
    pub page: String,
    pub name: String,
    /// The 96 pixel picture.
    pub avatar: Option<String>,
    pub initials: String,
    pub hue: u8,
}

pub enum Body {
    Results {
        cards: Vec<Card>,
        next: Option<String>,
    },
    Projects(Vec<ProjectView>),
    Certificates(Vec<Badge>),
    People {
        people: Vec<PersonView>,
        next: Option<String>,
        empty: &'static str,
    },
}

#[derive(Template)]
#[template(path = "profile_list.html")]
pub struct ListPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub side: Side,
    pub tabs: Vec<TabLink>,
    pub heading: String,
    pub caption: Option<String>,
    pub body: Body,
}

fn person(p: Person) -> PersonView {
    let avatar = match (&p.avatar_page, &p.avatar_sha256) {
        (Some(page), Some(sha)) => Some(format!("{}/avatar/{sha}-96.png", owners::page(page))),
        _ => None,
    };
    PersonView {
        page: owners::page(&p.handle),
        initials: super::initials(&p.name, &p.handle),
        hue: super::hue(&p.handle),
        avatar,
        handle: p.handle,
        name: p.name,
    }
}

pub(super) async fn page(
    st: &Shared,
    who: &Who,
    sub: Sub,
    q: &ProfileQuery,
    headers: &HeaderMap,
) -> PageResult {
    let not_found = || {
        PageError::not_found(
            "There is no page at this address",
            "Check the address for a typing mistake, or start from search.",
        )
    };
    let own = super::is_own(st, who, headers).await;
    let mut badges = super::badges(st, who).await;
    let certificates = badges.len();
    let name = who.name();
    let path = sub.path(&who.page);
    let mut caption = None;
    let (heading, title, description, body) = match sub {
        Sub::Results => {
            let after = q.after.as_deref().and_then(RecentKey::decode);
            let mut rows = if who.projects.is_empty() {
                Vec::new()
            } else {
                let filter = RecentFilter {
                    projects: Some(who.projects.iter().map(|p| p.id).collect()),
                    ..Default::default()
                };
                theorems::recent_page(&st.db, &filter, Sort::FirstVerified, after, PAGE + 1).await?
            };
            let more = rows.len() as i64 > PAGE;
            rows.truncate(PAGE as usize);
            let next = if more {
                rows.last()
                    .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
                    .map(|k| util::with_query(&path, "after", &k.encode()))
            } else {
                None
            };
            caption = Some(if rows.is_empty() {
                "None yet. Results appear here once QED verifies a theorem from one of these repositories.".to_string()
            } else {
                "Newest first, by the date QED first verified each result.".to_string()
            });
            (
                "Results".to_string(),
                format!("Results of {}", super::title_name(&name, &who.login)),
                format!(
                    "{} of {name}, newest first, each verified by QED with the exact Lean statement.",
                    util::plural(
                        who.results(),
                        "verified Lean result",
                        "verified Lean results"
                    )
                ),
                Body::Results {
                    cards: rows.iter().map(Card::plain).collect(),
                    next,
                },
            )
        }
        Sub::Projects => {
            let projects = who
                .projects
                .iter()
                .map(|p| {
                    let short = super::super::repository(&p.name, p.repo_url.as_deref());
                    let href = Some(qed_core::address::project_path(&p.address));
                    let verified = p.theorems - p.conditional;
                    let mut counts = util::plural(verified, "verified result", "verified results");
                    if p.conditional > 0 {
                        counts.push_str(&format!(" · {} conditional", util::n(p.conditional)));
                    }
                    ProjectView {
                        name: short,
                        href,
                        counts,
                        description: p
                            .description
                            .as_deref()
                            .map(str::trim)
                            .filter(|d| !d.is_empty())
                            .map(|d| util::clip(d, 300)),
                        last: p
                            .last_verified_at
                            .as_ref()
                            .map(|t| (util::day(t), util::rfc3339(t))),
                        toolchain: p.latest_toolchain.as_deref().map(util::lean_version),
                        licence: p.licence.clone(),
                    }
                })
                .collect();
            (
                "Projects".to_string(),
                format!("Projects of {}", super::title_name(&name, &who.login)),
                format!(
                    "The {} of {name} whose results QED verified, with the number of verified results in each.",
                    util::plural(who.projects.len() as i64, "repository", "repositories")
                ),
                Body::Projects(projects),
            )
        }
        Sub::Certificates => {
            if badges.is_empty() {
                return Err(not_found());
            }
            (
                "Certificates".to_string(),
                format!("Certificates of {}", super::title_name(&name, &who.login)),
                format!("Course certificates {name} earned on QED and chose to show."),
                Body::Certificates(std::mem::take(&mut badges)),
            )
        }
        Sub::Followers => {
            let people = follows::followers_page(
                &st.db,
                who.identity,
                &who.login,
                q.after.as_deref(),
                follows::PAGE + 1,
            )
            .await?;
            let (people, next) = paged(people, &path);
            (
                "Followers".to_string(),
                format!("Followers of {}", super::title_name(&name, &who.login)),
                format!("The accounts on QED that follow {name} and see its new results first."),
                Body::People {
                    people,
                    next,
                    empty: "Nobody follows this page yet.",
                },
            )
        }
        Sub::Following => {
            let Some(a) = &who.account else {
                return Err(not_found());
            };
            let people =
                follows::following_page(&st.db, a.id, q.after.as_deref(), follows::PAGE + 1)
                    .await?;
            let (people, next) = paged(people, &path);
            (
                "Following".to_string(),
                format!("Followed by {}", super::title_name(&name, &who.login)),
                format!("The accounts and GitHub owners {name} follows on QED."),
                Body::People {
                    people,
                    next,
                    empty: "This account follows nobody yet.",
                },
            )
        }
        _ => return Err(not_found()),
    };
    let side = super::side(st, who, own).await?;
    let mut meta = super::meta(st, who, &side, &path, &title, &description);
    if q.after.is_some() || matches!(sub, Sub::Followers | Sub::Following) {
        meta = meta.noindex();
    }
    let robots = meta.robots;
    let page = ListPage {
        meta,
        chrome: Chrome::new(st, "profile"),
        tabs: super::tab_links(who, sub, certificates),
        side,
        heading,
        caption,
        body,
    };
    let r = html(&page, robots);
    Ok(if own { super::private(r) } else { r })
}

/// A page of people read one past its size: the people to show and the next page's address.
fn paged(mut people: Vec<Person>, path: &str) -> (Vec<PersonView>, Option<String>) {
    let more = people.len() as i64 > follows::PAGE;
    people.truncate(follows::PAGE as usize);
    let next = if more {
        people
            .last()
            .map(|p| util::with_query(path, "after", &p.handle))
    } else {
        None
    };
    (people.into_iter().map(person).collect(), next)
}
