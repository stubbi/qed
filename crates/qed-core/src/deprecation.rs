//! A declaration's `deprecated` attribute, as the export step read it from the compiled environment
//! (`qed-export --describe-out`, docs/verification.md, "Exports").
//!
//! The attribute is metadata about the source, written by the project's authors, and the compiled
//! module it is read from is untrusted. QED shows it beside a theorem, returns it over the API and
//! MCP, and ranks a deprecated theorem below others in search. It is never part of a verdict, a hash,
//! an attestation or a listing rule. What a source may put in it is bounded here, and every page
//! escapes it like any other text from a source.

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

/// Characters that do not show as themselves: control characters, and the marks that change the
/// direction or the joining of the text around them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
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
            Some("2025\u{202E}-01\n-15\u{0}".into()),
        );
        assert_eq!(hidden.replacement, None);
        assert_eq!(hidden.since.as_deref(), Some("2025-01-15"));
        let empty = Deprecation::bounded(Some(String::new()), Some("\u{200B}\t".into()));
        assert_eq!(empty, Deprecation::default());
    }
}
