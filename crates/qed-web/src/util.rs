//! Small helpers: escaping, URLs for theorems, dates and numbers in the house style.

use chrono::{DateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

/// Characters kept in a query value.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

/// Escape text for HTML element content and quoted attributes.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escape for XML (sitemaps, feeds).
pub fn xml(s: &str) -> String {
    esc(s)
}

/// Percent-encode one path segment, as every address of the site does.
pub use qed_core::address::seg;

/// Percent-encode a query value.
pub fn q(s: &str) -> String {
    utf8_percent_encode(s, QUERY).to_string()
}

/// `path` with the query parameter `key={value}` added, after `?` or `&`.
pub fn with_query(path: &str, key: &str, value: &str) -> String {
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}{key}={}", q(value))
}

/// The decoded segments of a request path (`/a/b%2Fc` is `["a", "b/c"]`), so that a segment's
/// encoded `/` stays inside it. `None` when a segment is not UTF-8 once decoded.
pub fn segments(path: &str) -> Option<Vec<String>> {
    path.strip_prefix('/')
        .unwrap_or(path)
        .split('/')
        .map(decode)
        .collect()
}

/// Percent-decode part of a path. `None` when it is not UTF-8 once decoded.
pub fn decode(s: &str) -> Option<String> {
    percent_encoding::percent_decode_str(s)
        .decode_utf8()
        .ok()
        .map(|c| c.into_owned())
}

/// `2 Dec 2026`.
pub fn day(t: &DateTime<Utc>) -> String {
    t.format("%-d %b %Y").to_string()
}

/// `2026-12-02 14:05 UTC`.
pub fn when(t: &DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// `2026-12-02`.
pub fn iso_day(t: &DateTime<Utc>) -> String {
    t.format("%Y-%m-%d").to_string()
}

/// RFC 3339 with seconds, for `datetime` attributes, feeds and JSON.
pub fn rfc3339(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Optional date as `2 Dec 2026`, or `not recorded`.
pub fn day_opt(t: &Option<DateTime<Utc>>) -> String {
    t.as_ref().map(day).unwrap_or_else(|| "not recorded".into())
}

/// `12,345`.
pub fn n(v: i64) -> String {
    let s = v.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0 { format!("-{out}") } else { out }
}

/// `1 theorem`, `2 theorems`.
pub fn plural(v: i64, one: &str, many: &str) -> String {
    format!("{} {}", n(v), if v == 1 { one } else { many })
}

/// Durations: `0.4 s`, `42 s`, `3 min 5 s`, `2 h 4 min`.
pub fn duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "not recorded".into();
    }
    if secs < 10.0 {
        format!("{secs:.1} s")
    } else if secs < 60.0 {
        format!("{secs:.0} s")
    } else if secs < 3600.0 {
        let m = (secs / 60.0).floor();
        let s = (secs - m * 60.0).round();
        if s > 0.0 {
            format!("{m:.0} min {s:.0} s")
        } else {
            format!("{m:.0} min")
        }
    } else {
        let h = (secs / 3600.0).floor();
        let m = ((secs - h * 3600.0) / 60.0).round();
        format!("{h:.0} h {m:.0} min")
    }
}

/// `3.4 kB`, `1.2 MB`.
pub fn bytes(b: i64) -> String {
    let b = b as f64;
    if b < 1000.0 {
        format!("{b:.0} B")
    } else if b < 1e6 {
        format!("{:.1} kB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.2} GB", b / 1e9)
    }
}

/// The first `n` characters of a hash.
pub fn short(h: &str, n: usize) -> String {
    h.chars().take(n).collect()
}

/// A docstring line as plain text, for places that show it as one line: line breaks become spaces
/// and Markdown's double asterisks and backticks go, so a bold "Alias" and a code span read as
/// plain words. Single `*` and `_` stay, since Lean names and formulas use them.
pub fn doc_plain(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("**", "")
        .replace('`', "")
}

/// Shorten text to about `max` characters at a word boundary, with an ellipsis.
pub fn clip(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        return s;
    }
    let cut: String = s.chars().take(max).collect();
    let at = cut.rfind(' ').filter(|i| *i > max / 2).unwrap_or(cut.len());
    format!("{}…", cut[..at].trim_end_matches([',', ';', ':', '.']))
}

/// The display name of a toolchain: `leanprover/lean4:v4.36.0` gives `Lean 4.36.0`.
pub fn lean_version(toolchain: &str) -> String {
    let v = toolchain
        .rsplit(':')
        .next()
        .unwrap_or(toolchain)
        .trim_start_matches('v');
    format!("Lean {v}")
}

/// A GitHub-like commit link when the repository is on a known forge.
pub fn commit_url(repo: &str, commit: &str) -> Option<String> {
    let repo = repo.trim_end_matches('/').trim_end_matches(".git");
    if repo.starts_with("https://github.com/")
        || repo.starts_with("https://gitlab.com/")
        || repo.starts_with("https://codeberg.org/")
    {
        Some(format!("{repo}/commit/{commit}"))
    } else {
        None
    }
}

/// A link to a file and line in a repository at a commit.
pub fn source_url(repo: &str, commit: &str, file: &str, line: Option<i32>) -> Option<String> {
    let repo = repo.trim_end_matches('/').trim_end_matches(".git");
    let anchor = line.map(|l| format!("#L{l}")).unwrap_or_default();
    if repo.starts_with("https://github.com/") || repo.starts_with("https://codeberg.org/") {
        Some(format!("{repo}/blob/{commit}/{file}{anchor}"))
    } else if repo.starts_with("https://gitlab.com/") {
        Some(format!("{repo}/-/blob/{commit}/{file}{anchor}"))
    } else {
        None
    }
}

/// The file of a module: `Mathlib.Data.Nat.Prime.Basic` gives `Mathlib/Data/Nat/Prime/Basic.lean`.
pub fn module_file(module: &str) -> String {
    format!("{}.lean", module.replace('.', "/"))
}

/// Sort-of-random id for one-off things (request ids). Not for secrets.
pub fn sha256_hex(b: &[u8]) -> String {
    qed_core::sha256_hex(b)
}

/// Canonical JSON: object keys sorted at every level, no whitespace. The attestation digest is
/// SHA-256 over this form of the attestation without its own `attestation_sha256` field, which
/// is what `jq -cS 'del(.attestation_sha256)'` prints.
pub fn canonical_json(v: &serde_json::Value) -> String {
    fn write(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::Value::String((*k).clone()).to_string());
                    out.push(':');
                    write(&m[k.as_str()], out);
                }
                out.push('}');
            }
            serde_json::Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(v, &mut out);
    out
}

/// What a URL or path someone gave says about where it points.
pub(crate) enum Page<'a> {
    /// The path of a page on QED's own host.
    Own(&'a str),
    /// A URL on another host.
    Elsewhere,
    /// Not a URL.
    NotUrl,
}

/// Read `subject` as a URL: `https://qedsquare.com/o/r/X`, or `qedsquare.com/o/r/X` without the
/// scheme. QED's host counts with or without `www.`, and so does the retired host of the official
/// site. A subject without a scheme whose first segment is not QED's host is not a URL: it may be
/// a slug such as `mathlib/Nat.Prime.two_le`.
pub(crate) fn own_page<'a>(st: &crate::state::AppState, subject: &'a str) -> Page<'a> {
    let (rest, scheme) = match subject.split_once("://") {
        Some((_, rest)) => (rest, true),
        None => (subject, false),
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let own = host == st.cfg.host.to_ascii_lowercase()
        || (st.cfg.host == "qedsquare.com" && host == "qed.so");
    match (own, scheme) {
        (true, _) if path.starts_with('/') => Page::Own(path),
        (true, _) => Page::Own("/"),
        (false, true) => Page::Elsewhere,
        (false, false) => Page::NotUrl,
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn doc_plain_drops_strong_and_code_marks() {
        assert_eq!(
            doc_plain("**Alias** of the forward direction of `Classical.not_forall`."),
            "Alias of the forward direction of Classical.not_forall."
        );
        assert_eq!(doc_plain("a * b\n  = b_1 * a"), "a * b = b_1 * a");
    }

    #[test]
    fn numbers_and_durations() {
        assert_eq!(n(1234567), "1,234,567");
        assert_eq!(n(12), "12");
        assert_eq!(plural(1, "run", "runs"), "1 run");
        assert_eq!(duration(4.25), "4.2 s");
        assert_eq!(duration(185.0), "3 min 5 s");
        assert_eq!(bytes(5400), "5.4 kB");
    }

    #[test]
    fn clip_cuts_at_words() {
        assert_eq!(clip("one two three four", 11), "one two…");
        assert_eq!(clip("short", 20), "short");
    }

    #[test]
    fn canonical_json_sorts_keys() {
        let v = serde_json::json!({"b": 1, "a": {"d": [1, {"z": 0, "y": "é"}], "c": null}});
        assert_eq!(
            canonical_json(&v),
            r#"{"a":{"c":null,"d":[1,{"y":"é","z":0}]},"b":1}"#
        );
    }

    #[test]
    fn escapes_html() {
        assert_eq!(
            esc("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }
}
