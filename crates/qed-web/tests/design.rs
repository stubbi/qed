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

/// Every declaration, with the selector of the block it sits in.
fn declarations(css: &str) -> Vec<(String, String, String)> {
    let mut found = Vec::new();
    let mut from = 0;
    let mut selectors = Vec::new();
    for (i, c) in css.char_indices() {
        match c {
            '{' => {
                selectors.push(css[from..i].trim().to_string());
                from = i + 1;
            }
            '}' | ';' => {
                if let Some((k, v)) = css[from..i].split_once(':') {
                    let sel = selectors.last().cloned().unwrap_or_default();
                    found.push((sel, k.trim().to_string(), v.trim().to_string()));
                }
                if c == '}' {
                    selectors.pop();
                }
                from = i + 1;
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
    let bad: Vec<_> = declarations(&rules())
        .into_iter()
        .filter(|(_, k, _)| k.ends_with("radius"))
        .map(|(sel, _, v)| (sel, v))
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
    // Each value is defined as a custom property of a token block and used through var(--…).
    let tokens = [
        "#10100f",
        "#191917",
        "#151514",
        "#1e1e1c",
        "#f5f3ed",
        "#c6c4bd",
        "#a6a49c",
        "#343430",
        "#2a2a27",
        "#45443f",
        "#69675f",
        "#f3f0e8",
        "#201d18",
        "rgba(230,193,142,.3)",
    ];
    // The blocks that define tokens: the site, the document shell, the hero's scoped values.
    let blocks = [":root", ".qd", "#qed-home"];
    let mut bad = Vec::new();
    for (sel, k, v) in declarations(&rules().to_ascii_lowercase()) {
        if k.starts_with("--") && blocks.contains(&sel.as_str()) {
            continue;
        }
        let v = v.replace(' ', "");
        for t in tokens {
            let mut from = 0;
            while let Some(i) = v[from..].find(t) {
                let end = from + i + t.len();
                // `#f5f3ed` must not match the start of a longer value such as `#f5f3edcc`.
                if !v[end..].starts_with(|c: char| c.is_ascii_hexdigit()) {
                    bad.push(format!("{sel} {{ {k}: {v} }}"));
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
