//! Official QED brand assets and a factual description for publications and partners.

use askama::Template;
use axum::extract::State;
use axum::response::Response;

use super::{Chrome, Meta, html};
use crate::state::Shared;

const DESCRIPTION: &str = "QED is a public registry of research results verified in Lean 4. Each listed result has passed QED's verification process. Its record identifies the formal statement, the assumptions it uses and the verification evidence.";

struct Logo {
    label: &'static str,
    detail: &'static str,
    surface: &'static str,
    alt: &'static str,
    preview: String,
    svg: String,
    png: String,
}

#[derive(Template)]
#[template(path = "press.html")]
struct Press {
    meta: Meta,
    chrome: Chrome,
    description: &'static str,
    logos: Vec<Logo>,
    email: Option<String>,
    issues: String,
}

pub async fn get(State(st): State<Shared>) -> Response {
    let meta = Meta::new(
        &st,
        "/press",
        "Press kit and official logos",
        "Official QED logos in SVG and PNG, the media kit and the facts about the registry of Lean-verified proofs, for publications, events and partners.",
    )
    .ld(serde_json::json!({
        "@context": "https://schema.org",
        "@type": "WebPage",
        "name": "QED press and media kit",
        "url": st.cfg.url("/press"),
        "about": {"@id": st.cfg.url("/#org")}
    }));
    let logos = [
        (
            "qed-wordmark-on-light",
            "For light backgrounds",
            "Transparent · 1200 px wide",
            "light",
            "QED wordmark in dark ink",
        ),
        (
            "qed-wordmark-on-dark",
            "For dark backgrounds",
            "Transparent · 1200 px wide",
            "dark",
            "QED wordmark in warm white",
        ),
        (
            "qed-compact-mark",
            "Compact mark",
            "512 × 512 px PNG",
            "compact",
            "Q and the proof square in white on black",
        ),
    ]
    .into_iter()
    .map(|(stem, label, detail, surface, alt)| Logo {
        label,
        detail,
        surface,
        alt,
        preview: st.assets.url(&format!("press/{stem}.svg")),
        svg: format!("/static/press/{stem}.svg"),
        png: format!("/static/press/{stem}.png"),
    })
    .collect();
    let mut chrome = Chrome::new(&st, "press");
    chrome.preload.push(st.assets.url("fonts/plex-600.woff2"));
    html(
        &Press {
            meta,
            chrome,
            description: DESCRIPTION,
            logos,
            email: st.cfg.press_email.clone(),
            issues: format!("{}/issues", st.cfg.repo_url.trim_end_matches('/')),
        },
        None,
    )
}
