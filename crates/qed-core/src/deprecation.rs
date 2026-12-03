//! A declaration's `deprecated` attribute, as the export step read it from the compiled environment
//! (`qed-export --describe-out`, docs/verification.md, "Exports").
//!
//! The attribute is metadata about the source, written by the project's authors, and the compiled
//! module it is read from is untrusted. QED shows it beside a theorem, returns it over the API and
//! MCP, and ranks a deprecated theorem below others in search. It decides no verdict, no listing
//! and no rename, and it is in no declaration hash; the digest of the describe file that carries it
//! is sealed with the run (`describe_sha256`). Its replacement is the authors' word: QED says which
//! name they give and whether QED lists it with the same type, and never that it is the one to use.
//! What a source may put in it is bounded here, and every page escapes it like any other text from
//! a source.

use serde::{Deserialize, Serialize};

/// The most characters of the `since` text QED keeps. Mathlib writes a date (`2025-01-15`).
pub const MAX_SINCE_CHARS: usize = 64;

/// The longest replacement name QED keeps, in bytes. A longer one is left out; the theorem is still
/// shown as deprecated.
pub const MAX_REPLACEMENT_BYTES: usize = 1024;

/// What the attribute says, bounded by [`Deprecation::bounded`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deprecation {
    /// The declaration the attribute names instead, spelled as the export spells names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    /// The attribute's `since` text, as the source wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

impl Deprecation {
    /// The attribute with what a source may put in it bounded: `since` keeps at most
    /// [`MAX_SINCE_CHARS`] characters without control and direction-changing characters, and is left
    /// out when nothing is left; a replacement longer than [`MAX_REPLACEMENT_BYTES`], or one with
    /// such a character, is left out.
    pub fn bounded(replacement: Option<String>, since: Option<String>) -> Deprecation {
        let since = since
            .map(|s| {
                s.chars()
                    .filter(|c| !hidden(*c))
                    .take(MAX_SINCE_CHARS)
                    .collect::<String>()
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty());
        let replacement = replacement.filter(|r| {
            !r.is_empty() && r.len() <= MAX_REPLACEMENT_BYTES && !r.chars().any(hidden)
        });
        Deprecation { replacement, since }
    }
}

/// Characters that do not show as themselves: control characters, line and paragraph separators,
/// and the invisible format characters (Unicode's `Cf`), which include every mark that changes the
/// direction or the joining of the text around them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_source_writes_is_bounded() {
        let d = Deprecation::bounded(Some("Dep.new_name".into()), Some(" 2025-01-15 ".into()));
        assert_eq!(d.replacement.as_deref(), Some("Dep.new_name"));
        assert_eq!(d.since.as_deref(), Some("2025-01-15"));
        let long = Deprecation::bounded(
            Some("x".repeat(MAX_REPLACEMENT_BYTES + 1)),
            Some("é".repeat(1000)),
        );
        assert_eq!(
            long.replacement, None,
            "a replacement past the cap is left out"
        );
        assert_eq!(long.since.unwrap().chars().count(), MAX_SINCE_CHARS);
        let hidden = Deprecation::bounded(
            Some("Dep.a\u{202E}b".into()),
            Some("2025\u{202E}-\u{2028}01\n-\u{2029}15\u{0}\u{061C}\u{2061}\u{E0041}".into()),
        );
        assert_eq!(hidden.replacement, None);
        assert_eq!(hidden.since.as_deref(), Some("2025-01-15"));
        let empty = Deprecation::bounded(Some(String::new()), Some("\u{200B}\t".into()));
        assert_eq!(empty, Deprecation::default());
    }
}
