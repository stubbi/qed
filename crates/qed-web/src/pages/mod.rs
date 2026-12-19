//! Server-rendered pages. Each page builds a view model from `qed_core::read` and renders an
//! Askama template from `web/templates`.

pub mod certificates;
pub mod discussion;
pub mod docs;
pub mod doi;
pub mod explore;
pub mod feed;
pub mod home;
pub mod keys;
pub mod learn;
pub mod press;
pub mod profile;
pub mod project;
pub mod run;
pub mod search;
pub mod settings;
pub mod theorem;
pub mod toolchains;

use askama::Template;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use qed_core::read::kernels::{self, KernelResult};

use crate::state::AppState;
use crate::util::{self, esc};

/// The longest title search results show in full, in characters.
pub const TITLE_MAX: usize = 60;
/// The longest description search results show in full, in characters.
pub const DESCRIPTION_MAX: usize = 160;

/// A page's `<title>`: `{thing} · {context} · QED`. The thing is never shortened. When the title
/// would pass [`TITLE_MAX`], a context that is a path (`leanprover-community/batteries`) gives
/// its last part (`batteries`), and when that does not fit either the context is left out.
pub fn page_title(thing: &str, context: Option<&str>) -> String {
    if thing == "QED" {
        return thing.to_string();
    }
    let fits = |c: &str| format!("{thing} · {c} · QED").chars().count() <= TITLE_MAX;
    let context = context.filter(|c| !c.is_empty() && *c != "QED");
    // Only a path such as `owner/repo` is shortened; a free-text name such as "Analysis I/II" is not.
    let short = context
        .filter(|c| !c.contains(char::is_whitespace))
        .and_then(|c| c.rsplit('/').next())
        .filter(|c| !c.is_empty());
    match (context, short) {
        (Some(c), _) if fits(c) => format!("{thing} · {c} · QED"),
        (_, Some(c)) if fits(c) => format!("{thing} · {c} · QED"),
        _ => format!("{thing} · QED"),
    }
}

/// A description within [`DESCRIPTION_MAX`] characters: unchanged when it fits, otherwise cut at a
/// word with an ellipsis, which counts too.
pub fn fit_description(description: &str) -> String {
    let d = util::clip(description, usize::MAX);
    if d.chars().count() <= DESCRIPTION_MAX {
        d
    } else {
        util::clip(&d, DESCRIPTION_MAX - 1)
    }
}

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
    /// Dublin Core `DC.identifier`: the record's DOI as a URL, once registered (ADR 0002).
    pub dc_identifier: Option<String>,
    /// Seconds after which a page without JavaScript reloads (runs in progress).
    org: serde_json::Value,
}

impl Meta {
    /// A page at `path` on the canonical origin. `title` is the page's own name; the site name is
    /// added after it (AGENTS.md, "Search and agents").
    pub fn new(st: &AppState, path: &str, title: &str, description: &str) -> Meta {
        let mut m = Meta {
            title: page_title(title, None),
            og_title: title.to_string(),
            description: fit_description(description),
            canonical: st.cfg.url(path),
            robots: None,
            og_type: "website",
            og_image: st.cfg.url("/og/site.png"),
            og_image_alt: "QED followed by the end-of-proof mark, with the lines: The proof registry. Verified Lean results.".into(),
            json_ld: "{}".into(),
            markdown: None,
            feed: None,
            dc_identifier: None,
            org: serde_json::json!({
                "@type": "Organization",
                "@id": st.cfg.url("/#org"),
                "name": "QED",
                "alternateName": ["QED Lean registry", "qedsquare"],
                "description": "The registry of Lean-verified proofs.",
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
    /// Name the place the thing lives in the title: `{thing} · {context} · QED`, or `{thing} · QED`
    /// when the context would make the title longer than [`TITLE_MAX`].
    pub fn in_context(mut self, context: &str) -> Meta {
        self.title = page_title(&self.og_title, Some(context));
        self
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
    pub repo_url: String,
    /// The compact search field in the header. Pages with a search field of their own turn it off.
    pub header_search: bool,
}

impl Chrome {
    pub fn new(st: &AppState, nav: &'static str) -> Chrome {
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
            repo_url: st.cfg.repo_url.clone(),
            header_search: true,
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

/// A repository as result cards name it, after its owner: the rest of a GitHub address
/// (`mathlib4`), or the project's own name for a repository elsewhere.
pub fn repository(name: &str, repo_url: Option<&str>) -> String {
    let short = repo_url.and_then(|u| {
        let owner = qed_core::read::owners::github_owner(u)?;
        let (_, rest) = u.split_once(&format!("github.com/{owner}/"))?;
        Some(
            rest.trim_end_matches('/')
                .trim_end_matches(".git")
                .to_string(),
        )
    });
    short.unwrap_or_else(|| name.to_string())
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
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|a| {
            let a = a.to_ascii_lowercase();
            a.contains("text/markdown") && !a.starts_with("text/html")
        })
        .unwrap_or(false)
}

#[derive(Template)]
#[template(path = "error.html")]
pub struct ErrorPage {
    pub meta: Meta,
    pub chrome: Chrome,
    /// The status code, as the page's label shows it: `404`.
    pub status: u16,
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
    /// The address names more than one page: a 300 that lists them.
    Ambiguous {
        what: String,
        hint: String,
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
            PageError::Ambiguous { what, hint, links } => {
                near = links;
                (StatusCode::MULTIPLE_CHOICES, what, hint)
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
                    "Try again in a minute.".into(),
                )
            }
        };
        let meta = Meta::new(st, path, &heading, &message).noindex();
        let page = ErrorPage {
            meta,
            chrome: Chrome::new(st, ""),
            status: status.as_u16(),
            heading,
            message,
            next: near
                .into_iter()
                .chain([("Search the registry".into(), "/explore".into())])
                .collect(),
        };
        html_status(&page, Some("noindex, follow"), status)
    }
}

/// The result type of page handlers: a response, or an error to render.
pub type PageResult = Result<Response, PageError>;

#[cfg(test)]
mod title_tests {
    use super::{TITLE_MAX, page_title};

    #[test]
    fn titles_end_with_the_site_name_once() {
        assert_eq!(page_title("QED", None), "QED");
        assert_eq!(page_title("Press kit", None), "Press kit · QED");
        assert_eq!(page_title("Press kit", Some("QED")), "Press kit · QED");
        assert_eq!(
            page_title("Nat.Prime.two_le", Some("Mathlib")),
            "Nat.Prime.two_le · Mathlib · QED"
        );
    }

    #[test]
    fn the_context_goes_first_and_the_name_is_never_cut() {
        let long = "String.Pos.Raw.extract.go₁_add_right_cancel_of_something_long";
        assert_eq!(
            page_title(long, Some("leanprover-community/batteries")),
            format!("{long} · QED")
        );
        let t = page_title("Array.back_scanl", Some("leanprover-community/batteries"));
        assert!(t.chars().count() <= TITLE_MAX, "{t}");
    }

    #[test]
    fn a_path_that_does_not_fit_gives_its_last_part() {
        assert_eq!(
            page_title(
                "BitVec.toNat_ofFnLEAux",
                Some("leanprover-community/batteries")
            ),
            "BitVec.toNat_ofFnLEAux · batteries · QED"
        );
        assert_eq!(
            page_title("Nat.add_comm", Some("leanprover-community/batteries")),
            "Nat.add_comm · leanprover-community/batteries · QED"
        );
        let long = "BitVec.toNat_ofFnLEAux_of_something_long";
        assert_eq!(
            page_title(long, Some("an-owner-with-a-long-name/")),
            format!("{long} · QED")
        );
        assert_eq!(
            page_title(long, Some("Analysis I/II of a long course")),
            format!("{long} · QED")
        );
        assert_eq!(
            page_title(long, Some("owner/a-repository-name-that-is-long")),
            format!("{long} · QED")
        );
    }
}
