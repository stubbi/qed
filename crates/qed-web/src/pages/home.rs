//! The registry home: native search and the verified-only database count.

use askama::Template;
use axum::extract::State;
use axum::http::HeaderMap;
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
    url: String,
}

fn hero_posters(st: &Shared) -> Vec<HeroPoster> {
    // The original renderer has a constant vertical field of view, and caps
    // device pixel ratio at two. Select one still near the actual viewport
    // height, aspect ratio and render density, without downloading the others.
    let geometries = [
        ("(width < 640px) and (aspect-ratio < 11/20)", "mobile"),
        (
            "(width < 640px) and (11/20 <= aspect-ratio < 1/1)",
            "mobile-compact",
        ),
        (
            "(width < 640px) and (1/1 <= aspect-ratio < 3/2)",
            "mobile-landscape",
        ),
        ("(width < 640px) and (aspect-ratio >= 3/2)", "mobile-wide"),
        ("(width >= 640px) and (aspect-ratio >= 2/1)", "ultrawide"),
        (
            "(width >= 640px) and (aspect-ratio < 5/3) and (height < 950px)",
            "desktop",
        ),
        (
            "(width >= 640px) and (aspect-ratio < 5/3) and (height >= 950px)",
            "desktop-tall",
        ),
        (
            "(width >= 640px) and (5/3 <= aspect-ratio < 2/1) and (height < 950px)",
            "wide",
        ),
        (
            "(width >= 640px) and (5/3 <= aspect-ratio < 2/1) and (height >= 950px)",
            "wide-tall",
        ),
    ];
    let densities = [
        ("(resolution < 1.25dppx)", ""),
        ("(1.25dppx <= resolution < 1.75dppx)", "-1_5x"),
        ("(resolution >= 1.75dppx)", "-2x"),
    ];
    geometries
        .into_iter()
        .flat_map(|(geometry, variant)| {
            densities.map(move |(density, suffix)| HeroPoster {
                media: format!("{geometry} and {density}"),
                url: st.assets.url(&format!("milky-way-{variant}{suffix}.webp")),
            })
        })
        .collect()
}

pub async fn get(State(st): State<Shared>, headers: HeaderMap) -> Response {
    match inner(&st, &headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, "/"),
    }
}

async fn inner(st: &Shared, headers: &HeaderMap) -> PageResult {
    let c = st.counts().await?;
    let listed = c.verified + c.conditional;
    let description = "QED is the registry of Lean-verified results. Search exact statements, their assumptions and the evidence of each verification.";
    let mut meta = Meta::new(st, "/", "The proof registry", description);
    meta.og_title = "The proof registry · QED".into();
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
                    "target": {"@type": "EntryPoint", "urlTemplate": st.cfg.url("/search?q={search_term_string}")},
                    "query-input": "required name=search_term_string"
                }
            }
        ]
    }));
    if wants_markdown(headers) {
        let latest = theorems::latest(&st.db, 12).await?;
        return Ok(home_markdown(st, &latest, listed).await);
    }
    let mut chrome = Chrome::new(st, "home", vec![]);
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
         - Search: {}/search?q=...\n- REST API: {}/api (OpenAPI at {}/api/openapi.json)\n- MCP server: {}/mcp\n\
         - The log and its signed head: {}/log\n\n## Newly verified\n\n",
        util::n(listed),
        st.cfg.origin,
        st.cfg.origin,
        st.cfg.origin,
        st.cfg.origin,
        st.cfg.origin
    );
    for r in latest {
        md.push_str(&format!(
            "- [{}]({}{}) ({}, verified {}){}\n",
            crate::render::record_title(&r.name, r.polarity.as_deref()),
            st.cfg.origin,
            util::slug_path(&r.slug),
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
