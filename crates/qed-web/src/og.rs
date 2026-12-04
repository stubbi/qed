//! Open Graph images and app icons: SVG drawn here, rendered to PNG with resvg, kept in memory.
//! One shape carries them all: the end-of-proof mark.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use resvg::{tiny_skia, usvg};

use crate::state::Shared;
use crate::util::{self, esc};

const INK: &str = "#141920";
const PAPER: &str = "#f3f4ef";
const GREY: &str = "#5c6470";
const LINE: &str = "#8a929c";
const BAD: &str = "#b0241d";
const WARN: &str = "#8a5700";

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
    let w = size * 0.42;
    let h = size * 0.6;
    format!(
        r#"<text x="{x}" y="{y}" font-family="STIX Two Text" font-weight="600" font-size="{size}" fill="{INK}">QED</text><rect x="{rx}" y="{ry}" width="{w}" height="{h}" fill="{INK}"/>"#,
        rx = x + size * 2.02,
        ry = y - h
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
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630"><rect width="1200" height="630" fill="{PAPER}"/><rect x="0" y="0" width="1200" height="10" fill="{INK}"/>{body}</svg>"#
    )
}

/// The site's default card.
pub fn site_svg() -> String {
    let all: Vec<(String, &'static str, bool)> = qed_core::read::kernels::KERNELS
        .iter()
        .map(|(n, _)| (n.to_string(), "acc", true))
        .collect();
    frame(&format!(
        r#"{wm}<text x="80" y="300" font-family="STIX Two Text" font-weight="600" font-size="62" fill="{INK}">Lean decides what is proved.</text><text x="80" y="378" font-family="STIX Two Text" font-weight="600" font-size="62" fill="{INK}">QED keeps the evidence.</text>{st}<text x="80" y="590" font-family="IBM Plex Sans" font-size="24" fill="{GREY}">Lean theorems verified by QED, each replayed through independent kernels</text>"#,
        wm = wordmark(80.0, 150.0, 76.0),
        st = strip(80.0, 430.0, &all)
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
        r#"{wm}<text x="80" y="150" font-family="IBM Plex Sans" font-weight="600" font-size="24" fill="{GREY}" letter-spacing="2">THEOREM IN {proj}</text>{name_svg}<text x="80" y="{sy}" font-family="JetBrains Mono" font-size="24" fill="{GREY}">{st}</text>{strip}<text x="80" y="600" font-family="IBM Plex Sans" font-weight="600" font-size="26" fill="{INK}">{status} on {date}</text><text x="1120" y="600" text-anchor="end" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">qed.so</text>"#,
        wm = wordmark(80.0, 92.0, 48.0),
        proj = esc(&project.to_uppercase()),
        sy = y + 8.0,
        st = esc(&st_line),
        strip = strip(80.0, 440.0, marks),
        date = esc(date),
    ))
}

/// A project's card.
pub fn project_svg(name: &str, count: &str, commit: &str) -> String {
    frame(&format!(
        r#"{wm}<text x="80" y="290" font-family="STIX Two Text" font-weight="600" font-size="80" fill="{INK}">{n}</text><text x="80" y="370" font-family="IBM Plex Sans" font-size="34" fill="{INK}">{c} verified theorems</text><text x="80" y="420" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">{commit}</text><text x="80" y="600" font-family="IBM Plex Sans" font-size="26" fill="{GREY}">Each replayed through independent kernels by QED · qed.so</text>"#,
        wm = wordmark(80.0, 130.0, 60.0),
        n = esc(name),
        c = esc(count),
        commit = esc(commit),
    ))
}

/// The app icon: the mark on paper.
pub fn icon_svg() -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512"><rect width="512" height="512" rx="96" fill="{PAPER}"/><rect x="176" y="112" width="160" height="288" fill="{INK}"/></svg>"#
    )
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

pub async fn theorem(
    State(st): State<Shared>,
    Path((project, file)): Path<(String, String)>,
) -> Response {
    let name = file.strip_suffix(".png").unwrap_or(&file).to_string();
    let Ok(Some(t)) = qed_core::read::theorems::detail(&st.db, &format!("{project}/{name}")).await
    else {
        return site(State(st)).await;
    };
    if !qed_core::read::LISTED.contains(&t.status.as_str()) {
        return site(State(st)).await;
    }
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
    let svg = theorem_svg(
        &t.name,
        &t.project_name,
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

pub async fn project(State(st): State<Shared>, Path(file): Path<String>) -> Response {
    let slug = file.strip_suffix(".png").unwrap_or(&file).to_string();
    let Ok(Some(p)) = qed_core::read::registry::project(&st.db, &slug).await else {
        return site(State(st)).await;
    };
    let key = format!(
        "p:{}:{}:{}",
        p.slug,
        p.theorems,
        p.last_verified_at.map(|d| d.timestamp()).unwrap_or(0)
    );
    let commit = p
        .latest_commit
        .as_deref()
        .map(|c| format!("Latest build at commit {}", util::short(c, 12)))
        .unwrap_or_default();
    let svg = project_svg(&p.name, &util::n(p.theorems), &commit);
    match st.og.get_or(&key, || render(&svg, 1200, 630)) {
        Some(b) => png(b, 3600),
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
    fn renders_png() {
        let p = render(&site_svg(), 600, 315).expect("png");
        assert_eq!(&p[1..4], b"PNG");
    }
}
