//! `/{handle}`: the overview. Four numbers, the pinned or most used results, a year of results
//! first verified per day, and the account's recent events.

use askama::Template;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use chrono::{Datelike, NaiveDate, TimeDelta, Utc};
use qed_core::read::feed::{self, Event, Scope};
use qed_core::read::owners;
use qed_core::read::theorems::{self, RecentFilter, Sort, TheoremRow};

use super::super::explore::Card;
use super::super::{Chrome, PageResult, html, markdown as md_response};
use super::{Side, Standing, TabLink, Who};
use crate::filters;
use crate::state::Shared;
use crate::util;

/// Results shown under Pinned or Most used.
const PINS: i64 = 6;
/// Events under Recent activity.
const EVENTS: i64 = 5;

/// One of the four numbers.
pub struct Stat {
    pub n: i64,
    pub text: String,
    pub label: &'static str,
}

/// One round cell of the activity grid: a day.
pub struct Cell {
    /// 0 for no results, 1 to 4 by quartile of the profile's own days with results.
    pub level: u8,
    /// "3 results, 9 Dec 2026", for days with results.
    pub title: Option<String>,
}

pub struct Grid {
    pub heading: String,
    /// The row of the first day: 0 for Monday to 6 for Sunday.
    pub row: u32,
    pub cells: Vec<Cell>,
    /// "16 results first verified on 3 days since 9 Dec 2025".
    pub label: String,
}

/// One line of Recent activity, or of the feed on Home, its HTML escaped where it is built.
pub struct EventView {
    pub html: String,
    pub day: String,
    pub iso: String,
}

#[derive(Template)]
#[template(path = "profile.html")]
pub struct ProfilePage {
    pub meta: super::super::Meta,
    pub chrome: Chrome,
    pub side: Side,
    pub tabs: Vec<TabLink>,
    pub stats: Vec<Stat>,
    pub last_checked: Option<(String, String)>,
    pub pins_label: &'static str,
    pub pins: Vec<Card>,
    pub grid: Option<Grid>,
    pub events: Vec<EventView>,
}

pub(super) async fn page(st: &Shared, who: &Who, headers: &HeaderMap) -> PageResult {
    let own = super::is_own(st, who, headers).await;
    let side = super::side(st, who, own).await?;
    let badges = super::badges(st, who).await;
    let s = &who.summary;
    let stat = |n: i64, label| Stat {
        n,
        text: util::n(n),
        label,
    };
    let stats = vec![
        stat(
            s.verified,
            if s.verified == 1 {
                "verified result"
            } else {
                "verified results"
            },
        ),
        stat(s.conditional, "conditional"),
        stat(
            s.uses,
            if s.uses == 1 {
                "use by other results"
            } else {
                "uses by other results"
            },
        ),
    ];
    let (pins_label, pins) = pins(st, who).await?;
    let activity = owners::activity(&st.db, &who.logins, who.native).await?;
    let events = match &who.account {
        Some(a) => feed::events(&st.db, Scope::You(a.id), None, EVENTS)
            .await?
            .0
            .iter()
            .map(|e| event(e, &side.name, false))
            .collect(),
        None => Vec::new(),
    };

    let name = super::title_name(&side.name, &side.login);
    let title = format!("{name} · Verified Lean results");
    // Verified without conditions, as the markdown and the numbers at the top count them.
    let description = match &who.standing {
        Standing::Account if !side.biography.is_empty() => format!(
            "{}. {} on QED, each verified by QED with the exact Lean statement.",
            side.biography.trim_end_matches('.'),
            results_text(who.summary.verified)
        ),
        Standing::Account => format!(
            "{} of {name} on QED, each verified by QED with the exact Lean statement.",
            results_text(who.summary.verified)
        ),
        _ => format!(
            "{} from GitHub repositories owned by {}, each verified by QED with the exact Lean statement.",
            results_text(who.summary.verified),
            who.login
        ),
    };
    let mut meta = super::meta(st, who, &side, &who.page, &title, &description);
    meta.markdown = Some(format!("{}.md", who.page));
    let robots = meta.robots;
    let page = ProfilePage {
        meta,
        chrome: Chrome::new(st, "profile"),
        tabs: super::tab_links(who, super::Sub::Overview, badges.len()),
        stats,
        last_checked: s
            .last_checked
            .as_ref()
            .map(|t| (util::day(t), util::rfc3339(t))),
        pins_label,
        pins,
        grid: grid(&activity, Utc::now().date_naive()),
        events,
        side,
    };
    let r = html(&page, robots);
    Ok(if own { super::private(r) } else { r })
}

fn results_text(n: i64) -> String {
    util::plural(n, "verified Lean result", "verified Lean results")
}

/// The pinned results, else the most used, else the newest, with the heading that says which.
async fn pins(st: &Shared, who: &Who) -> Result<(&'static str, Vec<Card>), sqlx::Error> {
    let card = |(row, used): &(TheoremRow, i64)| {
        let mut c = Card::plain(row);
        if *used > 0 {
            c.used = Some(format!("Used by {}", util::n(*used)));
        }
        c
    };
    if let Some(a) = &who.account {
        let pinned = qed_core::db::profiles::eligible_pins(&st.db, a.id).await?;
        if !pinned.is_empty() {
            let rows = owners::results(&st.db, &pinned).await?;
            return Ok(("Pinned", rows.iter().map(card).collect()));
        }
    }
    let used = owners::most_used(&st.db, &who.logins, who.native, PINS).await?;
    if !used.is_empty() {
        let rows = owners::results(&st.db, &used).await?;
        return Ok(("Most used", rows.iter().map(card).collect()));
    }
    if who.projects.is_empty() {
        return Ok(("Newest results", Vec::new()));
    }
    let filter = RecentFilter {
        projects: Some(who.projects.iter().map(|p| p.id).collect()),
        ..Default::default()
    };
    let rows = theorems::recent_page(&st.db, &filter, Sort::FirstVerified, None, PINS).await?;
    Ok(("Newest results", rows.iter().map(Card::plain).collect()))
}

/// The activity grid of `days`, one entry per day up to `today`, or nothing without results.
fn grid(days: &[(NaiveDate, i64)], today: NaiveDate) -> Option<Grid> {
    let (start, _) = *days.first()?;
    let mut counts: Vec<i64> = days.iter().map(|d| d.1).filter(|n| *n > 0).collect();
    if counts.is_empty() {
        return None;
    }
    counts.sort_unstable();
    let q = |p: usize| counts[(counts.len() - 1) * p / 4];
    let (q1, q2, q3) = (q(1), q(2), q(3));
    let total: i64 = counts.iter().sum();
    let start_day = util::day(&start.and_time(chrono::NaiveTime::MIN).and_utc());
    let cells = days
        .iter()
        .map(|(d, n)| Cell {
            level: match *n {
                0 => 0,
                n if n <= q1 => 1,
                n if n <= q2 => 2,
                n if n <= q3 => 3,
                _ => 4,
            },
            title: (*n > 0).then(|| {
                format!(
                    "{}, {}",
                    util::plural(*n, "result", "results"),
                    util::day(&d.and_time(chrono::NaiveTime::MIN).and_utc())
                )
            }),
        })
        .collect();
    let year = today - TimeDelta::days(owners::ACTIVITY_DAYS - 1);
    Some(Grid {
        heading: if start <= year {
            "Results first verified in the past year".into()
        } else {
            format!("Results first verified since {start_day}")
        },
        row: start.weekday().num_days_from_monday(),
        cells,
        label: format!(
            "{} first verified on {} since {start_day}",
            util::plural(total, "result", "results"),
            util::plural(counts.len() as i64, "day", "days"),
        ),
    })
}

/// The name of an event's project, as cards name it: a GitHub project by its repository's name,
/// any other by its slug. `with_owner` puts the owner first, `owner/repository`, for a feed of
/// many owners.
pub(crate) fn project_name(
    owner: &str,
    slug: &str,
    repo_url: Option<&str>,
    with_owner: bool,
) -> String {
    let repo = super::super::repository(slug, repo_url);
    let owner = repo_url.and_then(owners::github_owner).unwrap_or(owner);
    if with_owner && !owner.is_empty() {
        format!("{owner}/{repo}")
    } else {
        repo
    }
}

/// A feed event as one sentence. `name` is who was followed: the profile's name, or "you" on Home.
/// `with_owner` names a project as `owner/project`, for a feed of many owners.
pub(crate) fn event(e: &Event, name: &str, with_owner: bool) -> EventView {
    let at = e.at();
    let project = |project: &str, href: Option<&str>| match href {
        Some(h) => format!("<a href=\"{}\">{}</a>", util::esc(h), util::esc(project)),
        None => util::esc(project),
    };
    let html = match e {
        Event::Verified {
            owner,
            project: p,
            address,
            repo_url,
            count,
            more_than,
            ..
        } => {
            let n = if *more_than {
                format!("More than {} new results", util::n(*count))
            } else {
                util::plural(*count, "new result", "new results")
            };
            format!(
                "{n} verified in {}.",
                project(
                    &project_name(owner, p, repo_url.as_deref(), with_owner),
                    Some(&qed_core::address::project_path(address))
                )
            )
        }
        Event::CheckedAgain {
            owner,
            project: p,
            repo_url,
            run_id,
            passed,
            toolchain,
            ..
        } => {
            let with = toolchain
                .as_deref()
                .map(|t| format!(" with {}", util::esc(&util::lean_version(t))))
                .unwrap_or_default();
            format!(
                "QED checked {} again{with}. {}",
                project(
                    &project_name(owner, p, repo_url.as_deref(), with_owner),
                    Some(&format!("/v/{run_id}"))
                ),
                if *passed {
                    "It passed."
                } else {
                    "It did not pass."
                }
            )
        }
        Event::Followed { by, .. } => format!(
            "<a href=\"{}\">{}</a> followed {}.",
            util::esc(&owners::page(by)),
            util::esc(by),
            util::esc(name)
        ),
    };
    EventView {
        html,
        day: util::day(&at),
        iso: util::rfc3339(&at),
    }
}

/// `/{handle}.md`: who it is and the newest results, for agents.
pub(super) async fn markdown(st: &Shared, who: &Who) -> PageResult {
    let login = &who.login;
    let about = match &who.standing {
        Standing::Unclaimed => format!(
            "Not claimed yet. QED attributes these results to the GitHub account {login} because it owns their repositories."
        ),
        Standing::ClaimedBy(h) => {
            format!("Claimed by @{h}, who signed in as the GitHub account {login}.")
        }
        Standing::Account => match who.account.as_ref().and_then(|a| a.github.as_deref()) {
            Some(g) => format!("A QED account, signed in with the GitHub account {g}."),
            None => "A QED account.".to_string(),
        },
    };
    let mut summary = results_text(who.summary.verified);
    if who.summary.conditional > 0 {
        summary.push_str(&format!(
            " · {} conditional",
            util::n(who.summary.conditional)
        ));
    }
    let name = who.name();
    let mut md = format!("# @{login}\n\n");
    if &name != login {
        md.push_str(&format!("{name}\n\n"));
    }
    if !who.fields.biography.is_empty() {
        md.push_str(&format!("{}\n\n", who.fields.biography));
    }
    md.push_str(&format!("{about}\n\n{summary}.\n\n## Newest results\n\n"));
    if !who.projects.is_empty() {
        let filter = RecentFilter {
            projects: Some(who.projects.iter().map(|p| p.id).collect()),
            ..Default::default()
        };
        for r in theorems::recent_page(&st.db, &filter, Sort::FirstVerified, None, 20).await? {
            md.push_str(&format!(
                "- [{}]({}) · {} · first verified {}\n",
                r.name,
                st.cfg.url(&qed_core::address::theorem_path(
                    &r.project_address,
                    &r.name
                )),
                r.status,
                util::day_opt(&r.first_verified_at)
            ));
        }
    }
    Ok(md_response(md, &st.cfg.url(&who.page), None).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    #[test]
    fn the_grid_starts_at_the_first_result_and_grades_by_quartile() {
        let days: Vec<(NaiveDate, i64)> = d(12, 7)
            .iter_days()
            .take(12)
            .enumerate()
            .map(|(i, day)| (day, [0, 1, 0, 2, 0, 0, 3, 0, 10, 0, 0, 4][i]))
            .collect();
        let g = grid(&days, d(12, 18)).unwrap();
        assert_eq!(g.cells.len(), 12);
        // 7 Dec 2026 is a Monday.
        assert_eq!(g.row, 0);
        let levels: Vec<u8> = g.cells.iter().map(|c| c.level).collect();
        assert_eq!(levels, vec![0, 1, 0, 1, 0, 0, 2, 0, 4, 0, 0, 3]);
        assert_eq!(
            g.label,
            "20 results first verified on 5 days since 7 Dec 2026"
        );
        assert_eq!(g.heading, "Results first verified since 7 Dec 2026");
        assert_eq!(g.cells[8].title.as_deref(), Some("10 results, 15 Dec 2026"));
        assert!(g.cells[0].title.is_none());
        assert!(grid(&[(d(12, 1), 0)], d(12, 1)).is_none());
        assert!(grid(&[], d(12, 1)).is_none());
    }

    #[test]
    fn events_read_as_sentences_and_escape_what_others_wrote() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let e = Event::Followed {
            by: "noor".into(),
            at,
        };
        assert_eq!(
            event(&e, "Ada <L>", false).html,
            "<a href=\"/noor\">noor</a> followed Ada &lt;L&gt;."
        );
        let run = uuid::Uuid::nil();
        let e = Event::CheckedAgain {
            owner: "ada".into(),
            project: "qed-examples".into(),
            repo_url: None,
            run_id: run,
            passed: false,
            toolchain: Some("leanprover/lean4:v4.36.0".into()),
            at,
        };
        assert_eq!(
            event(&e, "Ada", false).html,
            format!(
                "QED checked <a href=\"/v/{run}\">qed-examples</a> again with Lean 4.36.0. It did not pass."
            )
        );
        // On Home, where events come from many owners, the project is named with its owner.
        assert!(
            event(&e, "you", true)
                .html
                .contains(">ada/qed-examples</a> again")
        );
        let e = Event::Verified {
            owner: "ada".into(),
            project: "qed-examples".into(),
            address: "ada/qed-examples".into(),
            repo_url: None,
            run_day: d(12, 15),
            count: 10_000,
            more_than: true,
            first: vec![],
            at,
        };
        assert_eq!(
            event(&e, "Ada", false).html,
            "More than 10,000 new results verified in <a href=\"/ada/qed-examples\">qed-examples</a>."
        );
        assert_eq!(event(&e, "Ada", false).day, "15 Dec 2026");
        // A GitHub project goes by its repository's name, as cards name it.
        let mathlib = Some("https://github.com/leanprover-community/mathlib4".to_string());
        let e = Event::CheckedAgain {
            owner: "leanprover-community".into(),
            project: "mathlib".into(),
            repo_url: mathlib.clone(),
            run_id: run,
            passed: true,
            toolchain: None,
            at,
        };
        assert!(
            event(&e, "you", true)
                .html
                .contains(">leanprover-community/mathlib4</a> again"),
            "{}",
            event(&e, "you", true).html
        );
        assert!(event(&e, "x", false).html.contains(">mathlib4</a> again"));
        let e = Event::Verified {
            owner: "leanprover-community".into(),
            project: "mathlib".into(),
            address: "leanprover-community/mathlib4".into(),
            repo_url: mathlib,
            run_day: d(12, 15),
            count: 2,
            more_than: false,
            first: vec![],
            at,
        };
        assert!(
            event(&e, "you", true).html.contains(
                "<a href=\"/leanprover-community/mathlib4\">leanprover-community/mathlib4</a>."
            ),
            "the project links to its page on QED"
        );
    }
}
