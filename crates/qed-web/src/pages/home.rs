//! The home page: search first, what QED is, the latest verified theorems, counts.

use askama::Template;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use qed_core::read::{fields, registry, theorems};

use super::{Chrome, Meta, PageResult, Row, html, markdown, wants_markdown};
use crate::state::Shared;
use crate::util;

pub struct Card {
    pub name: String,
    pub href: String,
    pub blurb: String,
    pub count: String,
}

#[derive(Template)]
#[template(path = "home.html")]
pub struct Home {
    pub meta: Meta,
    pub chrome: Chrome,
    pub verified: String,
    pub conditional: String,
    pub projects: String,
    pub runs: String,
    pub log_entries: String,
    pub counted_at: String,
    pub listed: i64,
    pub rows: Vec<Row>,
    pub fields: Vec<Card>,
    pub sources: Vec<Card>,
    pub examples: Vec<(String, String)>,
}

pub async fn get(State(st): State<Shared>, headers: HeaderMap) -> Response {
    match inner(&st, &headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, "/"),
    }
}

async fn inner(st: &Shared, headers: &HeaderMap) -> PageResult {
    let c = st.counts().await?;
    let latest = theorems::latest(&st.db, 12).await?;
    let fc = registry::field_counts(&st.db).await?;
    let count_of = |id: &str| -> i64 { qed_core::read::stats::count_in(&fc, id) };
    let fields_cards: Vec<Card> = fields::FIELDS
        .iter()
        .filter(|f| f.is_top())
        .map(|f| Card {
            name: f.name.into(),
            href: format!("/f/{}", f.id),
            blurb: f.blurb.into(),
            count: util::plural(count_of(f.id), "verified theorem", "verified theorems"),
        })
        .collect();
    let sources: Vec<Card> = registry::sources(&st.db)
        .await?
        .into_iter()
        .filter(|s| s.theorems > 0)
        .take(6)
        .map(|s| Card {
            href: format!("/s/{}", util::seg(&s.id)),
            blurb: s.description.clone().unwrap_or_default(),
            count: util::plural(s.theorems, "verified theorem", "verified theorems"),
            name: s.name,
        })
        .collect();
    let listed = c.verified + c.conditional;
    let description = format!(
        "QED lists {} Lean theorems that it verified itself, each with its exact statement, each kernel's verdict, \
         its axioms and a sealed record in a public, signed log.",
        util::n(listed)
    );
    let mut meta = Meta::new(st, "/", "QED", &description);
    meta.og_title = "QED: Lean theorems verified by QED".into();
    meta.title = "QED: the registry of Lean-verified theorems".into();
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
        return Ok(home_markdown(st, &latest, listed).await);
    }
    let page = Home {
        meta,
        chrome: Chrome::new(st, "home", vec![]),
        verified: util::n(c.verified),
        conditional: util::n(c.conditional),
        projects: util::n(c.projects),
        runs: util::n(c.verifications),
        log_entries: util::n(c.log_entries),
        counted_at: c.counted_at.as_ref().map(util::when).unwrap_or_default(),
        listed,
        rows: latest.iter().map(Row::from).collect(),
        fields: fields_cards,
        sources,
        examples: vec![
            (
                "infinitely many primes".into(),
                "/search?q=infinitely+many+primes".into(),
            ),
            (
                "Nat.Prime.two_le".into(),
                "/search?q=Nat.Prime.two_le".into(),
            ),
            (
                "quadratic reciprocity".into(),
                "/search?q=quadratic+reciprocity".into(),
            ),
        ],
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
