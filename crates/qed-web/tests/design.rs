//! The stylesheet keeps to the design system in design.md: one set of radii, and colours taken
//! from the tokens rather than repeated as values. A page that drifts from the others fails here.

const CSS: &str = include_str!("../../../web/static/site.css");

/// The stylesheet without its comments, which may quote values.
fn rules() -> String {
    let mut out = String::with_capacity(CSS.len());
    let mut rest = CSS;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = rest[i..].find("*/").map_or("", |j| &rest[i + j + 2..]);
    }
    out.push_str(rest);
    out
}

/// Each declaration of `property`, with the selector it belongs to.
fn declarations(css: &str, property: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut selector_start = 0;
    let mut depth_starts = Vec::new();
    for (i, c) in css.char_indices() {
        match c {
            '{' => {
                depth_starts.push(css[selector_start..i].trim().to_string());
                selector_start = i + 1;
            }
            '}' => {
                depth_starts.pop();
                selector_start = i + 1;
            }
            ';' => {
                let decl = &css[selector_start..i];
                if let Some((k, v)) = decl.split_once(':')
                    && k.trim() == property
                {
                    let sel = depth_starts.last().cloned().unwrap_or_default();
                    found.push((sel, v.trim().to_string()));
                }
                selector_start = i + 1;
            }
            _ => {}
        }
    }
    found
}

#[test]
fn radii_come_from_the_set() {
    // 0 for the square, 2 px for controls, 3 px for containers, 50 % for avatars and the grid.
    let allowed = ["0", "0px", "2px", "3px", "50%"];
    let css = rules().replace('}', ";}");
    let bad: Vec<_> = declarations(&css, "border-radius")
        .into_iter()
        .filter(|(_, v)| {
            !v.trim_end_matches("!important")
                .split_whitespace()
                .all(|part| allowed.contains(&part))
        })
        .collect();
    assert!(bad.is_empty(), "radii outside design.md's set: {bad:?}");
}

#[test]
fn token_colours_are_used_as_tokens() {
    // Each value is defined once, as a custom property, and used through var(--…).
    let tokens = [
        "#10100f", "#191917", "#151514", "#1e1e1c", "#f5f3ed", "#c6c4bd", "#a6a49c", "#343430",
        "#2a2a27", "#45443f", "#69675f", "#f3f0e8", "#201d18",
    ];
    let css = rules().to_ascii_lowercase();
    let mut bad = Vec::new();
    for decl in css.split([';', '{', '}']) {
        let decl = decl.trim();
        if decl.starts_with("--") {
            continue;
        }
        for t in tokens {
            let mut from = 0;
            while let Some(i) = decl[from..].find(t) {
                let end = from + i + t.len();
                // `#f5f3ed` must not match the start of a longer value such as `#f5f3edcc`.
                if !decl[end..].starts_with(|c: char| c.is_ascii_hexdigit()) {
                    bad.push(decl.to_string());
                }
                from = end;
            }
        }
    }
    assert!(
        bad.is_empty(),
        "colours repeated instead of using their token: {bad:?}"
    );
}

#[test]
fn the_tokens_are_defined() {
    let css = rules();
    for t in [
        "--light:",
        "--light-ink:",
        "--card:",
        "--card-line:",
        "--control-line:",
        "--control:",
        "--code-bg:",
    ] {
        assert!(css.contains(t), "missing token {t}");
    }
}
