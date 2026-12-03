//! Server-rendered pages. Each page builds a view model from `qed_core::read` and renders an
//! Askama template from `web/templates`.

pub mod browse;
pub mod docs;
pub mod doi;
pub mod home;
pub mod log;
pub mod run;
pub mod search;
pub mod submit;
pub mod theorem;

use askama::Template;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_core::read::kernels::{self, KernelResult};
use qed_core::read::theorems::TheoremRow;

use crate::state::AppState;
use crate::util::{self, esc};

/// What goes in `<head>`.
pub struct Meta {
    pub title: String,
    pub og_title: String,
    pub description: String,
    pub canonical: String,
    pub robots: Option<&'static str>,
    pub og_type: &'static str,
    pub og_image: String,
    pub og_image_alt: String,
    pub json_ld: String,
    pub markdown: Option<String>,
    pub feed: Option<(String, String)>,
    /// Dublin Core elements as `(DC.<element>, value)`, for a page a reference manager can save:
    /// a listed theorem's (`crate::cite`). Declared with `<link rel="schema.DC">`.
    pub dublin_core: Vec<(&'static str, String)>,
    /// Seconds after which a page without JavaScript reloads (runs in progress).
    org: serde_json::Value,
}

impl Meta {
    /// A page at `path` on the canonical origin. `title` is the page's own name; the site name is
    /// added after it.
    pub fn new(st: &AppState, path: &str, title: &str, description: &str) -> Meta {
        let full = if title == "QED" {
            title.to_string()
        } else {
            format!("{title} · QED")
        };
        let mut m = Meta {
            title: full,
            og_title: title.to_string(),
            description: util::clip(description, 300),
            canonical: st.cfg.url(path),
            robots: None,
            og_type: "website",
            og_image: st.cfg.url("/og/site.png"),
            og_image_alt: "QED followed by the end-of-proof mark, with the line: Lean theorems verified by QED.".into(),
            json_ld: "{}".into(),
            markdown: None,
            feed: None,
            dublin_core: vec![],
            org: serde_json::json!({
                "@type": "Organization",
                "@id": st.cfg.url("/#org"),
                "name": "QED",
                "url": st.cfg.url("/"),
                "logo": st.cfg.url("/icon-512.png"),
                "sameAs": [st.cfg.repo_url.clone()]
            }),
        };
        let org = m.org.clone();
        m.json_ld =
            serde_json::json!({"@context": "https://schema.org", "@graph": [org]}).to_string();
        m
    }
    /// Keep the page out of search engines but let them follow its links.
    pub fn noindex(mut self) -> Meta {
        self.robots = Some("noindex, follow");
        self
    }
    /// Structured data, serialised safely for a `<script>` element. The site's `Organization`
    /// is added to every page's graph.
    pub fn ld(mut self, v: serde_json::Value) -> Meta {
        let mut v = v;
        let mut graph: Vec<serde_json::Value> =
            match v.get_mut("@graph").and_then(|g| g.as_array_mut()) {
                Some(g) => std::mem::take(g),
                None => {
                    let mut one = v.clone();
                    if let Some(o) = one.as_object_mut() {
                        o.remove("@context");
                    }
                    vec![one]
                }
            };
        graph.push(self.org.clone());
        let doc = serde_json::json!({"@context": "https://schema.org", "@graph": graph});
        self.json_ld = doc.to_string().replace("</", "<\\/");
        self
    }
}

/// The parts of the page around the content.
pub struct Chrome {
    pub css: String,
    pub js: String,
    pub favicon_svg: String,
    pub touch_icon: String,
    pub preload: Vec<String>,
    pub nav: &'static str,
    pub fixtures: bool,
    pub crumbs: Vec<(String, String)>,
    pub repo_url: String,
}

impl Chrome {
    pub fn new(st: &AppState, nav: &'static str, crumbs: Vec<(String, String)>) -> Chrome {
        Chrome {
            css: st.assets.url("site.css"),
            js: st.assets.url("site.js"),
            favicon_svg: st.assets.url("favicon.svg"),
            touch_icon: "/icon-180.png".into(),
            preload: vec![
                st.assets.url("fonts/plex-400.woff2"),
                st.assets.url("fonts/stix-600.woff2"),
            ],
            nav,
            fixtures: st.has_fixtures(),
            crumbs,
            repo_url: st.cfg.repo_url.clone(),
        }
    }
}

/// `BreadcrumbList` structured data for crumbs.
pub fn breadcrumb_ld(st: &AppState, crumbs: &[(String, String)]) -> serde_json::Value {
    let items: Vec<serde_json::Value> = crumbs
        .iter()
        .enumerate()
        .map(|(i, (name, href))| {
            serde_json::json!({"@type": "ListItem", "position": i + 1, "name": name, "item": st.cfg.url(href)})
        })
        .collect();
    serde_json::json!({"@type": "BreadcrumbList", "itemListElement": items})
}

/// One square of a kernel strip.
#[derive(Clone)]
pub struct Mark {
    pub class: &'static str,
    pub name: String,
    pub verdict: &'static str,
    pub about: &'static str,
    pub detail: String,
    /// False for an advisory kernel: shown, never deciding.
    pub counts: bool,
}

/// The marks of a run, one per kernel, from its kernels record.
pub fn marks(kernels_json: &serde_json::Value) -> Vec<Mark> {
    kernels::from_json(kernels_json).iter().map(mark).collect()
}

fn mark(k: &KernelResult) -> Mark {
    let mut detail = String::new();
    if let Some(v) = &k.version {
        detail.push_str(v);
    }
    if let Some(s) = k.seconds {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&util::duration(s));
    }
    if !k.counts {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str("advisory");
    }
    if !k.recorded.is_empty()
        && k.verdict.label() != k.recorded
        && k.verdict != kernels::Verdict::Accepted
        && k.recorded != "fault"
    {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&k.recorded.replace('_', " "));
    }
    Mark {
        class: k.verdict.class(),
        name: k.name.clone(),
        verdict: k.verdict.label(),
        about: k.about,
        detail,
        counts: k.counts,
    }
}

/// A one-line description of a strip for screen readers and tooltips.
pub fn strip_label(marks: &[Mark]) -> String {
    let counted = marks.iter().filter(|m| m.counts).count();
    let acc = marks
        .iter()
        .filter(|m| m.counts && m.class == "acc")
        .count();
    let mut parts = vec![format!("{acc} of {counted} counted kernels accepted")];
    for m in marks.iter().filter(|m| m.counts && m.class != "acc") {
        parts.push(format!("{}: {}", m.name, m.verdict));
    }
    let advisory: Vec<String> = marks
        .iter()
        .filter(|m| !m.counts && m.class != "nr")
        .map(|m| format!("{} {}", m.name, m.verdict))
        .collect();
    if !advisory.is_empty() {
        parts.push(format!("Advisory, not deciding: {}", advisory.join(", ")));
    }
    parts.join(". ")
}

/// The HTML of a small strip, used in lists.
pub fn strip_html(marks: &[Mark], large: bool) -> String {
    let label = strip_label(marks);
    let mut s = format!(
        "<span class=\"strip{}\" role=\"img\" aria-label=\"{}\" title=\"{}\">",
        if large { " lg" } else { "" },
        esc(&label),
        esc(&label)
    );
    for m in marks {
        let adv = if m.counts { "" } else { " adv" };
        s.push_str(&format!("<i class=\"k {}{adv}\"></i>", m.class));
    }
    s.push_str("</span>");
    s
}

/// A theorem in a list.
pub struct Row {
    pub href: String,
    pub name_html: String,
    pub name: String,
    pub title: Option<String>,
    pub statement: String,
    pub project: String,
    pub project_href: String,
    /// When QED first verified it.
    pub date: String,
    pub date_iso: String,
    /// The latest run, when it was on a later day.
    pub rerun: Option<(String, String)>,
    /// One more fact for this list, such as a similarity score.
    pub extra: Option<String>,
    pub conditional: bool,
    pub strip: String,
}

/// A statement as lists show it: without universe parameters or a leading colon.
pub fn list_statement(t: &str) -> &str {
    let mut t = t.trim();
    if t.starts_with(".{")
        && let Some(i) = t.find('}')
    {
        t = t[i + 1..].trim_start();
    }
    t.trim_start_matches(':').trim_start()
}

/// Break a Lean name after its dots so long names wrap at sensible places.
pub fn name_html(name: &str) -> String {
    esc(name).replace('.', ".<wbr>").replace('_', "_<wbr>")
}

impl Row {
    pub fn from(r: &TheoremRow) -> Row {
        let marks = marks(r.kernels.as_ref().unwrap_or(&serde_json::Value::Null));
        Row {
            href: util::slug_path(&r.slug),
            name_html: if qed_core::read::is_disproof(r.polarity.as_deref()) {
                format!("Disproof of {}", name_html(&r.name))
            } else {
                name_html(&r.name)
            },
            name: r.name.clone(),
            title: r.title.clone(),
            statement: util::clip(list_statement(r.type_text.as_deref().unwrap_or("")), 220),
            project: r.project_name.clone(),
            project_href: format!("/p/{}", util::seg(&r.project_slug)),
            date: util::day_opt(&r.first_verified_at.or(r.last_verified_at)),
            date_iso: r
                .first_verified_at
                .or(r.last_verified_at)
                .as_ref()
                .map(util::rfc3339)
                .unwrap_or_default(),
            rerun: match (r.first_verified_at, r.last_verified_at) {
                (Some(f), Some(l)) if util::day(&f) != util::day(&l) => {
                    Some((util::day(&l), util::rfc3339(&l)))
                }
                _ => None,
            },
            conditional: r.status == "conditional",
            extra: None,
            strip: strip_html(&marks, false),
        }
    }
}

/// Render a template into an HTML response with the site's headers.
pub fn html<T: Template>(t: &T, robots: Option<&str>) -> Response {
    html_status(t, robots, StatusCode::OK)
}

/// As [`html`], with a status code.
pub fn html_status<T: Template>(t: &T, robots: Option<&str>, status: StatusCode) -> Response {
    match t.render() {
        Ok(body) => {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            headers.insert(
                header::VARY,
                HeaderValue::from_static("Accept, Accept-Encoding"),
            );
            if let Some(r) = robots {
                if let Ok(v) = HeaderValue::from_str(r) {
                    headers.insert("x-robots-tag", v);
                }
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            } else if status == StatusCode::OK {
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=60, stale-while-revalidate=600"),
                );
            } else {
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            }
            (status, headers, body).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "template failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "The page could not be rendered.",
            )
                .into_response()
        }
    }
}

/// A markdown response for agents, naming the HTML page as canonical.
pub fn markdown(body: String, canonical: &str, robots: Option<&str>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/markdown; charset=utf-8"),
    );
    headers.insert(
        header::VARY,
        HeaderValue::from_static("Accept, Accept-Encoding"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("<{canonical}>; rel=\"canonical\"")) {
        headers.insert(header::LINK, v);
    }
    if let Some(r) = robots
        && let Ok(v) = HeaderValue::from_str(r)
    {
        headers.insert("x-robots-tag", v);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=60"),
    );
    (StatusCode::OK, headers, body).into_response()
}

/// True when the client asked for markdown in `Accept`.
pub fn wants_markdown(headers: &HeaderMap) -> bool {
    accept(headers, &["text/html", "text/markdown"]) == "text/markdown"
}

/// The one of `offers` the client prefers by `Accept` (RFC 9110, section 12.5.1). `offers[0]` is
/// the page's own type, HTML: it answers a missing or unreadable header, a wildcard (`*/*`,
/// `text/*`, `application/*`), and a header that accepts none of the offers. Any other offer is
/// chosen only when the header names it. Among the offers the header accepts, the highest `q`
/// wins, then the more specific range, then the range the client listed first. A range whose `q`
/// is not a number from 0 to 1 is ignored.
pub fn accept(headers: &HeaderMap, offers: &[&'static str]) -> &'static str {
    let Some(&own) = offers.first() else {
        return "text/html";
    };
    let Some(header) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return own;
    };
    // Each range as (media range, q), in the client's order.
    let ranges: Vec<(String, f32)> = header
        .split(',')
        .filter_map(|r| {
            let mut parts = r.split(';');
            let range = parts.next()?.trim().to_ascii_lowercase();
            if !range.contains('/') {
                return None;
            }
            let mut q = 1.0;
            for p in parts {
                if let Some((k, v)) = p.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    q = v
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|q| (0.0..=1.0).contains(q))?;
                }
            }
            Some((range, q))
        })
        .collect();
    // Each offer's (q, specificity, position) from the most specific range that matches it.
    let mut best: Option<(f32, u8, usize, &'static str)> = None;
    for (i, &offer) in offers.iter().enumerate() {
        let kind = offer.split('/').next().unwrap_or_default();
        let matched = ranges
            .iter()
            .enumerate()
            .filter_map(|(pos, (range, q))| {
                let specificity = if range == offer {
                    2
                } else if i > 0 {
                    return None;
                } else if range == "*/*" {
                    0
                } else if range.strip_suffix("/*") == Some(kind) {
                    1
                } else {
                    return None;
                };
                Some((specificity, pos, *q))
            })
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let Some((specificity, pos, q)) = matched else {
            continue;
        };
        if q <= 0.0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((bq, bs, bp, _)) => {
                q > bq || (q == bq && (specificity > bs || (specificity == bs && pos < bp)))
            }
        };
        if better {
            best = Some((q, specificity, pos, offer));
        }
    }
    best.map(|b| b.3).unwrap_or(own)
}

#[derive(Template)]
#[template(path = "error.html")]
pub struct ErrorPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub heading: String,
    pub message: String,
    pub next: Vec<(String, String)>,
}

/// An error a page handler returns; rendered as the error page.
pub enum PageError {
    NotFound {
        what: String,
        hint: String,
        /// Places the reader may have meant, shown first.
        links: Vec<(String, String)>,
    },
    BadRequest(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for PageError {
    fn from(e: sqlx::Error) -> Self {
        PageError::Db(e)
    }
}

impl PageError {
    pub fn not_found(what: impl Into<String>, hint: impl Into<String>) -> PageError {
        PageError::NotFound {
            what: what.into(),
            hint: hint.into(),
            links: vec![],
        }
    }

    /// A 404 that offers the pages the reader may have meant.
    pub fn not_found_near(
        what: impl Into<String>,
        hint: impl Into<String>,
        links: Vec<(String, String)>,
    ) -> PageError {
        PageError::NotFound {
            what: what.into(),
            hint: hint.into(),
            links,
        }
    }

    pub fn render(self, st: &AppState, path: &str) -> Response {
        let mut near: Vec<(String, String)> = vec![];
        let (status, heading, message) = match self {
            PageError::NotFound { what, hint, links } => {
                near = links;
                (StatusCode::NOT_FOUND, what, hint)
            }
            PageError::BadRequest(m) => (
                StatusCode::BAD_REQUEST,
                "The request could not be read".into(),
                m,
            ),
            PageError::Db(e) => {
                tracing::error!(error = %e, path, "database error");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "The registry database did not answer".into(),
                    "Try again in a minute. The status page says whether the database is up."
                        .into(),
                )
            }
        };
        let meta = Meta::new(st, path, &heading, &message).noindex();
        let page = ErrorPage {
            meta,
            chrome: Chrome::new(st, "", vec![]),
            heading,
            message,
            next: near
                .into_iter()
                .chain([
                    ("Search the registry".into(), "/search".into()),
                    ("Browse by field".into(), "/f".into()),
                    ("Status".into(), "/status".into()),
                ])
                .collect(),
        };
        html_status(&page, Some("noindex, follow"), status)
    }
}

/// The result type of page handlers: a response, or an error to render.
pub type PageResult = Result<Response, PageError>;

#[cfg(test)]
mod tests {
    use super::*;

    const OFFERS: &[&str] = &[
        "text/html",
        "text/markdown",
        "application/x-bibtex",
        "application/x-research-info-systems",
        "application/vnd.citationstyles.csl+json",
    ];

    fn pick(accept_header: Option<&str>) -> &'static str {
        let mut h = HeaderMap::new();
        if let Some(a) = accept_header {
            h.insert(header::ACCEPT, HeaderValue::from_str(a).expect("header"));
        }
        accept(&h, OFFERS)
    }

    #[test]
    fn accept_names_a_type_or_keeps_the_page() {
        for (a, want) in [
            (None, "text/html"),
            (Some(""), "text/html"),
            (Some("application/x-bibtex"), "application/x-bibtex"),
            (Some("Application/X-BibTeX"), "application/x-bibtex"),
            (
                Some("application/x-research-info-systems"),
                "application/x-research-info-systems",
            ),
            (
                Some("application/vnd.citationstyles.csl+json"),
                "application/vnd.citationstyles.csl+json",
            ),
            (Some("text/markdown"), "text/markdown"),
            // A browser.
            (
                Some(
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
                ),
                "text/html",
            ),
            // Wildcards and types QED does not serve keep the page.
            (Some("*/*"), "text/html"),
            (Some("application/*"), "text/html"),
            (Some("text/*"), "text/html"),
            (Some("application/json"), "text/html"),
            (Some("application/pdf, image/png"), "text/html"),
            (Some("nonsense"), "text/html"),
            // Quality decides, then the more specific range, then the client's order.
            (
                Some("text/html;q=0.5, application/x-bibtex"),
                "application/x-bibtex",
            ),
            (Some("application/x-bibtex;q=0.2, text/html"), "text/html"),
            (
                Some("application/x-bibtex, */*;q=0.1"),
                "application/x-bibtex",
            ),
            (Some("*/*, application/x-bibtex"), "application/x-bibtex"),
            (
                Some("application/x-bibtex, text/html"),
                "application/x-bibtex",
            ),
            (Some("text/html, application/x-bibtex"), "text/html"),
            (Some("text/markdown, text/html, */*"), "text/markdown"),
            (
                Some("application/x-research-info-systems;q=0.9, application/x-bibtex;q=0.8"),
                "application/x-research-info-systems",
            ),
            // q=0 refuses a type; a q QED cannot read ignores the range.
            (Some("application/x-bibtex;q=0"), "text/html"),
            (Some("application/x-bibtex;q=2"), "text/html"),
            (
                Some("application/x-bibtex;q=x, text/markdown"),
                "text/markdown",
            ),
            (
                Some("application/x-bibtex; charset=utf-8; q=0.7"),
                "application/x-bibtex",
            ),
        ] {
            assert_eq!(pick(a), want, "{a:?}");
        }
    }

    #[test]
    fn markdown_by_accept() {
        let mut h = HeaderMap::new();
        assert!(!wants_markdown(&h));
        h.insert(header::ACCEPT, HeaderValue::from_static("text/markdown"));
        assert!(wants_markdown(&h));
        h.insert(
            header::ACCEPT,
            HeaderValue::from_static("text/markdown;q=0.1, text/html"),
        );
        assert!(!wants_markdown(&h));
    }
}
