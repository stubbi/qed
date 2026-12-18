//! `/` signed in: the home of an account, in three columns. On the left its own projects and
//! their recent runs; in the middle the feed, in three tabs with their own addresses; on the
//! right the registry's count, people to follow, the results with the most new uses and the
//! fields. `/home`, its old address, redirects to `/`. `POST /follows` follows and unfollows.

use askama::Template;
use axum::Form;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::follows;
use qed_core::db::native::Account;
use qed_core::read::explore::{self as explore_read, Filters, Order};
use qed_core::read::feed::{self, Cursor, Event, Scope};
use qed_core::read::verifications::{self, RecentRun};
use qed_core::read::{fields, owners, registry};
use serde::Deserialize;
use uuid::Uuid;

use super::explore::Card;
use super::profile::overview::{EventView, event};
use super::profile::{hue, initials};
use super::{Chrome, Meta, PageResult, html, marks, strip_html};
use crate::state::Shared;
use crate::util;

mod return_path;

/// Events on one page of the feed. Each may carry two result cards, and the page stays under
/// its 48 KB budget.
const EVENTS: i64 = 10;
/// Runs read to find projects that have runs and no listed result yet, such as one waiting for
/// its first run.
const RUNS: i64 = 30;
/// Runs listed under Recent runs.
const RECENT: usize = 5;
/// Projects listed under Your projects before a link to all of them.
const PROJECTS: usize = 6;
/// People to follow.
const SUGGESTIONS: i64 = 3;
/// Results with the most new uses.
const RISING: i64 = 3;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct HomeQuery {
    /// `following`, `all` or `you`.
    pub feed: Option<String>,
    /// Where the page starts: the cursor of the previous page's last event.
    pub before: Option<String>,
}

impl HomeQuery {
    /// Read `/`'s query leniently: the first `feed` and `before`, anything else ignored, so that
    /// no address of the home page is an error.
    pub fn parse(raw: Option<&str>) -> HomeQuery {
        let mut q = HomeQuery::default();
        for (k, v) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
            match k.as_ref() {
                "feed" if q.feed.is_none() => q.feed = Some(v.into_owned()),
                "before" if q.before.is_none() => q.before = Some(v.into_owned()),
                _ => {}
            }
        }
        q
    }
}

/// A small picture: the stored one, else initials on a colour chosen by the name.
pub struct Avatar {
    pub src: Option<String>,
    pub initials: String,
    pub hue: u8,
}

impl Avatar {
    fn initials(name: &str, login: &str) -> Avatar {
        Avatar {
            src: None,
            initials: initials(name, login),
            hue: hue(login),
        }
    }

    /// The 96 pixel picture of the page `owners::page(login)` when `pics` holds one, else
    /// initials.
    fn of(name: &str, login: &str, pics: &Pictures) -> Avatar {
        Avatar {
            src: pics
                .get(&login.to_ascii_lowercase())
                .map(|sha| format!("{}/avatar/{sha}-96.png", owners::page(login))),
            ..Avatar::initials(name, login)
        }
    }
}

/// The stored pictures of the names on a page, by lower-case name: the SHA-256 that addresses
/// each.
type Pictures = std::collections::HashMap<String, String>;

/// The names whose pictures a page of the feed shows: each event's owner, or the follower.
fn pictured(e: &Event) -> Option<&str> {
    match e {
        Event::Verified { owner, .. } | Event::CheckedAgain { owner, .. } => {
            (!owner.is_empty()).then_some(owner.as_str())
        }
        Event::Followed { by, .. } => Some(by.as_str()),
    }
}

/// How a run ended, or that it has not yet.
pub struct Outcome {
    pub text: String,
    /// `ok`, `bad` or `wait`, for the colour.
    pub tone: &'static str,
}

/// One project under Your projects.
pub struct ProjectView {
    pub name: String,
    pub href: Option<String>,
    pub strip: Option<String>,
    /// Queued or Running, when its newest run has not finished.
    pub waiting: Option<Outcome>,
    pub counts: String,
    pub checked: Option<(String, String)>,
}

/// One line under Recent runs.
pub struct RunView {
    pub href: Option<String>,
    pub label: String,
    pub strip: Option<String>,
    pub outcome: Outcome,
    pub day: String,
    pub iso: String,
}

/// One entry of the feed.
pub struct Item {
    pub view: EventView,
    pub avatar: Avatar,
    pub cards: Vec<Card>,
    /// The link to the rest of the results, when the event shows only some.
    pub more: Option<(String, String)>,
}

pub struct Tab {
    pub label: &'static str,
    pub href: String,
    pub current: bool,
}

pub struct SuggestionView {
    pub handle: String,
    pub page: String,
    pub avatar: Avatar,
    pub about: String,
    pub back: bool,
}

pub struct RisingView {
    pub name_html: String,
    pub href: String,
    pub about: String,
}

#[derive(Template)]
#[template(path = "home_signed_in.html")]
pub struct HomePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub me: Avatar,
    pub name: String,
    pub handle: String,
    pub page: String,
    pub verified: String,
    pub projects: Vec<ProjectView>,
    pub all_projects: Option<String>,
    pub runs: Vec<RunView>,
    pub tabs: Vec<Tab>,
    pub items: Vec<Item>,
    pub empty: &'static str,
    pub older: Option<String>,
    pub registry_count: String,
    pub registry_label: &'static str,
    pub counted: Option<(String, String)>,
    pub suggestions: Vec<SuggestionView>,
    pub rising: Vec<RisingView>,
    pub fields: Vec<(String, String, String)>,
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

/// `/home`: Home moved to `/`.
pub async fn get() -> Response {
    Redirect::permanent("/").into_response()
}

/// `/` for the signed-in `account`.
pub async fn page(st: &Shared, account: &Account, q: &HomeQuery) -> Response {
    let r = inner(st, account, q).await;
    private(r.unwrap_or_else(|e| e.render(st, "/")))
}

/// The words for how `run` ended.
fn outcome(run: &RecentRun) -> Outcome {
    let (text, tone) = match run.result.as_str() {
        "pass" => ("Passed".to_string(), "ok"),
        "queued" => ("Queued".to_string(), "wait"),
        "running" => ("Running".to_string(), "wait"),
        "fault" => ("QED fault".to_string(), "bad"),
        _ => {
            let ms = marks(&run.kernels);
            let rejected = ms.iter().filter(|m| m.counts && m.class == "rej").count();
            let text = match rejected {
                0 if failed_to_build(run.reason.as_deref()) => "Failed to build".to_string(),
                0 => "Did not pass".to_string(),
                1 => "Rejected by one kernel".to_string(),
                n => format!("Rejected by {n} kernels"),
            };
            (text, "bad")
        }
    };
    Outcome { text, tone }
}

/// Whether a failed run's reason is about the build. The verifier writes the first failing step
/// that counts, `{step}: {why}`, and the build steps are `build` and `build:{what}`. Other
/// reasons, such as a repository or commit that was not found, read "Did not pass".
fn failed_to_build(reason: Option<&str>) -> bool {
    let Some(r) = reason else {
        return false;
    };
    let step = r.split(": ").next().unwrap_or_default();
    step == "build" || step.starts_with("build:") || r.starts_with("the build failed")
}

fn waiting(run: &RecentRun) -> bool {
    matches!(run.result.as_str(), "queued" | "running")
}

fn strip(run: &RecentRun) -> Option<String> {
    let ms = marks(&run.kernels);
    (!ms.is_empty()).then(|| strip_html(&ms, false))
}

/// `qed-examples @ 9f3c2a1`: the project and the commit, or the candidate's own id.
fn run_label(run: &RecentRun) -> String {
    let (repo, _) = super::repository(&run.project_name, run.project_repo_url.as_deref());
    match run.label.as_deref() {
        Some(l) if l.len() == 40 && l.bytes().all(|b| b.is_ascii_hexdigit()) => {
            format!("{repo} @ {}", &l[..7])
        }
        Some(l) if !l.is_empty() => format!("{repo} @ {}", util::clip(l, 24)),
        _ => repo,
    }
}

fn tabs(scope: Scope, follows_anyone: bool) -> Vec<Tab> {
    let tab = |label, href: &str, current| Tab {
        label,
        href: href.to_string(),
        current,
    };
    vec![
        tab(
            "Following",
            if follows_anyone {
                "/"
            } else {
                "/?feed=following"
            },
            matches!(scope, Scope::Following(_)),
        ),
        tab("New across QED", "/?feed=all", scope == Scope::All),
        tab(
            "Your activity",
            "/?feed=you",
            matches!(scope, Scope::You(_)),
        ),
    ]
}

/// The tab `feed` names, else Following, or New across QED for an account that follows nobody.
fn scope(feed: Option<&str>, account: Uuid, follows_anyone: bool) -> Scope {
    match feed {
        Some("all") => Scope::All,
        Some("you") => Scope::You(account),
        Some("following") => Scope::Following(account),
        _ if follows_anyone => Scope::Following(account),
        _ => Scope::All,
    }
}

fn feed_param(scope: Scope) -> &'static str {
    match scope {
        Scope::Following(_) => "following",
        Scope::All => "all",
        Scope::You(_) => "you",
    }
}

/// The picture of an event's owner: the owner's, or initials of the project when it has none.
fn owner_avatar(owner: &str, project: &str, pics: &Pictures) -> Avatar {
    if owner.is_empty() {
        Avatar::initials(project, project)
    } else {
        Avatar::of(owner, owner, pics)
    }
}

fn item(e: &Event, pics: &Pictures) -> Item {
    let view = event(e, "you", true);
    match e {
        Event::Verified {
            owner,
            project,
            count,
            more_than,
            first,
            ..
        } => {
            let shown = first.len() as i64;
            let more = (!owner.is_empty() && (*more_than || *count > shown)).then(|| {
                (
                    format!("All results of {owner}"),
                    format!("{}/results", owners::page(owner)),
                )
            });
            Item {
                view,
                avatar: owner_avatar(owner, project, pics),
                cards: first.iter().map(Card::plain).collect(),
                more,
            }
        }
        Event::CheckedAgain { owner, project, .. } => Item {
            view,
            avatar: owner_avatar(owner, project, pics),
            cards: Vec::new(),
            more: None,
        },
        Event::Followed { by, .. } => Item {
            view,
            avatar: Avatar::of(by, by, pics),
            cards: Vec::new(),
            more: None,
        },
    }
}

/// A project as Your projects lists it before its runs are read.
struct Mine {
    id: Uuid,
    name: String,
    repo_url: Option<String>,
    verified: i64,
    conditional: i64,
    /// It has listed results, so the Projects tab of the profile lists it.
    listed: bool,
}

/// The projects Your projects shows, and the link to the rest. A project whose newest run is
/// queued or running comes first, so a new one shows however many others there are. The link
/// counts what the Projects tab lists: the projects with listed results.
fn arrange(mut mine: Vec<Mine>, waiting: &[Uuid]) -> (Vec<Mine>, Option<String>) {
    // A stable sort: otherwise largest first, as the profile lists them.
    mine.sort_by_key(|m| !waiting.contains(&m.id));
    let listed = mine.iter().filter(|m| m.listed).count();
    mine.truncate(PROJECTS);
    let shown = mine.iter().filter(|m| m.listed).count();
    let all = (listed > shown).then(|| format!("All {} projects", util::n(listed as i64)));
    (mine, all)
}

async fn left(
    st: &Shared,
    account: &Account,
    claims: &[String],
) -> Result<(Vec<ProjectView>, Option<String>, Vec<RunView>, i64), sqlx::Error> {
    let native = Some(account.id);
    let summary = owners::summary(&st.db, claims, native).await?;
    let runs = verifications::recent_for(&st.db, claims, native, RUNS).await?;
    let mut mine: Vec<Mine> = owners::projects_of(&st.db, claims, native)
        .await?
        .into_iter()
        .map(|p| Mine {
            id: p.id,
            verified: p.theorems - p.conditional,
            conditional: p.conditional,
            name: p.name,
            repo_url: p.repo_url,
            listed: true,
        })
        .collect();
    // A project with runs and no listed result yet, such as one waiting for its first run.
    for r in &runs {
        if !mine.iter().any(|m| m.id == r.project_id) {
            mine.push(Mine {
                id: r.project_id,
                name: r.project_name.clone(),
                repo_url: r.project_repo_url.clone(),
                verified: 0,
                conditional: 0,
                listed: false,
            });
        }
    }
    // Runs come newest first: a project's first run here is its newest.
    let mut seen = Vec::new();
    let mut waiting_ids = Vec::new();
    for r in &runs {
        if !seen.contains(&r.project_id) {
            seen.push(r.project_id);
            if waiting(r) {
                waiting_ids.push(r.project_id);
            }
        }
    }
    let (mine, all) = arrange(mine, &waiting_ids);
    let ids: Vec<Uuid> = mine.iter().map(|m| m.id).collect();
    let checked = owners::checked(&st.db, &ids).await?;
    // Each project's latest run, read for that project, so a busy project never hides another's.
    let latest = verifications::latest_of(&st.db, &ids).await?;
    let projects = mine
        .into_iter()
        .map(|m| {
            let latest = latest.iter().find(|r| r.project_id == m.id);
            let mut counts = format!("{} verified", util::n(m.verified));
            if m.conditional > 0 {
                counts.push_str(&format!(" · {} conditional", util::n(m.conditional)));
            }
            let (repo, href) = super::repository(&m.name, m.repo_url.as_deref());
            ProjectView {
                name: match m.repo_url.as_deref().and_then(owners::github_owner) {
                    Some(o) => format!("{o}/{repo}"),
                    None => repo,
                },
                href,
                strip: latest.filter(|r| !waiting(r)).and_then(strip),
                waiting: latest.filter(|r| waiting(r)).map(outcome),
                counts,
                checked: checked
                    .iter()
                    .find(|c| c.0 == m.id)
                    .map(|c| (util::day(&c.1), util::rfc3339(&c.1))),
            }
        })
        .collect();
    let recent = runs
        .iter()
        .take(RECENT)
        .map(|r| RunView {
            href: r.run.map(|id| format!("/v/{id}")),
            label: run_label(r),
            strip: strip(r),
            outcome: outcome(r),
            day: util::day(&r.finished_at),
            iso: util::rfc3339(&r.finished_at),
        })
        .collect();
    Ok((projects, all, recent, summary.verified))
}

async fn inner(st: &Shared, account: &Account, q: &HomeQuery) -> PageResult {
    let me = qed_core::db::signin::profile(&st.db, &account.name).await?;
    let (name, claims) = match &me {
        Some(p) if !p.name.trim().is_empty() => (p.name.clone(), p.claims.clone()),
        Some(p) => (account.name.clone(), p.claims.clone()),
        None => (account.name.clone(), Vec::new()),
    };
    let (projects, all_projects, runs, verified) = left(st, account, &claims).await?;
    let avatar = Avatar {
        src: crate::avatar::url(
            st,
            &qed_core::db::avatars::AvatarOwner::Identity(account.id),
        )
        .await
        .map(|u| crate::avatar::small(&u)),
        ..Avatar::initials(&name, &account.name)
    };

    // The feed.
    let follows_anyone = follows::following_count(&st.db, account.id).await? > 0;
    let scope = scope(q.feed.as_deref(), account.id, follows_anyone);
    let before = q.before.as_deref().and_then(Cursor::parse);
    let (events, next) = feed::events(&st.db, scope, before.as_ref(), EVENTS).await?;
    let older = next.map(|c| {
        format!(
            "/?feed={}&before={}",
            feed_param(scope),
            util::q(&c.to_string())
        )
    });
    let empty = match scope {
        Scope::Following(_) => {
            "Nothing yet from the people and owners you follow. New across QED shows every new result."
        }
        Scope::All => "No verified results yet.",
        Scope::You(_) => {
            "Nothing yet. Results QED verifies in your projects, and who follows you, appear here."
        }
    };

    // The registry.
    let c = st.counts().await?;
    let total = registry::verified_results(&st.db, &c).await?;
    let suggested = follows::suggestions(&st.db, account.id, SUGGESTIONS).await?;
    // The pictures of everyone the page names, in one read.
    let names: Vec<String> = events
        .iter()
        .filter_map(pictured)
        .map(str::to_string)
        .chain(suggested.iter().map(|s| s.handle.clone()))
        .collect();
    let pics: Pictures = qed_core::db::avatars::by_names(&st.db, &names)
        .await?
        .into_iter()
        .collect();
    let suggestions = suggested
        .into_iter()
        .map(|s| {
            let mut about = Vec::new();
            if s.follows_you {
                about.push("Follows you".to_string());
            }
            if let Some(f) = s.field.as_deref().and_then(fields::field) {
                about.push(f.name.to_string());
            }
            about.push(format!("{} verified", util::n(s.verified)));
            SuggestionView {
                page: owners::page(&s.handle),
                avatar: Avatar::of(&s.handle, &s.handle, &pics),
                about: about.join(" · "),
                back: s.follows_you,
                handle: s.handle,
            }
        })
        .collect();
    let rising = explore_read::page(
        &st.db,
        "",
        &Filters::default(),
        Order::Rising,
        None,
        RISING,
        false,
    )
    .await?
    .rows
    .into_iter()
    .filter(|(_, u)| u.used_recently > 0)
    .map(|(r, u)| RisingView {
        name_html: super::name_html(&r.name),
        href: util::slug_path(&r.slug),
        about: format!(
            "{} in 30 days · {}",
            util::plural(u.used_recently, "new use", "new uses"),
            r.project_name
        ),
    })
    .collect();
    let sizes = st.field_sizes().await;
    let fields = fields::FIELDS
        .iter()
        .filter(|f| f.is_top())
        .filter_map(|f| {
            let n = *sizes.get(f.id)?;
            (n > 0).then(|| {
                (
                    f.name.to_string(),
                    format!("/explore?field={}", util::q(f.id)),
                    util::n(n),
                )
            })
        })
        .collect();

    let page = HomePage {
        meta: Meta::new(
            st,
            "/",
            "Home",
            "Your projects and runs, new results from what you follow, and the registry.",
        )
        .noindex(),
        chrome: Chrome::new(st, "feed"),
        me: avatar,
        name,
        page: owners::page(&account.name),
        handle: account.name.clone(),
        verified: util::n(verified),
        projects,
        all_projects,
        runs,
        tabs: tabs(scope, follows_anyone),
        items: events.iter().map(|e| item(e, &pics)).collect(),
        empty,
        older,
        registry_count: util::n(total),
        registry_label: if total == 1 {
            "verified Lean result"
        } else {
            "verified Lean results"
        },
        counted: c
            .counted_at
            .as_ref()
            .map(|t| (util::when(t), util::rfc3339(t))),
        suggestions,
        rising,
        fields,
    };
    Ok(html(&page, Some("noindex")))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn run(result: &str, kernels: serde_json::Value) -> RecentRun {
        RecentRun {
            id: Uuid::nil(),
            run: Some(Uuid::nil()),
            result: result.into(),
            reason: None,
            finished_at: chrono::Utc::now(),
            started_at: chrono::Utc::now(),
            project_id: Uuid::nil(),
            project_slug: "x".into(),
            project_name: "x".into(),
            project_repo_url: Some("https://github.com/ada/qed-examples".into()),
            label: Some("9f3c2a1d00000000000000000000000000000000".into()),
            kernels,
            fixture: false,
            log_seq: None,
        }
    }

    #[test]
    fn runs_end_in_plain_words() {
        let k = |v: &[&str]| {
            serde_json::json!(
                v.iter()
                    .zip(["Lean default", "Lean paranoid", "nanoda"])
                    .map(|(v, n)| serde_json::json!({"name": n, "verdict": v}))
                    .collect::<Vec<_>>()
            )
        };
        let words = |r: &RecentRun| outcome(r).text;
        assert_eq!(words(&run("pass", k(&["accepted"; 3]))), "Passed");
        assert_eq!(
            words(&run("fail", k(&["accepted", "rejected", "accepted"]))),
            "Rejected by one kernel"
        );
        assert_eq!(
            words(&run("fail", k(&["rejected", "rejected", "accepted"]))),
            "Rejected by 2 kernels"
        );
        let failed = |reason: &str| {
            let mut r = run("fail", serde_json::json!([]));
            r.reason = Some(reason.into());
            words(&r)
        };
        assert_eq!(
            failed("build:project: lake build exited with 1"),
            "Failed to build"
        );
        assert_eq!(failed("build: Lean reported an error"), "Failed to build");
        assert_eq!(
            failed("the build failed: Lean reported an error"),
            "Failed to build"
        );
        for other in [
            "fetch:source: repository_not_found",
            "fetch:source: commit_not_found",
            "check:modules: file_differs",
            "axioms: uses sorryAx",
        ] {
            assert_eq!(failed(other), "Did not pass", "{other}");
        }
        assert_eq!(words(&run("fail", serde_json::json!([]))), "Did not pass");
        assert_eq!(words(&run("fault", k(&["accepted"; 3]))), "QED fault");
        assert_eq!(words(&run("queued", serde_json::json!([]))), "Queued");
        assert_eq!(words(&run("running", serde_json::json!([]))), "Running");
        assert_eq!(
            run_label(&run("pass", serde_json::json!([]))),
            "qed-examples @ 9f3c2a1"
        );
    }

    #[test]
    fn a_waiting_project_shows_and_the_link_counts_the_projects_tab() {
        let mine = |n: u128, listed: bool| Mine {
            id: Uuid::from_u128(n),
            name: format!("p{n}"),
            repo_url: None,
            verified: 0,
            conditional: 0,
            listed,
        };
        // Seven listed projects and a new one waiting for its first run.
        let mut all: Vec<Mine> = (1..=7).map(|n| mine(n, true)).collect();
        all.push(mine(8, false));
        let (shown, link) = arrange(all, &[Uuid::from_u128(8)]);
        assert_eq!(shown.len(), PROJECTS);
        assert_eq!(shown[0].id, Uuid::from_u128(8), "the waiting project first");
        assert_eq!(shown[1].id, Uuid::from_u128(1), "then largest first");
        assert_eq!(link.as_deref(), Some("All 7 projects"));
        // Six listed and one waiting: every listed one is not shown, so the link stays.
        let mut all: Vec<Mine> = (1..=6).map(|n| mine(n, true)).collect();
        all.push(mine(8, false));
        let (_, link) = arrange(all, &[Uuid::from_u128(8)]);
        assert_eq!(link.as_deref(), Some("All 6 projects"));
        // Nothing hidden, no link; a project without listed results is not counted.
        let (shown, link) = arrange(vec![mine(1, true), mine(8, false)], &[]);
        assert_eq!(shown.len(), 2);
        assert_eq!(link, None);
    }

    #[test]
    fn any_query_reads_as_a_home_query() {
        assert_eq!(HomeQuery::parse(None), HomeQuery::default());
        let q = HomeQuery::parse(Some("feed=you&feed=all&utm_source=x&before=abc%3D&%zz"));
        assert_eq!(q.feed.as_deref(), Some("you"));
        assert_eq!(q.before.as_deref(), Some("abc="));
        assert_eq!(HomeQuery::parse(Some("feed")).feed.as_deref(), Some(""));
    }

    #[test]
    fn the_default_tab_is_new_across_qed_until_you_follow_someone() {
        let me = Uuid::nil();
        assert_eq!(scope(None, me, false), Scope::All);
        assert_eq!(scope(None, me, true), Scope::Following(me));
        assert_eq!(scope(Some("you"), me, true), Scope::You(me));
        assert_eq!(scope(Some("following"), me, false), Scope::Following(me));
        let t = tabs(Scope::All, false);
        assert_eq!(t[0].href, "/?feed=following");
        assert!(t[1].current && !t[0].current);
        assert_eq!(tabs(Scope::Following(me), true)[0].href, "/");
    }
}
