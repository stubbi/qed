//! `/@{login}`: an owner's page. Until sign-in exists, an owner is a GitHub account that owns
//! repositories QED verified, shown as unclaimed: its projects and its newest results.

use askama::Template;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::read::owners;
use qed_core::read::theorems::{self, RecentFilter, RecentKey, Sort};
use serde::Deserialize;

use super::explore::Card;
use super::{Chrome, Meta, PageError, PageResult, html, markdown, wants_markdown};
use crate::state::Shared;
use crate::util;

/// Results per page.
const PAGE: i64 = 20;

#[derive(Deserialize, Default)]
pub struct ProfileQuery {
    /// Where the list starts: the cursor of the previous page's last result.
    pub after: Option<String>,
}

pub struct ProjectRow {
    pub name: String,
    pub href: String,
    pub repo: String,
    pub description: Option<String>,
    pub count: String,
    pub last: String,
    pub last_iso: String,
}

#[derive(Template)]
#[template(path = "profile.html")]
pub struct ProfilePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub login: String,
    pub github: String,
    pub summary: String,
    pub projects: Vec<ProjectRow>,
    pub cards: Vec<Card>,
    pub next: Option<String>,
    pub first_page: bool,
}

pub async fn get(st: Shared, handle: &str, q: ProfileQuery, headers: &HeaderMap) -> Response {
    let path = format!("/@{}", util::seg(handle));
    match inner(&st, handle, &q, headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, &path),
    }
}

async fn inner(st: &Shared, handle: &str, q: &ProfileQuery, headers: &HeaderMap) -> PageResult {
    let (handle, md_path) = match handle.strip_suffix(".md") {
        Some(h) => (h, true),
        None => (handle, false),
    };
    let as_md = md_path || wants_markdown(headers);
    let missing = || {
        PageError::not_found(
            format!("QED has no owner called @{handle}"),
            "An owner's page appears once QED has verified a theorem from one of its GitHub repositories.",
        )
    };
    if !owners::valid_login(handle) {
        return Err(missing());
    }
    let projects: Vec<_> = owners::projects(&st.db, handle)
        .await?
        .into_iter()
        .filter(|p| p.theorems > 0)
        .collect();
    let Some(login) = projects
        .iter()
        .find_map(|p| p.repo_url.as_deref().and_then(owners::github_owner))
        .map(str::to_string)
    else {
        return Err(missing());
    };
    // One address per owner: the letter case its repositories use.
    if login != handle {
        let mut to = format!("/@{login}{}", if md_path { ".md" } else { "" });
        if let Some(a) = &q.after {
            to.push_str(&format!("?after={}", util::q(a)));
        }
        return Ok(Redirect::permanent(&to).into_response());
    }

    let verified: i64 = projects.iter().map(|p| p.theorems - p.conditional).sum();
    let conditional: i64 = projects.iter().map(|p| p.conditional).sum();
    let after = q.after.as_deref().and_then(RecentKey::decode);
    let filter = RecentFilter {
        projects: Some(projects.iter().map(|p| p.id).collect()),
        ..Default::default()
    };
    let mut rows =
        theorems::recent_page(&st.db, &filter, Sort::FirstVerified, after, PAGE + 1).await?;
    let more = rows.len() as i64 > PAGE;
    rows.truncate(PAGE as usize);
    let next = if more {
        rows.last()
            .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
            .map(|k| format!("/@{login}?after={}", util::q(&k.encode())))
    } else {
        None
    };

    let mut summary = format!(
        "{} verified Lean {}",
        util::n(verified),
        if verified == 1 { "result" } else { "results" }
    );
    if conditional > 0 {
        summary.push_str(&format!(" · {} conditional", util::n(conditional)));
    }
    summary.push_str(&format!(
        " · {}",
        util::plural(projects.len() as i64, "project", "projects")
    ));

    if as_md {
        let mut md = format!(
            "# @{login}\n\nUnclaimed. QED attributes these projects to the GitHub account {login} because it owns their repositories.\n\n{summary}.\n\n## Projects\n\n"
        );
        for p in &projects {
            md.push_str(&format!(
                "- [{}]({}) · {}\n",
                p.name,
                st.cfg.url(&format!("/p/{}", util::seg(&p.slug))),
                util::plural(p.theorems, "theorem", "theorems")
            ));
        }
        md.push_str("\n## Newest results\n\n");
        for r in &rows {
            md.push_str(&format!(
                "- [{}]({}) · {} · first verified {}\n",
                r.name,
                st.cfg.url(&util::slug_path(&r.slug)),
                r.status,
                util::day_opt(&r.first_verified_at)
            ));
        }
        return Ok(markdown(md, &st.cfg.url(&format!("/@{login}")), None).into_response());
    }

    let title = format!("@{login} · Verified Lean results");
    let description = format!(
        "{summary} from GitHub repositories owned by {login}, each verified by QED with the exact Lean statement."
    );
    let mut meta =
        Meta::new(st, &format!("/@{login}"), &title, &description).ld(serde_json::json!({
            "@type": "ProfilePage",
            "name": format!("@{login}"),
            "url": st.cfg.url(&format!("/@{login}")),
            "sameAs": format!("https://github.com/{login}"),
        }));
    meta.markdown = Some(format!("/@{login}.md"));
    if q.after.is_some() {
        meta = meta.noindex();
    }
    let robots = meta.robots;
    let page = ProfilePage {
        meta,
        chrome: Chrome::new(st, "profile", vec![]),
        github: format!("https://github.com/{login}"),
        summary,
        projects: projects
            .iter()
            .map(|p| ProjectRow {
                name: p.name.clone(),
                href: format!("/p/{}", util::seg(&p.slug)),
                repo: p.repo_url.clone().unwrap_or_default(),
                description: p.description.clone().filter(|d| !d.trim().is_empty()),
                count: util::plural(p.theorems, "theorem", "theorems"),
                last: util::day_opt(&p.last_verified_at),
                last_iso: p
                    .last_verified_at
                    .as_ref()
                    .map(util::rfc3339)
                    .unwrap_or_default(),
            })
            .collect(),
        cards: rows.iter().map(Card::plain).collect(),
        next,
        first_page: q.after.is_none(),
        login,
    };
    Ok(html(&page, robots))
}
