//! The registry home: native search and the verified-only database count. Signed in, `/` is the
//! account's home instead (`feed.rs`).

use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use qed_core::read::{registry, theorems};

use super::{Chrome, Meta, PageResult, html, markdown, wants_markdown};
use crate::state::Shared;
use crate::util;

#[derive(Template)]
#[template(path = "home.html")]
pub struct Home {
    pub meta: Meta,
    pub chrome: Chrome,
    pub verified: String,
    pub verified_raw: i64,
    pub result_label: &'static str,
    pub counted_at: String,
    pub landing_js: String,
    pub background_js: String,
    posters: Vec<HeroPoster>,
    pub poster_desktop: String,
}

struct HeroPoster {
    media: String,
    srcset: String,
}

fn hero_posters(st: &Shared) -> Vec<HeroPoster> {
    // The original renderer has a constant vertical field of view, fixed
    // particle sizes, and a render density capped at two. Match all three.
    // Each still reaches the widest aspect ratio of its group, so object-fit:
    // cover crops its sides and keeps the camera's scale. The capture sizes
    // are in scripts/capture-hero-stills.py.
    let mut posters = Vec::new();
    let mut add = |media: String, variant: String| {
        let url = |suffix: &str| st.assets.url(&format!("milky-way-{variant}{suffix}.webp"));
        posters.push(HeroPoster {
            media,
            srcset: format!("{} 1x, {} 1.5x, {} 2x", url(""), url("-1_5x"), url("-2x")),
        });
    };
    for (aspect, variant) in [
        ("(aspect-ratio < 11/20)", "mobile"),
        ("(11/20 <= aspect-ratio < 5/8)", "mobile-compact"),
        ("(5/8 <= aspect-ratio < 4/5)", "mobile-short"),
        ("(4/5 <= aspect-ratio < 1/1)", "mobile-square"),
        ("(1/1 <= aspect-ratio < 3/2)", "mobile-landscape"),
        ("(aspect-ratio >= 3/2)", "mobile-wide"),
    ] {
        add(format!("(width < 640px) and {aspect}"), variant.into());
    }
    // Tablets held upright.
    for (height, variant) in [
        ("(height < 1150px)", "portrait"),
        ("(height >= 1150px)", "portrait-tall"),
    ] {
        add(
            format!("(width >= 640px) and (aspect-ratio < 17/20) and {height}"),
            variant.into(),
        );
    }
    for (aspect, family) in [
        ("(17/20 <= aspect-ratio < 5/3)", "desktop"),
        ("(5/3 <= aspect-ratio < 2/1)", "wide"),
        ("(aspect-ratio >= 2/1)", "ultrawide"),
    ] {
        for (height, suffix) in [
            ("(height < 570px)", "-short"),
            ("(570px <= height < 750px)", "-medium"),
        ] {
            add(
                format!("(width >= 640px) and {aspect} and {height}"),
                format!("{family}{suffix}"),
            );
        }
        if family == "ultrawide" {
            add(
                format!("(width >= 640px) and {aspect} and (height >= 750px)"),
                family.into(),
            );
        } else {
            for (height, suffix) in [
                ("(750px <= height < 950px)", ""),
                ("(height >= 950px)", "-tall"),
            ] {
                add(
                    format!("(width >= 640px) and {aspect} and {height}"),
                    format!("{family}{suffix}"),
                );
            }
        }
    }
    posters
}

pub async fn get(State(st): State<Shared>, RawQuery(q): RawQuery, headers: HeaderMap) -> Response {
    // Signed in, `/` is the account's home. Only a request with a session cookie asks the database.
    if crate::workspace::cookie_digest(&st, &headers).is_some()
        && let Some(account) = crate::auth::current(&st, &headers).await
    {
        let q = super::feed::HomeQuery::parse(q.as_deref());
        return per_session(super::feed::page(&st, &account, &q).await, false);
    }
    let r = match inner(&st, &headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, "/"),
    };
    per_session(r, true)
}

/// `/` answers differently once someone signs in, so no cache may give one visit's page to
/// another: the answer varies by cookie, and a signed-out page is checked again before each use.
/// The signed-in home keeps its own `private, no-store`.
fn per_session(mut r: Response, signed_out: bool) -> Response {
    let h = r.headers_mut();
    h.insert(
        header::VARY,
        HeaderValue::from_static("Accept, Accept-Encoding, Cookie"),
    );
    if signed_out {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    r
}

async fn inner(st: &Shared, headers: &HeaderMap) -> PageResult {
    let c = st.counts().await?;
    let listed = c.verified + c.conditional;
    let description = "QED is the registry of verified Lean 4 proofs. Search exact Lean statements, their assumptions and the evidence of each verification.";
    let mut meta = Meta::new(st, "/", "The registry of verified Lean proofs", description);
    meta.og_title = "QED, the registry of verified Lean proofs".into();
    meta.markdown = Some("/index.md".into());
    let meta = meta.ld(serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "WebSite",
                "@id": st.cfg.url("/#website"),
                "name": "QED",
                "url": st.cfg.url("/"),
                "description": description,
                "potentialAction": {
                    "@type": "SearchAction",
                    "target": {"@type": "EntryPoint", "urlTemplate": st.cfg.url("/explore?q={search_term_string}")},
                    "query-input": "required name=search_term_string"
                }
            }
        ]
    }));
    if wants_markdown(headers) {
        let latest = theorems::latest(&st.db, 12).await?;
        return Ok(home_markdown(st, &latest, listed).await);
    }
    let mut chrome = Chrome::new(st, "home");
    chrome.preload.push(st.assets.url("fonts/plex-600.woff2"));
    let verified = registry::verified_results(&st.db, &c).await?;
    let page = Home {
        meta,
        chrome,
        verified: util::n(verified),
        verified_raw: verified,
        result_label: if verified == 1 { "result" } else { "results" },
        counted_at: c.counted_at.as_ref().map(util::rfc3339).unwrap_or_default(),
        landing_js: st.assets.url("landing.js"),
        background_js: st.assets.url("milky-way.js"),
        posters: hero_posters(st),
        poster_desktop: st.assets.url("milky-way-desktop.webp"),
    };
    Ok(html(&page, None))
}

/// `/index.md`: the home page for agents.
pub async fn markdown_get(State(st): State<Shared>) -> Response {
    let latest = theorems::latest(&st.db, 20).await.unwrap_or_default();
    let listed = st
        .counts()
        .await
        .map(|c| c.verified + c.conditional)
        .unwrap_or(0);
    home_markdown(&st, &latest, listed).await
}

async fn home_markdown(st: &Shared, latest: &[theorems::TheoremRow], listed: i64) -> Response {
    let mut md = format!(
        "# QED\n\nQED lists Lean theorems that QED verified itself: a sandboxed build, an export of the compiled \
         environment, a replay through the kernels that count for its Lean version and an axiom check. {} theorems are listed.\n\n\
         QED checks the Lean statement shown on each page. It does not check whether a statement means what its \
         authors say about it in prose.\n\n\
         - Search: {o}/explore?q=...\n- REST API: {o}/api/v1 (OpenAPI at {o}/api/openapi.json)\n\
         - MCP server: {o}/mcp\n- How to connect an agent: {o}/connect\n\n## Newly verified\n\n",
        util::n(listed),
        o = st.cfg.origin,
    );
    for r in latest {
        md.push_str(&format!(
            "- [{}]({}{}) ({}, verified {}){}\n",
            crate::render::record_title(&r.name, r.polarity.as_deref()),
            st.cfg.origin,
            qed_core::address::theorem_path(&r.project_address, &r.name),
            r.project_name,
            util::day_opt(&r.first_verified_at),
            if r.status == "conditional" {
                ", conditional"
            } else {
                ""
            }
        ));
    }
    markdown(md, &st.cfg.url("/"), None)
}
