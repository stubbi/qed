//! Open Graph images and app icons: SVG drawn here, rendered to PNG with resvg, kept in memory.
//! One shape carries them all: the end-of-proof mark.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use resvg::{tiny_skia, usvg};

use crate::state::Shared;
use crate::util::{self, esc};

// The document shell's palette (design.md): warm white ink on charcoal.
const INK: &str = "#f5f3ed";
const PAPER: &str = "#10100f";
const GREY: &str = "#a6a49c";
const LINE: &str = "#6f6d66";
const BAD: &str = "#f1b5a9";
const WARN: &str = "#e6c18e";

/// Rendered PNGs by key, at most 2,000 of them.
#[derive(Default)]
pub struct OgCache {
    images: Mutex<HashMap<String, Arc<Vec<u8>>>>,
}

impl OgCache {
    fn get_or(&self, key: &str, make: impl FnOnce() -> Option<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
        if let Ok(m) = self.images.lock()
            && let Some(v) = m.get(key)
        {
            return Some(v.clone());
        }
        let png = Arc::new(make()?);
        if let Ok(mut m) = self.images.lock() {
            if m.len() > 2000 {
                m.clear();
            }
            m.insert(key.to_string(), png.clone());
        }
        Some(png)
    }
}

fn fonts() -> Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_font_data(include_bytes!("../og-fonts/stix-600.ttf").to_vec());
        db.load_font_data(include_bytes!("../og-fonts/plex-400.ttf").to_vec());
        db.load_font_data(include_bytes!("../og-fonts/plex-600.ttf").to_vec());
        db.load_font_data(include_bytes!("../og-fonts/mono-400.ttf").to_vec());
        Arc::new(db)
    })
    .clone()
}

/// Render an SVG document to PNG.
pub fn render(svg: &str, w: u32, h: u32) -> Option<Vec<u8>> {
    let opt = usvg::Options {
        fontdb: fonts(),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(svg, &opt).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    let size = tree.size();
    let t = tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    resvg::render(&tree, t, &mut pixmap.as_mut());
    pixmap.encode_png().ok()
}

fn wordmark(x: f32, y: f32, size: f32) -> String {
    // The selected STIX wordmark has a 5px gap and an 11px square at 28px.
    let square = size * 11.0 / 28.0;
    let gap = size * 5.0 / 28.0;
    format!(
        r#"<text x="{x}" y="{y}" font-family="STIX Two Text" font-weight="600" font-size="{size}" fill="{INK}">QED</text><rect x="{rx}" y="{ry}" width="{square}" height="{square}" fill="{INK}"/>"#,
        rx = x + size * 2.144 + gap,
        ry = y - square
    )
}

/// One mark per kernel with its name under it, six or more across the card. An advisory kernel's
/// mark is short, at full colour: it is shown and does not decide.
fn strip(x: f32, y: f32, verdicts: &[(String, &'static str, bool)]) -> String {
    let mut s = String::new();
    let gap = (1040.0 / verdicts.len().max(6) as f32).min(158.0);
    for (i, (name, class, counts)) in verdicts.iter().enumerate() {
        let cx = x + i as f32 * gap;
        let h = if *counts { 52.0 } else { 30.0 };
        let top = y + 52.0 - h;
        let (fill, stroke, extra) = match *class {
            "acc" => (INK, INK, String::new()),
            "rej" => (
                "none",
                BAD,
                format!(
                    r#"<line x1="{a}" y1="{b}" x2="{c}" y2="{d}" stroke="{BAD}" stroke-width="4"/>"#,
                    a = cx + 3.0,
                    b = top + h - 3.0,
                    c = cx + 33.0,
                    d = top + 3.0
                ),
            ),
            "nov" => (
                "none",
                WARN,
                format!(
                    r#"<line x1="{a}" y1="{b}" x2="{c}" y2="{b}" stroke="{WARN}" stroke-width="4"/>"#,
                    a = cx + 3.0,
                    b = top + h / 2.0,
                    c = cx + 33.0
                ),
            ),
            "dec" => (
                "none",
                GREY,
                format!(
                    r#"<polygon points="{a},{b} {c},{b} {c},{d}" fill="{GREY}"/>"#,
                    a = cx,
                    b = top + h,
                    c = cx + 36.0,
                    d = top
                ),
            ),
            _ => ("none", LINE, String::new()),
        };
        s.push_str(&format!(r#"<rect x="{cx}" y="{top}" width="36" height="{h}" fill="{fill}" stroke="{stroke}" stroke-width="4"/>{extra}"#));
        s.push_str(&format!(r#"<text x="{cx}" y="{ty}" font-family="IBM Plex Sans" font-size="20" fill="{GREY}">{}</text>"#, esc(name), ty = y + 84.0));
    }
    s
}

/// Break a Lean name into lines of at most `max` characters, at dots where possible.
pub fn name_lines(name: &str, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for part in name.split_inclusive('.') {
        if cur.chars().count() + part.chars().count() > max && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if part.chars().count() > max {
            let chars: Vec<char> = part.chars().collect();
            for c in chars.chunks(max) {
                if !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                }
                cur = c.iter().collect();
            }
        } else {
            cur.push_str(part);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn frame(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630"><rect width="1200" height="630" fill="{PAPER}"/>{body}</svg>"#
    )
}

/// The site's default card.
pub fn site_svg() -> String {
    frame(&format!(
        r#"{wm}<text x="80" y="315" font-family="IBM Plex Sans" font-weight="600" font-size="76" fill="{INK}">The proof registry</text><text x="80" y="385" font-family="IBM Plex Sans" font-size="30" fill="{GREY}">Verified Lean results</text>"#,
        wm = wordmark(80.0, 150.0, 76.0),
    ))
}

/// A theorem's card.
pub fn theorem_svg(
    name: &str,
    project: &str,
    date: &str,
    statement: &str,
    marks: &[(String, &'static str, bool)],
    conditional: bool,
    disproof: bool,
) -> String {
    let heading = crate::render::record_title(name, disproof.then_some("disproof"));
    let name = heading.as_str();
    let mut lines = name_lines(name, 30);
    let mut size = 50.0;
    if lines.len() > 3 {
        lines = name_lines(name, 44);
        size = 34.0;
    }
    lines.truncate(4);
    let mut y = 232.0;
    let mut name_svg = String::new();
    for l in &lines {
        name_svg.push_str(&format!(r#"<text x="80" y="{y}" font-family="JetBrains Mono" font-size="{size}" fill="{INK}">{}</text>"#, esc(l)));
        y += size * 1.22;
    }
    let st_line = util::clip(statement, 64);
    let status = if disproof {
        "Disproof verified by QED"
    } else if conditional {
        "Verified, conditional"
    } else {
        "Verified by QED"
    };
    frame(&format!(
        r#"{wm}<text x="80" y="150" font-family="IBM Plex Sans" font-weight="600" font-size="24" fill="{GREY}">{proj}</text>{name_svg}<text x="80" y="{sy}" font-family="JetBrains Mono" font-size="24" fill="{GREY}">{st}</text>{strip}<text x="80" y="600" font-family="IBM Plex Sans" font-weight="600" font-size="26" fill="{INK}">{status} on {date}</text><text x="1120" y="600" text-anchor="end" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">qedsquare.com</text>"#,
        wm = wordmark(80.0, 92.0, 48.0),
        proj = esc(project),
        sy = y + 8.0,
        st = esc(&st_line),
        strip = strip(80.0, 440.0, marks),
        date = esc(date),
    ))
}

/// Break prose into lines of at most `max` characters, at spaces.
fn words(text: &str, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for w in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + w.chars().count() <= max => {
                l.push(' ');
                l.push_str(w);
            }
            _ => lines.push(w.to_string()),
        }
    }
    lines
}

/// An episode's card: the course, the episode's number and title, and what it teaches.
pub fn episode_svg(course: &str, code: &str, title: &str, outcome: &str) -> String {
    let mut lines = words(title, 26);
    let size = if lines.len() > 2 { 52.0 } else { 64.0 };
    if lines.len() > 2 {
        lines = words(title, 34);
    }
    lines.truncate(3);
    let mut y = 250.0;
    let mut t = String::new();
    for l in &lines {
        t.push_str(&format!(r#"<text x="80" y="{y}" font-family="IBM Plex Sans" font-weight="600" font-size="{size}" fill="{INK}">{}</text>"#, esc(l)));
        y += size * 1.15;
    }
    let mut o = String::new();
    for (i, l) in words(outcome, 58).iter().take(2).enumerate() {
        o.push_str(&format!(r#"<text x="80" y="{oy}" font-family="IBM Plex Sans" font-size="30" fill="{GREY}">{}</text>"#, esc(l), oy = y + 20.0 + i as f32 * 40.0));
    }
    frame(&format!(
        r#"{wm}<text x="80" y="150" font-family="IBM Plex Sans" font-weight="600" font-size="24" fill="{GREY}" letter-spacing="2">{c} · EPISODE {code}</text>{t}{o}<text x="80" y="600" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">Free video course with exercises QED checks</text><text x="1120" y="600" text-anchor="end" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">qedsquare.com/learn</text>"#,
        wm = wordmark(80.0, 92.0, 48.0),
        c = esc(&course.to_uppercase()),
        code = esc(code),
    ))
}

/// An episode's video poster on its page: the mark, the course and episode line, and the
/// address. The page's h1 above the video names the episode, so the poster does not repeat the
/// title, and nothing sits where the centred play button is. The social card is `episode_svg`.
pub fn poster_svg(course: &str, code: &str) -> String {
    frame(&format!(
        r#"{wm}<text x="80" y="150" font-family="IBM Plex Sans" font-weight="600" font-size="24" fill="{GREY}" letter-spacing="2">{c} · EPISODE {code}</text><text x="80" y="600" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">qedsquare.com/learn</text>"#,
        wm = wordmark(80.0, 92.0, 48.0),
        c = esc(&course.to_uppercase()),
        code = esc(code),
    ))
}

/// What a certificate's card shows.
pub struct CertCard<'a> {
    pub holder: &'a str,
    pub course: &'a str,
    pub scope: &'a str,
    /// Such as `41 of 41`.
    pub solved: &'a str,
    pub lean: &'a str,
    pub issued: &'a str,
    pub id: &'a str,
    pub revoked: bool,
}

/// A certificate's card, laid out like the certificate itself.
pub fn certificate_svg(card: &CertCard<'_>) -> String {
    let CertCard {
        holder,
        course,
        scope,
        solved,
        lean,
        issued,
        id,
        revoked,
    } = *card;
    let size = match holder.chars().count() {
        0..=22 => 84.0,
        23..=32 => 62.0,
        _ => 46.0,
    };
    let holder = util::clip(holder, 48);
    let cell = |x: f32, label: &str, value: &str| {
        format!(
            r#"<text x="{x}" y="532" font-family="IBM Plex Sans" font-weight="600" font-size="17" fill="{GREY}" letter-spacing="2">{}</text><text x="{x}" y="568" font-family="IBM Plex Sans" font-weight="600" font-size="26" fill="{INK}">{}</text>"#,
            esc(label),
            esc(value)
        )
    };
    let course_w = course.chars().count() as f32 * 21.0;
    frame(&format!(
        r#"{wm}<text x="1120" y="88" text-anchor="end" font-family="IBM Plex Sans" font-weight="600" font-size="17" fill="{GREY}" letter-spacing="2">CERTIFICATE</text><text x="1120" y="120" text-anchor="end" font-family="JetBrains Mono" font-size="24" fill="{INK}">{id}</text><rect x="80" y="152" width="1040" height="1.5" fill="{LINE}"/><text x="80" y="{hy}" font-family="STIX Two Text" font-size="{size}" fill="{INK}">{h}</text><text x="80" y="372" font-family="STIX Two Text" font-size="44" fill="{INK}">{c}</text><rect x="{sx}" y="355" width="16" height="16" fill="{INK}"/><text x="80" y="416" font-family="IBM Plex Sans" font-size="24" fill="{GREY}">{scope}</text><rect x="80" y="490" width="1040" height="1.5" fill="{LINE}"/>{a}{b}{d}{e}"#,
        wm = wordmark(80.0, 104.0, 44.0),
        id = esc(id),
        hy = 280.0,
        h = esc(&holder),
        c = esc(course),
        sx = 80.0 + course_w.min(980.0) + 14.0,
        scope = esc(scope),
        a = cell(80.0, "TASKS SOLVED", solved),
        b = cell(340.0, "CHECKED WITH", lean),
        d = cell(600.0, "ISSUED", issued),
        e = cell(860.0, "CHECK IT AT", "qedsquare.com"),
    ))
    .replace(
        "</svg>",
        &if revoked {
            format!(
                r#"<text x="1120" y="232" text-anchor="end" font-family="IBM Plex Sans" font-weight="600" font-size="30" fill="{BAD}" letter-spacing="3">REVOKED</text></svg>"#
            )
        } else {
            "</svg>".to_string()
        },
    )
}

/// A PNG of `svg` from the cache, rendered once per key.
pub fn cached_png(st: &crate::state::AppState, key: &str, svg: &str, max_age: u32) -> Response {
    match st.og.get_or(key, || render(svg, 1200, 630)) {
        Some(b) => png(b, max_age),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "could not render").into_response(),
    }
}

/// `/og/learn/{episode}.png`, and the video's poster at `/og/learn/{episode}-poster.png`
pub async fn episode(State(st): State<Shared>, Path(file): Path<String>) -> Response {
    let code = file.strip_suffix(".png").unwrap_or(&file);
    let (code, poster) = match code.strip_suffix("-poster") {
        Some(c) => (c, true),
        None => (code, false),
    };
    let Some(e) = st.course.episode(code) else {
        return site(State(st)).await;
    };
    if poster {
        let svg = poster_svg(&st.course.title, &e.code);
        return cached_png(&st, &format!("learn-poster-plain:{}", e.code), &svg, 86400);
    }
    let svg = episode_svg(&st.course.title, &e.code, &e.title, &e.outcome);
    cached_png(&st, &format!("learn:{}:{}", e.code, e.title), &svg, 86400)
}

/// The app icon uses the same compact artwork as the SVG favicon.
pub fn icon_svg() -> String {
    include_str!("../../../web/static/favicon.svg").to_owned()
}

fn png(bytes: Arc<Vec<u8>>, max_age: u32) -> Response {
    let mut r = (StatusCode::OK, bytes.as_ref().clone()).into_response();
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    if let Ok(v) = HeaderValue::from_str(&format!("public, max-age={max_age}")) {
        r.headers_mut().insert(header::CACHE_CONTROL, v);
    }
    r
}

pub async fn site(State(st): State<Shared>) -> Response {
    match st.og.get_or("site", || render(&site_svg(), 1200, 630)) {
        Some(b) => png(b, 86400),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "could not render").into_response(),
    }
}

/// `/og/t/{project}/{name}.png`, the old address of a theorem's picture.
pub async fn theorem(
    State(st): State<Shared>,
    Path((project, file)): Path<(String, String)>,
) -> Response {
    let name = file.strip_suffix(".png").unwrap_or(&file).to_string();
    let found = qed_core::read::theorems::detail(&st.db, &format!("{project}/{name}")).await;
    theorem_png(st, found.ok().flatten()).await
}

/// `/og/{address}/{name}.png`: the picture of the theorem at `/{address}/{name}`.
pub async fn theorem_at(State(st): State<Shared>, uri: Uri) -> Response {
    let path = uri.path().strip_prefix("/og").unwrap_or_default();
    let Some(page) = path.strip_suffix(".png") else {
        return (StatusCode::NOT_FOUND, "There is no such picture.").into_response();
    };
    let found = crate::pages::theorem::at_path(&st, page)
        .await
        .ok()
        .flatten();
    theorem_png(st, found).await
}

/// A listed theorem's picture; the site's for anything else.
async fn theorem_png(st: Shared, t: Option<qed_core::read::theorems::TheoremDetail>) -> Response {
    let Some(t) = t.filter(|t| qed_core::read::LISTED.contains(&t.status.as_str())) else {
        return site(State(st)).await;
    };
    let key = format!(
        "t:{}:{}",
        t.slug,
        t.last_verified_at.map(|d| d.timestamp()).unwrap_or(0)
    );
    let marks: Vec<(String, &'static str, bool)> =
        crate::pages::marks(t.kernels.as_ref().unwrap_or(&serde_json::Value::Null))
            .into_iter()
            .map(|m| (m.name, m.class, m.counts))
            .collect();
    let (owner, repo) = (
        qed_core::read::owners::of(t.project_repo_url.as_deref()),
        crate::pages::repository(&t.project_name, t.project_repo_url.as_deref()).0,
    );
    let place = match owner {
        Some((login, _)) => format!("{login} / {repo}"),
        None => repo,
    };
    let svg = theorem_svg(
        &t.name,
        &place,
        &util::day_opt(&t.last_verified_at),
        t.type_text.as_deref().unwrap_or(""),
        &marks,
        t.status == "conditional",
        qed_core::read::is_disproof(t.polarity.as_deref()),
    );
    match st.og.get_or(&key, || render(&svg, 1200, 630)) {
        Some(b) => png(b, 86400),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "could not render").into_response(),
    }
}

/// `/icon-{size}.png`
pub async fn icon(State(st): State<Shared>, Path(file): Path<String>) -> Response {
    let size: u32 = match file
        .strip_prefix("icon-")
        .and_then(|f| f.strip_suffix(".png"))
        .and_then(|s| s.parse().ok())
    {
        Some(s @ (32 | 180 | 192 | 512)) => s,
        _ => return (StatusCode::NOT_FOUND, "no such icon").into_response(),
    };
    match st
        .og
        .get_or(&format!("icon:{size}"), || render(&icon_svg(), size, size))
    {
        Some(b) => png(b, 604800),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "could not render").into_response(),
    }
}

/// `/favicon.ico`: an ICO file holding one 32 px PNG.
pub async fn favicon_ico(State(st): State<Shared>) -> Response {
    let Some(p) = st.og.get_or("icon:32", || render(&icon_svg(), 32, 32)) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "could not render").into_response();
    };
    let mut ico = vec![0u8, 0, 1, 0, 1, 0, 32, 32, 0, 0, 1, 0, 32, 0];
    ico.extend_from_slice(&(p.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(&p);
    (
        [
            (header::CONTENT_TYPE, "image/x-icon"),
            (header::CACHE_CONTROL, "public, max-age=604800"),
        ],
        ico,
    )
        .into_response()
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_disproof_card_says_so() {
        let marks = vec![
            ("Lean default".to_string(), "acc", true),
            ("nanoda".to_string(), "acc", false),
        ];
        let svg = theorem_svg(
            "QED.Statement.main",
            "corpus",
            "2 Dec 2026",
            "¬∀ (n : Nat), n = 0",
            &marks,
            false,
            true,
        );
        assert!(svg.contains("Disproof of QED.Statement.main") || svg.contains("Disproof of"));
        assert!(svg.contains("Disproof verified by QED"));
        assert!(!svg.contains(">Verified by QED"));
        assert!(
            svg.contains("width=\"36\" height=\"30\""),
            "advisory marks are short"
        );
        assert!(!svg.contains("opacity"), "and never faint");
    }

    use super::*;

    #[test]
    fn names_break_at_dots() {
        assert_eq!(name_lines("Nat.Prime.two_le", 30), vec!["Nat.Prime.two_le"]);
        let l = name_lines(
            "EuclideanGeometry.dist_sq_eq_dist_sq_add_dist_sq_iff_angle_eq_pi_div_two",
            30,
        );
        assert!(l.iter().all(|x| x.chars().count() <= 30));
        assert_eq!(
            l.concat(),
            "EuclideanGeometry.dist_sq_eq_dist_sq_add_dist_sq_iff_angle_eq_pi_div_two"
        );
    }

    #[test]
    fn course_cards_render() {
        let e = episode_svg(
            "Lean 4 from Scratch",
            "1.2",
            "Your first proof by induction",
            "Prove 0 + n = n by induction",
        );
        assert!(e.contains("EPISODE 1.2"));
        assert!(render(&e, 1200, 630).is_some());
        // The poster leaves the title to the page's h1; the social card keeps it.
        assert!(e.contains("Your first proof"));
        let p = poster_svg("Lean 4 from Scratch", "1.3");
        assert!(p.contains("EPISODE 1.3") && p.contains("qedsquare.com/learn"));
        assert!(!p.contains("Combine") && !p.contains("Prove"));
        assert!(render(&p, 1200, 630).is_some());
        let c = certificate_svg(&CertCard {
            holder: "Noor Haddad",
            course: "Lean 4 from Scratch",
            scope: "Modules 0 to 5",
            solved: "41 of 41",
            lean: "Lean 4.36.0",
            issued: "6 Dec 2026",
            id: "C7K3-M9P2",
            revoked: false,
        });
        assert!(c.contains("C7K3-M9P2") && c.contains("Noor Haddad"));
        assert!(!c.contains("REVOKED"));
        assert!(render(&c, 1200, 630).is_some());
    }

    #[test]
    fn renders_png() {
        let p = render(&site_svg(), 600, 315).expect("png");
        assert_eq!(&p[1..4], b"PNG");
    }
}
