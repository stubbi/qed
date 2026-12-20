//! HTML fragments built in Rust: Lean statements with links, docstrings, logs with line numbers
//! and ANSI colours, citations and badges.

use std::collections::HashMap;

use crate::util::esc;

/// The Lean text of a theorem as QED shows it: `theorem Name binders : type`.
pub fn lean_statement(kind: &str, name: &str, type_text: &str) -> String {
    let t = type_text.trim();
    let kw = match kind {
        "theorem" | "lemma" | "" => "theorem",
        k => k,
    };
    let starts_binder = t.starts_with('(')
        || t.starts_with('{')
        || t.starts_with('[')
        || t.starts_with('⦃')
        || t.starts_with(':');
    if let Some(rest) = t.strip_prefix(".{") {
        // Universe parameters attach to the name: `theorem foo.{u_1} {α : Type u_1} …`.
        format!("{kw} {name}.{{{rest}")
    } else if starts_binder {
        format!("{kw} {name} {t}")
    } else {
        format!("{kw} {name} : {t}")
    }
}

/// The heading of a theorem record. A disproof is never shown under the bare name of the statement
/// it refutes: it is "Disproof of <name>".
pub fn record_title(name: &str, polarity: Option<&str>) -> String {
    if qed_core::read::is_disproof(polarity) {
        format!("Disproof of {name}")
    } else {
        name.to_string()
    }
}

/// A record's status in words, as the rail and the badge say it: "Verified", "Verified,
/// conditional", "Disproof verified", or the status of a record QED does not list.
pub fn status_words(status: &str, polarity: Option<&str>) -> String {
    let disproof = qed_core::read::is_disproof(polarity);
    match status {
        "verified" if disproof => "Disproof verified".into(),
        "conditional" if disproof => "Disproof verified, conditional".into(),
        "verified" => "Verified".into(),
        "conditional" => "Verified, conditional".into(),
        other => format!("Not listed: {}", other.replace('_', " ")),
    }
}

/// One sentence that says what QED verified about a record and when, for a reader or an agent to
/// repeat. A disproof is never reported as a proof of the statement it refutes.
pub fn record_summary(
    name: &str,
    status: &str,
    polarity: Option<&str>,
    day: &str,
    nonstandard_axioms: &[String],
) -> String {
    let what = if qed_core::read::is_disproof(polarity) {
        format!("a disproof of {name}")
    } else {
        name.to_string()
    };
    match status {
        "verified" | "conditional" => {
            let mut s = format!("QED verified {what} on {day}");
            if !nonstandard_axioms.is_empty() {
                s.push_str(&format!(
                    ", conditional on {}",
                    nonstandard_axioms.join(", ")
                ));
            }
            if qed_core::read::is_disproof(polarity) {
                s.push_str(&format!(
                    ". Its statement is the negation of {name}'s statement"
                ));
            }
            s.push('.');
            s
        }
        other => format!(
            "QED does not list {what}: its status is {}.",
            other.replace('_', " ")
        ),
    }
}

/// The Lean statement of a theorem record. For a disproof it is the solution's theorem, under its
/// own name, stating the negation (`theorem QED.disproof : ¬…`): what Lean checked.
pub fn record_statement(
    kind: &str,
    name: &str,
    declaration_name: Option<&str>,
    type_text: &str,
    polarity: Option<&str>,
) -> String {
    if qed_core::read::is_disproof(polarity) {
        lean_statement("theorem", declaration_name.unwrap_or(name), type_text)
    } else {
        lean_statement(kind, name, type_text)
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '.' | '\'' | '!' | '?')
        || ('\u{2080}'..='\u{2089}').contains(&c)
}

/// Escape a Lean statement and link the constants that have pages. `links` maps full constant
/// names to paths; `uses` resolves short names (`Prime` after `open Nat`) to full names when
/// exactly one used constant ends with them.
pub fn link_statement(text: &str, links: &HashMap<String, String>, uses: &[String]) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut first_word = true;
    while i < chars.len() {
        let c = chars[i];
        if is_ident_char(c) && !c.is_ascii_digit() && c != '.' {
            let start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            let mut word: String = chars[start..i].iter().collect();
            let mut trailing = String::new();
            while word.ends_with('.') {
                word.pop();
                trailing.push('.');
            }
            if first_word
                && matches!(
                    word.as_str(),
                    "theorem" | "lemma" | "def" | "instance" | "axiom"
                )
            {
                out.push_str(&format!("<span class=\"kw\">{}</span>", esc(&word)));
            } else if let Some(path) = resolve(&word, links, uses) {
                out.push_str(&format!("<a href=\"{}\">{}</a>", esc(&path), esc(&word)));
            } else {
                out.push_str(&esc(&word));
            }
            out.push_str(&trailing);
            first_word = false;
        } else {
            out.push_str(&esc(&c.to_string()));
            i += 1;
        }
    }
    out
}

fn resolve(word: &str, links: &HashMap<String, String>, uses: &[String]) -> Option<String> {
    if let Some(p) = links.get(word) {
        return Some(p.clone());
    }
    let suffix = format!(".{word}");
    let candidates: Vec<&String> = uses.iter().filter(|u| u.ends_with(&suffix)).collect();
    if candidates.len() == 1 {
        return links.get(candidates[0]).cloned();
    }
    None
}

/// `text` in a Markdown code block for `lang`, fenced with one more backtick than its longest run,
/// so a statement that holds backticks cannot close the block early.
pub fn md_fence(lang: &str, text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{text}\n{fence}")
}

/// `name` as the text of a Markdown link: brackets and backslashes are escaped.
pub fn md_link_text(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A docstring as HTML: paragraphs, headings, lists, code blocks, inline code, bold and links.
/// Raw HTML and markup outside that are shown as text. Headings become bold lines, so that an
/// author's `#` never adds to the page's outline.
pub fn docstring(md: &str) -> String {
    let mut html = String::new();
    for para in md.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        if p.starts_with("```") {
            let body = p.trim_start_matches('`').trim_end_matches('`');
            let body = body.split_once('\n').map(|(_, b)| b).unwrap_or(body);
            html.push_str(&format!(
                "<pre class=\"lean\">{}</pre>",
                esc(body.trim_end())
            ));
            continue;
        }
        let (head, rest) = match p.split_once('\n') {
            Some((h, r)) => (h, r.trim()),
            None => (p, ""),
        };
        let (p, lines) = match heading(head) {
            Some(h) => {
                html.push_str(&format!("<p><strong>{}</strong></p>", inline(h)));
                if rest.is_empty() {
                    continue;
                }
                (rest, rest.lines().collect::<Vec<_>>())
            }
            None => (p, p.lines().collect()),
        };
        if lines.iter().all(|l| list_item(l).is_some()) {
            html.push_str("<ul>");
            for l in lines {
                html.push_str(&format!("<li>{}</li>", inline(list_item(l).unwrap_or(l))));
            }
            html.push_str("</ul>");
        } else {
            html.push_str(&format!("<p>{}</p>", inline(&p.replace('\n', " "))));
        }
    }
    html
}

/// The text of a Markdown heading line (`# A` to `###### A`).
fn heading(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let hashes = t.len() - t.trim_start_matches('#').len();
    (1..=6)
        .contains(&hashes)
        .then(|| t[hashes..].strip_prefix(' '))
        .flatten()
        .map(str::trim)
}

/// The text of a list item line (`* a`, `- a`).
fn list_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    t.strip_prefix("* ")
        .or_else(|| t.strip_prefix("- "))
        .map(str::trim)
}

fn inline(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('`')
            && let Some(end) = r.find('`')
        {
            out.push_str(&format!("<code>{}</code>", esc(&r[..end])));
            rest = &r[end + 1..];
            continue;
        }
        if let Some(r) = rest.strip_prefix("**")
            && let Some(end) = r.find("**")
        {
            out.push_str(&format!("<strong>{}</strong>", esc(&r[..end])));
            rest = &r[end + 2..];
            continue;
        }
        if let Some(r) = rest.strip_prefix('[')
            && let Some(close) = r.find("](")
            && let Some(end) = r[close + 2..].find(')')
        {
            let text = &r[..close];
            let url = &r[close + 2..close + 2 + end];
            if url.starts_with("https://") || url.starts_with("http://") {
                out.push_str(&format!(
                    "<a href=\"{}\" rel=\"nofollow\">{}</a>",
                    esc(url),
                    esc(text)
                ));
                rest = &r[close + 3 + end..];
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push_str(&esc(&c.to_string()));
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// A log as numbered lines with anchors `step-{n}-L{line}`, ANSI SGR colours turned into
/// classes, and every other control sequence dropped. The line links are out of the tab order
/// (`tabindex="-1"`): a log of thousands of lines would otherwise be thousands of tab stops.
pub fn log_lines(step: usize, text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        let no = i + 1;
        out.push_str(&format!(
            "<span class=\"ln\" id=\"step-{step}-L{no}\"><a href=\"#step-{step}-L{no}\" tabindex=\"-1\" aria-label=\"Line {no}\">{no}</a><span>{}</span></span>",
            ansi(line)
        ));
    }
    out
}

/// Turn ANSI SGR sequences into spans; drop other escapes.
pub fn ansi(line: &str) -> String {
    let mut out = String::new();
    let mut open = 0usize;
    let mut chars = line.chars().peekable();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            out.push_str(&esc(&text));
            text.clear();
            if chars.peek() == Some(&'[') {
                chars.next();
                let mut params = String::new();
                let mut fin = ' ';
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        fin = d;
                        break;
                    }
                    params.push(d);
                }
                if fin == 'm' {
                    for _ in 0..open {
                        out.push_str("</span>");
                    }
                    open = 0;
                    for p in params.split(';') {
                        let class = match p {
                            "1" => Some("a-bold"),
                            "2" | "90" => Some("a-dim"),
                            "31" | "91" => Some("a-red"),
                            "32" | "92" => Some("a-green"),
                            "33" | "93" => Some("a-yellow"),
                            "34" | "94" | "36" | "96" => Some("a-blue"),
                            _ => None,
                        };
                        if let Some(cl) = class {
                            out.push_str(&format!("<span class=\"{cl}\">"));
                            open += 1;
                        }
                    }
                }
            }
        } else if c == '\r' || (c.is_control() && c != '\t') {
            continue;
        } else {
            text.push(c);
        }
    }
    out.push_str(&esc(&text));
    for _ in 0..open {
        out.push_str("</span>");
    }
    out
}

/// Remove ANSI escapes, for downloads and search.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// Escape for BibTeX.
pub fn tex(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '#' | '$' | '%' | '&' | '_' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '^' => out.push_str("\\^{}"),
            '~' => out.push_str("\\~{}"),
            '\\' => out.push_str("\\textbackslash{}"),
            _ => out.push(c),
        }
    }
    out
}

/// The SVG badge for a theorem: the mark, `QED`, and the status.
pub fn badge_svg(status: &str, polarity: Option<&str>) -> String {
    let disproof = qed_core::read::is_disproof(polarity);
    let (label, colour) = match status {
        "verified" if disproof => ("disproved", "#141920"),
        "verified" => ("verified", "#141920"),
        "conditional" => ("conditional", "#8a5700"),
        _ => ("not verified", "#5c6470"),
    };
    let lw = 40.0_f64;
    let rw = 8.0 + label.len() as f64 * 6.6;
    let w = lw + rw;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0}" height="20" viewBox="0 0 {w:.0} 20" role="img" aria-label="QED: {label}"><title>QED: {label}</title><rect width="{lw:.0}" height="20" fill="#f3f4ef"/><rect x="{lw:.0}" width="{rw:.0}" height="20" fill="{colour}"/><rect x="0.5" y="0.5" width="{w1:.0}" height="19" fill="none" stroke="{colour}"/><text x="6" y="14.5" font-family="Georgia,'STIX Two Text',serif" font-weight="700" font-size="12.5" fill="#141920">QED</text><rect x="31" y="5" width="5.5" height="9" fill="#141920"/><text x="{tx:.0}" y="14" font-family="'IBM Plex Sans',Helvetica,Arial,sans-serif" font-weight="600" font-size="11" fill="#fbfcf8">{label}</text></svg>"##,
        w1 = w - 1.0,
        tx = lw + 4.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_fences_and_links_hold_their_text() {
        assert_eq!(md_fence("lean", "True"), "```lean\nTrue\n```");
        assert_eq!(md_fence("lean", "a ```` b"), "`````lean\na ```` b\n`````");
        assert_eq!(md_link_text("Foo.«a]b»"), "Foo.«a\\]b»");
    }

    /// A disproof is named and stated as what Lean checked: the negation, under the solution's
    /// name, never "verified" beside the refuted statement's name.
    #[test]
    fn disproofs_say_so() {
        assert_eq!(
            record_title("QED.Statement.main", Some("disproof")),
            "Disproof of QED.Statement.main"
        );
        assert_eq!(record_title("A.b", Some("proof")), "A.b");
        assert_eq!(
            record_statement(
                "theorem",
                "QED.Statement.main",
                Some("QED.disproof"),
                "¬∀ (n : Nat), n = 0",
                Some("disproof")
            ),
            "theorem QED.disproof : ¬∀ (n : Nat), n = 0"
        );
        let b = badge_svg("verified", Some("disproof"));
        assert!(b.contains("QED: disproved") && !b.contains("QED: verified"));
    }

    #[test]
    fn statement_forms() {
        assert_eq!(
            lean_statement("theorem", "A.b", "(n : ℕ) : n = n"),
            "theorem A.b (n : ℕ) : n = n"
        );
        assert_eq!(
            lean_statement("theorem", "A.b", "∀ n : ℕ, n = n"),
            "theorem A.b : ∀ n : ℕ, n = n"
        );
    }

    #[test]
    fn links_known_constants() {
        let mut links = HashMap::new();
        links.insert(
            "Nat.Prime.two_le".to_string(),
            "/leanprover-community/mathlib4/Nat.Prime.two_le".to_string(),
        );
        let html = link_statement("theorem X : Nat.Prime.two_le ∧ a < b", &links, &[]);
        assert!(html.starts_with("<span class=\"kw\">theorem</span>"));
        assert!(html.contains(
            "<a href=\"/leanprover-community/mathlib4/Nat.Prime.two_le\">Nat.Prime.two_le</a>"
        ));
        assert!(html.contains("&lt;"));
        let short = link_statement("two_le", &links, &["Nat.Prime.two_le".to_string()]);
        assert!(short.contains("<a href="));
    }

    #[test]
    fn docstrings_render_code_and_bold() {
        let h = docstring("Euclid's **theorem**: `n ≤ p`.\n\nSecond <b>");
        assert_eq!(
            h,
            "<p>Euclid&#39;s <strong>theorem</strong>: <code>n ≤ p</code>.</p><p>Second &lt;b&gt;</p>"
        );
    }

    #[test]
    fn docstrings_render_headings_and_lists() {
        let md =
            "**Alias** of `foo`.\n\n### Heading\nMore text.\n\n* one\n* two\n\n<script>x</script>";
        let h = docstring(md);
        assert!(
            h.starts_with("<p><strong>Alias</strong> of <code>foo</code>.</p>"),
            "{h}"
        );
        assert!(
            h.contains("<p><strong>Heading</strong></p><p>More text.</p>"),
            "{h}"
        );
        assert!(h.contains("<ul><li>one</li><li>two</li></ul>"), "{h}");
        assert!(
            h.contains("&lt;script&gt;") && !h.contains("<script>"),
            "{h}"
        );
        assert!(!h.contains("###") && !h.contains("**"), "{h}");
        assert_eq!(docstring("#hashtag"), "<p>#hashtag</p>");
    }

    #[test]
    fn ansi_becomes_classes() {
        assert_eq!(
            ansi("\u{1b}[31merror\u{1b}[0m: x"),
            "<span class=\"a-red\">error</span>: x"
        );
        assert_eq!(strip_ansi("\u{1b}[1;32mok\u{1b}[0m"), "ok");
        assert!(log_lines(3, "a\nb").contains("id=\"step-3-L2\""));
    }

    #[test]
    fn bibtex_escapes() {
        assert_eq!(tex("Nat.two_le 50%"), "Nat.two\\_le 50\\%");
    }
}
