//! The answer a review must give, and the strict parser that refuses anything else.
//!
//! Beyond the JSON schema, every quote must appear in the block it names. A model cannot cite text
//! that it was not given.

use serde::{Deserialize, Serialize};

use crate::error::ReviewError;
use crate::prompt::ReviewInputs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Faithful {
    Yes,
    No,
    Unclear,
}

impl Faithful {
    pub fn as_str(self) -> &'static str {
        match self {
            Faithful::Yes => "yes",
            Faithful::No => "no",
            Faithful::Unclear => "unclear",
        }
    }

    pub fn parse(value: &str) -> Option<Faithful> {
        match value {
            "yes" => Some(Faithful::Yes),
            "no" => Some(Faithful::No),
            "unclear" => Some(Faithful::Unclear),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    ExtraHypothesis,
    MissingHypothesis,
    DifferentDefinition,
    Notation,
    DifferentConclusion,
    DifferentObject,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteSource {
    Statement,
    Definitions,
    Notation,
    Prose,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quote {
    pub source: QuoteSource,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {
    pub kind: IssueKind,
    pub explanation: String,
    pub quotes: Vec<Quote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewOutput {
    pub faithful: Faithful,
    pub summary: String,
    pub issues: Vec<Issue>,
    pub confidence: Confidence,
}

pub const MAX_SUMMARY_CHARS: usize = 1_000;
pub const MAX_ISSUES: usize = 20;
pub const MAX_EXPLANATION_CHARS: usize = 2_000;
pub const MAX_QUOTES_PER_ISSUE: usize = 5;
pub const MAX_QUOTE_CHARS: usize = 500;

/// The provider's text as a review, or `OffSchema` with the first reason it is not one.
pub fn parse_output(
    provider: &str,
    raw: &str,
    inputs: &ReviewInputs,
) -> Result<ReviewOutput, ReviewError> {
    let off = |reason: String| ReviewError::OffSchema {
        provider: provider.to_string(),
        reason,
    };
    let trimmed = raw.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return Err(off("the answer is not one JSON object".into()));
    }
    let output: ReviewOutput =
        serde_json::from_str(trimmed).map_err(|e| off(format!("invalid JSON: {e}")))?;

    let summary_len = output.summary.trim().chars().count();
    if summary_len == 0 || summary_len > MAX_SUMMARY_CHARS {
        return Err(off(format!(
            "the summary has {summary_len} characters; 1 to {MAX_SUMMARY_CHARS} are allowed"
        )));
    }
    if output.issues.len() > MAX_ISSUES {
        return Err(off(format!(
            "{} issues; at most {MAX_ISSUES}",
            output.issues.len()
        )));
    }
    if output.faithful == Faithful::No && output.issues.is_empty() {
        return Err(off("\"no\" without an issue".into()));
    }
    for (i, issue) in output.issues.iter().enumerate() {
        let n = i + 1;
        let len = issue.explanation.trim().chars().count();
        if len == 0 || len > MAX_EXPLANATION_CHARS {
            return Err(off(format!(
                "issue {n} has an explanation of {len} characters; 1 to {MAX_EXPLANATION_CHARS} are allowed"
            )));
        }
        if issue.quotes.is_empty() || issue.quotes.len() > MAX_QUOTES_PER_ISSUE {
            return Err(off(format!(
                "issue {n} has {} quotes; 1 to {MAX_QUOTES_PER_ISSUE} are allowed",
                issue.quotes.len()
            )));
        }
        for quote in &issue.quotes {
            let text = normalize(&quote.text);
            let len = text.chars().count();
            if len == 0 || len > MAX_QUOTE_CHARS {
                return Err(off(format!(
                    "issue {n} has a quote of {len} characters; 1 to {MAX_QUOTE_CHARS} are allowed"
                )));
            }
            if !normalize(&inputs.block_text(quote.source)).contains(&text) {
                return Err(off(format!(
                    "issue {n} quotes {:?}, which is not in the {} block",
                    quote.text,
                    serde_json::to_value(quote.source)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default()
                )));
            }
        }
    }
    Ok(output)
}

/// Runs of white space as one space, so that a quote may differ from its source only in line
/// breaks and indentation.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{Prose, ProseKind};

    fn inputs() -> ReviewInputs {
        ReviewInputs {
            statement: "theorem Foo.main (n : ℕ) (h : 2 < n) :\n    ∃ p, n ≤ p ∧ Nat.Prime p"
                .into(),
            definitions: vec![],
            notation: vec![],
            prose: vec![Prose {
                kind: ProseKind::Docstring,
                locator: "Foo.main".into(),
                text: "For every n there is a prime at least n.".into(),
            }],
        }
    }

    const NO: &str = r#"{"faithful":"no","summary":"The statement assumes 2 < n, which the prose does not.","issues":[{"kind":"extra_hypothesis","explanation":"The hypothesis restricts n.","quotes":[{"source":"statement","text":"(h : 2 < n) : ∃ p"},{"source":"prose","text":"For every n"}]}],"confidence":"high"}"#;

    #[test]
    fn accepts_a_review_whose_quotes_are_in_the_inputs() {
        let out = parse_output("anthropic", NO, &inputs()).unwrap();
        assert_eq!(out.faithful, Faithful::No);
        assert_eq!(out.issues[0].kind, IssueKind::ExtraHypothesis);
        // The quote crosses a line break in the statement.
        let wrapped = NO.replace("(h : 2 < n) : ∃ p", "2 < n) :\\n ∃ p");
        assert!(parse_output("anthropic", &wrapped, &inputs()).is_ok());
    }

    #[test]
    fn refuses_anything_off_schema() {
        let cases = [
            ("```json\n{}\n```", "not one JSON object"),
            ("Here you go: {}", "not one JSON object"),
            (
                r#"{"faithful":"maybe","summary":"s","issues":[],"confidence":"high"}"#,
                "unknown variant",
            ),
            (
                r#"{"faithful":"yes","summary":"s","issues":[],"confidence":"high","extra":1}"#,
                "unknown field",
            ),
            (
                r#"{"faithful":"yes","summary":"s","issues":[]}"#,
                "missing field",
            ),
            (
                r#"{"faithful":"yes","faithful":"no","summary":"s","issues":[],"confidence":"low"}"#,
                "duplicate field",
            ),
            (
                r#"{"faithful":"yes","summary":" ","issues":[],"confidence":"low"}"#,
                "summary",
            ),
            (
                r#"{"faithful":"no","summary":"s","issues":[],"confidence":"low"}"#,
                "without an issue",
            ),
            (
                r#"{"faithful":"unclear","summary":"s","issues":[{"kind":"other","explanation":"e","quotes":[]}],"confidence":"low"}"#,
                "0 quotes",
            ),
            (
                r#"{"faithful":"no","summary":"s","issues":[{"kind":"other","explanation":"e","quotes":[{"source":"statement","text":"for all primes"}]}],"confidence":"low"}"#,
                "not in the statement block",
            ),
            (
                r#"{"faithful":"no","summary":"s","issues":[{"kind":"other","explanation":"e","quotes":[{"source":"prose","text":"2 < n"}]}],"confidence":"low"}"#,
                "not in the prose block",
            ),
            (
                r#"{"faithful":"no","summary":"s","issues":[{"kind":"other","explanation":"e","quotes":[{"source":"notation","text":" "}]}],"confidence":"low"}"#,
                "quote of 0 characters",
            ),
        ];
        for (raw, expected) in cases {
            let err = parse_output("openai", raw, &inputs()).unwrap_err();
            assert_eq!(err.code(), "off_schema");
            assert!(err.to_string().contains(expected), "{raw}: {err}");
        }
    }

    #[test]
    fn limits_sizes() {
        let long = "x".repeat(MAX_SUMMARY_CHARS + 1);
        let raw =
            format!(r#"{{"faithful":"yes","summary":"{long}","issues":[],"confidence":"low"}}"#);
        assert!(parse_output("openai", &raw, &inputs()).is_err());
    }
}
