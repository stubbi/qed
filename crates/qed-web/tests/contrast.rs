//! The kernel marks keep the 3:1 contrast WCAG 2.2 asks of graphics (1.4.11) against the page, in
//! the light and the dark theme, advisory marks included (UX2-3). The colours are read from the
//! stylesheet the site serves.

const CSS: &str = include_str!("../../../web/static/site.css");

/// The custom properties of the block that starts at `from`.
fn tokens(from: &str) -> Vec<(String, String)> {
    let start = CSS.find(from).expect("the block") + from.len();
    let block = &CSS[start..start + CSS[start..].find('}').expect("its end")];
    block
        .split(';')
        .filter_map(|d| {
            let (k, v) = d.split_once(':')?;
            let k = k.trim();
            k.starts_with("--")
                .then(|| (k.to_string(), v.trim().to_string()))
        })
        .collect()
}

fn get<'a>(t: &'a [(String, String)], k: &str) -> &'a str {
    &t.iter().find(|(n, _)| n == k).expect(k).1
}

fn luminance(hex: &str) -> f64 {
    let h = hex.trim_start_matches('#');
    let c = |i: usize| {
        let v = u8::from_str_radix(&h[i..i + 2], 16).expect("hex") as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * c(0) + 0.7152 * c(2) + 0.0722 * c(4)
}

fn contrast(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[test]
fn kernel_marks_keep_three_to_one_in_both_themes() {
    let light = tokens(":root {");
    let dark = tokens("@media (prefers-color-scheme: dark) {\n  :root {");
    for (theme, t) in [("light", &light), ("dark", &dark)] {
        let paper = get(t, "--paper");
        // acc: --ink; nr and dec: --ink-3; rej: --bad; nov: --warn.
        for token in ["--ink", "--ink-3", "--bad", "--warn"] {
            let c = contrast(get(t, token), paper);
            assert!(c >= 3.0, "{theme} {token} on --paper: {c:.2}");
        }
    }
    // Advisory marks are drawn at those colours: no rule may fade a mark.
    for rule in CSS.split('}') {
        let (selector, body) = rule.split_once('{').unwrap_or(("", ""));
        if selector.contains(".k") && !selector.contains("@media") {
            assert!(
                !body.contains("opacity") && !body.contains("filter"),
                "{selector} fades a kernel mark: {body}"
            );
        }
    }
    assert!(
        CSS.contains(".strip .k.adv { height: 7px;"),
        "advisory marks are short"
    );
}
