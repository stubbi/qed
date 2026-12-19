//! Lean's first error on a course check, as the page shows it: the line of the learner's own
//! code, one plain sentence, Lean's message in full, and the goal still to prove when the message
//! carries one.
//!
//! The plain sentence comes only from [`TABLE`], keyed by how Lean's message starts. A message
//! the table does not know gets "Lean reported an error on line 3." and nothing more: the page
//! never guesses a cause. Lean's own text is always shown under it.

use qed_core::learn_rules::{AFTER_REGION, BEFORE_REGION};
use serde::Serialize;

/// The first error of a failed check, ready for the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Explained {
    /// The line of the learner's code, counted from 1, when the error is in it.
    pub line: Option<u32>,
    /// The error is next to the learner's code and caused by its end: the page shows the last
    /// lines of their code.
    pub at_end: bool,
    /// One sentence: where, and what the table says about the message.
    pub plain: String,
    /// Lean's message, as Lean wrote it.
    pub message: String,
    /// The goal Lean still had, hypotheses included, when the message shows it.
    pub goal: Option<String>,
}

/// How a message starts, compared without case and with `'` for Lean's backticks, and the
/// sentence for it. `{name}` is the first quoted name in the message.
const TABLE: &[(&str, &str)] = &[
    (
        "unsolved goals",
        "the proof ends before the goal is proved.",
    ),
    (
        "unknown identifier '",
        "Lean does not know the name {name}.",
    ),
    (
        "unknown constant '",
        "Lean does not know the constant {name}.",
    ),
    (
        "unknown namespace '",
        "Lean does not know the namespace {name}.",
    ),
    (
        "type mismatch",
        "a term does not have the type Lean expected here.",
    ),
    (
        "tactic 'rewrite' failed, did not find instance of the pattern",
        "rw did not find the left side of the equation in the goal.",
    ),
    (
        "tactic 'rewrite' failed: did not find an instance of the pattern",
        "rw did not find the left side of the equation in the goal.",
    ),
    (
        "tactic 'rewrite' failed, motive is not type correct",
        "rw cannot rewrite here, because the result would not have a type.",
    ),
    ("unexpected token", "Lean could not read the code here."),
    (
        "unexpected identifier",
        "Lean could not read the code here.",
    ),
    ("declaration uses 'sorry'", "the code still uses sorry."),
    (
        "alternative '",
        "an alternative of induction or cases is missing or named wrongly.",
    ),
    (
        "(deterministic) timeout",
        "Lean stopped because the proof took too long to check.",
    ),
    ("simp made no progress", "simp could not change the goal."),
    (
        "linarith failed",
        "linarith could not prove the goal from the hypotheses.",
    ),
    (
        "omega could not prove the goal",
        "omega could not prove the goal.",
    ),
    (
        "the rfl tactic failed",
        "the two sides are not equal by computation.",
    ),
    (
        "function expected",
        "a term is applied to arguments, but it is not a function.",
    ),
];

/// The first error of a check with outcome `outcome` from its `detail`, or `None` when the
/// outcome is not about one (`failed`, `other_error`) or the detail names no line.
pub fn explain(outcome: &str, detail: &str) -> Option<Explained> {
    if !matches!(outcome, "failed" | "other_error") {
        return None;
    }
    // `learn_rules::quote` writes "Line 3 of your code: …", "Line 40, column 2, of the file: …"
    // or one of the two places next to the learner's code; an expected error puts it after a
    // sentence of its own.
    let starts = |p: &str| {
        detail
            .match_indices(p)
            .map(|(i, _)| i)
            .find(|&i| i == 0 || detail[..i].ends_with('\n'))
    };
    let start = [Some("Line "), Some(BEFORE_REGION), Some(AFTER_REGION)]
        .into_iter()
        .flatten()
        .filter_map(starts)
        .min()?;
    let (place, message) = detail[start..].split_once(": ")?;
    let message = message.trim().to_string();
    let first = message.lines().next().unwrap_or("");
    let goal = goal(&message);
    if place == BEFORE_REGION || place == AFTER_REGION {
        // `quote` gives the place before the region to "unsolved goals" only.
        let plain = if place == BEFORE_REGION {
            "Your proof ends before the goal is proved.".to_string()
        } else {
            // Only messages saying Lean could not read the code get this place.
            "Lean could not read the line after your code. Look at the end of your code.".into()
        };
        return Some(Explained {
            line: None,
            at_end: true,
            plain,
            goal,
            message,
        });
    }
    let words: Vec<&str> = place.split_whitespace().collect();
    let number: u32 = words.get(1)?.trim_end_matches(',').parse().ok()?;
    let mine = place.ends_with("of your code");
    let at = if mine {
        format!("Line {number} of your code")
    } else {
        format!("Line {number} of the file, outside your code")
    };
    let plain = match sentence(first) {
        Some(s) => format!("{at}: {s}"),
        None if mine => format!("Lean reported an error on line {number} of your code."),
        None => format!("Lean reported an error on line {number} of the file, outside your code."),
    };
    Some(Explained {
        line: mine.then_some(number),
        at_end: false,
        plain,
        goal,
        message,
    })
}

/// The sentence of [`TABLE`] for a message whose first line is `first`.
fn sentence(first: &str) -> Option<String> {
    let key = first.to_lowercase().replace('`', "'");
    let (_, s) = TABLE.iter().find(|(p, _)| key.starts_with(p))?;
    if !s.contains("{name}") {
        return Some(s.to_string());
    }
    let name = quoted(first)?;
    Some(s.replace("{name}", &format!("`{name}`")))
}

/// The first name between quotes or backticks in `s`.
fn quoted(s: &str) -> Option<&str> {
    let open = s.find(['\'', '`'])?;
    let rest = &s[open + 1..];
    let close = rest.find(['\'', '`'])?;
    Some(&rest[..close]).filter(|n| !n.is_empty())
}

/// The goal a message shows: for "unsolved goals" everything after its first line; otherwise the
/// last block of hypotheses that ends in a `⊢` line, as Lean prints a goal.
fn goal(message: &str) -> Option<String> {
    let lower = message.to_lowercase();
    if lower.starts_with("unsolved goals") {
        let rest = message.split_once('\n')?.1.trim();
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    let lines: Vec<&str> = message.lines().collect();
    let turnstile = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with('⊢'))?;
    let start = lines[..turnstile]
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |i| i + 1);
    // A goal block starts after a blank line; one that starts with the message is not a goal.
    if start == 0 {
        return None;
    }
    let end = lines[turnstile + 1..]
        .iter()
        .position(|l| l.trim().is_empty())
        .map_or(lines.len(), |i| turnstile + 1 + i);
    Some(lines[start..end].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_name_is_named_on_the_learners_line() {
        let e = explain("failed", "Line 3 of your code: unknown identifier 'ih'").unwrap();
        assert_eq!(e.line, Some(3));
        assert_eq!(
            e.plain,
            "Line 3 of your code: Lean does not know the name `ih`."
        );
        assert_eq!(e.message, "unknown identifier 'ih'");
        assert_eq!(e.goal, None);
        // Newer Lean capitalises and uses backticks.
        let e = explain(
            "failed",
            "Line 1 of your code: Unknown identifier `Nat.foo`",
        )
        .unwrap();
        assert_eq!(
            e.plain,
            "Line 1 of your code: Lean does not know the name `Nat.foo`."
        );
    }

    #[test]
    fn unsolved_goals_show_the_goal_left() {
        let detail = "Line 2 of your code: unsolved goals\ncase succ\nn : Nat\nih : 0 + n = n\n⊢ 0 + (n + 1) = n + 1";
        let e = explain("failed", detail).unwrap();
        assert_eq!(
            e.plain,
            "Line 2 of your code: the proof ends before the goal is proved."
        );
        assert_eq!(
            e.goal.as_deref(),
            Some("case succ\nn : Nat\nih : 0 + n = n\n⊢ 0 + (n + 1) = n + 1")
        );
        assert!(e.message.starts_with("unsolved goals\n"));
    }

    #[test]
    fn a_rewrite_that_finds_nothing_shows_the_goal() {
        let detail = "Line 4 of your code: tactic 'rewrite' failed, did not find instance of the pattern in the target expression\n  a + 0\nn : Nat\n\nn : Nat\n⊢ n + 1 = 1 + n";
        let e = explain("failed", detail).unwrap();
        assert_eq!(
            e.plain,
            "Line 4 of your code: rw did not find the left side of the equation in the goal."
        );
        assert_eq!(e.goal.as_deref(), Some("n : Nat\n⊢ n + 1 = 1 + n"));
    }

    #[test]
    fn a_message_outside_the_table_is_not_guessed() {
        let e = explain(
            "failed",
            "Line 5 of your code: maximum recursion depth has been reached",
        )
        .unwrap();
        assert_eq!(e.plain, "Lean reported an error on line 5 of your code.");
        let e = explain("failed", "Line 40, column 2, of the file: something else").unwrap();
        assert_eq!(e.line, None);
        assert_eq!(
            e.plain,
            "Lean reported an error on line 40 of the file, outside your code."
        );
    }

    #[test]
    fn a_proof_that_stops_early_is_the_learners() {
        // Lean names the `by` on the last line of the fixed part, before the learner's code.
        let detail = "The line before your code: unsolved goals\nn : Nat\n⊢ 0 + n = n";
        let e = explain("failed", detail).unwrap();
        assert_eq!(e.plain, "Your proof ends before the goal is proved.");
        assert_eq!(e.line, None);
        assert!(e.at_end);
        assert_eq!(e.goal.as_deref(), Some("n : Nat\n⊢ 0 + n = n"));
        let e = explain(
            "failed",
            "The line after your code: unexpected token 'theorem'; expected ')'",
        )
        .unwrap();
        assert!(e.at_end);
        assert_eq!(
            e.plain,
            "Lean could not read the line after your code. Look at the end of your code."
        );
    }

    #[test]
    fn an_error_in_the_courses_statement_is_not_the_learners() {
        // `quote` keeps the file's place for anything but "unsolved goals" on the `by` line.
        let e = explain(
            "failed",
            "Line 4, column 30, of the file: type mismatch\n  h\nhas type",
        )
        .unwrap();
        assert_eq!(e.line, None);
        assert!(!e.at_end);
        assert_eq!(
            e.plain,
            "Line 4 of the file, outside your code: a term does not have the type Lean expected here."
        );
    }

    #[test]
    fn only_errors_are_explained() {
        assert_eq!(explain("sorry", "Line 1 of your code: x"), None);
        assert_eq!(
            explain(
                "failed",
                "Lean could not build the file. Open it in the Lean playground to see the message."
            ),
            None
        );
        let e = explain(
            "other_error",
            "The task asks for a file that fails with: unknown identifier 'x'. Lean's first message was:\nLine 2 of your code: type mismatch\n  h\nhas type",
        )
        .unwrap();
        assert_eq!(e.line, Some(2));
        assert!(
            e.plain
                .ends_with("a term does not have the type Lean expected here.")
        );
    }

    #[test]
    fn every_row_of_the_table_is_reachable_and_ends_a_sentence() {
        for (prefix, s) in TABLE {
            assert_eq!(*prefix, prefix.to_lowercase(), "{prefix}");
            assert!(s.ends_with('.'), "{s}");
            let first = if prefix.ends_with('\'') {
                format!("{prefix}x'")
            } else {
                prefix.to_string()
            };
            assert!(sentence(&first).is_some(), "{prefix}");
            // An earlier, shorter row must not hide a later one.
            let hits = TABLE
                .iter()
                .filter(|(p, _)| first.to_lowercase().starts_with(p))
                .count();
            assert_eq!(hits, 1, "{prefix}");
        }
    }
}
