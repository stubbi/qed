//! What the log of a run's kernel step says when the kernel exits 1.
//!
//! v4.33.1's counted kernels, `qed-lean4lean` and `qed-leanchecker`, exit 1 when they refuse a
//! declaration and also when they stop without a verdict: lean4lean bounds its work with fuel
//! (`Lean4Lean/FuelConfig.lean`) and throws Lean's `deterministicTimeout` or `deepRecursion` when a
//! counter runs out (ADR 0050). Exit 1 is a fault only when every line of the whole log is one
//! that these kernels print without a verdict, a quiet line or a stop, and one line is a stop.
//!
//! A declaration's name is the submitter's. Lean prints a name that holds a `»` as it is, newlines
//! included (`Name.toString`), so a submission can put any line in the log. It cannot take one
//! out, and every error has a line that is neither quiet nor a stop. A kernel error has
//! `(kernel) ` at the start of a line or after `: `, and then its message, which starts with the
//! kernel's own words. A stop line holds `(kernel) ` once and ends with a whole stop message. The
//! quiet shapes allow no space inside a name, and none of them can start with `(kernel) ` or hold
//! `: (kernel) `. Other errors start with words of their own (`Invalid constructor …`, `object
//! file … does not exist`). A printed line can turn a stop into a rejection, never a rejection
//! into a stop.

/// Lean's messages for a kernel that ran out of time, memory or recursion depth
/// (`Kernel.Exception.toMessageData`, `Lean/Message.lean`, the same in v4.33.1 and v4.36.0), and
/// lean4lean's own for its fuel of nested inductive types (`Lean4Lean/Inductive/Add.lean`).
const STOPS: [&str; 5] = [
    "(kernel) deterministic timeout",
    "(kernel) excessive memory consumption detected",
    "(kernel) deep recursion detected, use `set_option maxRecDepth <num>` to increase the limit",
    "(kernel) deep recursion: ElimNestedInductive.run.loop",
    "(kernel) interrupted",
];

/// lean4lean does not evaluate compiled code (`Lean4Lean/TypeChecker.lean`, `reduceNative`):
/// `(kernel) lean4lean does not support 'reduceBool <constant>' reduction`.
const UNSUPPORTED: [&str; 2] = [
    "(kernel) lean4lean does not support 'reduceBool ",
    "(kernel) lean4lean does not support 'reduceNat ",
];

/// What one line of a kernel's log says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Line {
    /// No verdict and no error: a blank line, lean4lean's time for a slow declaration, its count
    /// of checked declarations, a kernel's header before a module's error, or Lean's note of the
    /// declaration it was replaying.
    Quiet,
    /// The kernel stopped without a verdict.
    Stop,
    /// A rejection, or anything else QED does not know as quiet.
    Other,
}

/// The lines of a kernel's log that decide how an exit 1 reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Reading<'a> {
    /// The first line that is not quiet.
    pub first: Option<&'a str>,
    /// The first stop without a verdict.
    pub stop: Option<&'a str>,
    /// The first line that is neither quiet nor a stop.
    pub other: Option<&'a str>,
}

pub(super) fn read(log: &str) -> Reading<'_> {
    let mut reading = Reading::default();
    for l in log.lines() {
        match line(l) {
            Line::Quiet => continue,
            Line::Stop => reading.stop = reading.stop.or(Some(l)),
            Line::Other => reading.other = reading.other.or(Some(l)),
        }
        reading.first = reading.first.or(Some(l));
    }
    reading
}

pub(super) fn line(l: &str) -> Line {
    let l = l.trim_end();
    if quiet(l) {
        Line::Quiet
    } else if stop(l) {
        Line::Stop
    } else {
        Line::Other
    }
}

/// A name, a module or a count as the kernels print it, with no space in it.
fn word(s: &str) -> bool {
    !s.is_empty() && !s.contains(char::is_whitespace)
}

fn quiet(l: &str) -> bool {
    l.is_empty()
        // Main.lean, `println! "checked {n} declarations"`.
        || l
            .strip_prefix("checked ")
            .and_then(|n| n.strip_suffix(" declarations"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        // QED's patches of both kernels' Main, before a module's error.
        || l
            .strip_prefix("lean4lean found a problem in ")
            .and_then(|m| m.strip_suffix(':'))
            .is_some_and(word)
        || l
            .strip_prefix("leanchecker found a problem in ")
            .is_some_and(word)
        // Lean's `Lean/Replay.lean`, around the error of each declaration it was replaying.
        || l
            .strip_prefix("uncaught exception: ")
            .unwrap_or(l)
            .strip_prefix("while replaying declaration '")
            .and_then(|n| n.strip_suffix("':"))
            .is_some_and(word)
        || took(l)
}

/// `<module>:<declaration>: lean4lean took <ms>` (`Lean4Lean/Replay.lean`, `addDecl`), with the
/// declaration as `Lean.Declaration.name` writes it.
fn took(l: &str) -> bool {
    let Some((at, ms)) = l.rsplit_once(": lean4lean took ") else {
        return false;
    };
    let Some((module, declaration)) = at.split_once(':') else {
        return false;
    };
    let names = |list: &str| {
        list.strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
            .is_some_and(|l| l.split(", ").all(word))
    };
    let declaration = declaration == "quotDecl"
        || declaration
            .split_once(' ')
            .is_some_and(|(kind, name)| match kind {
                "axiomDecl" | "defnDecl" | "thmDecl" | "opaqueDecl" => word(name),
                "mutualDefnDecl" | "inductDecl" => names(name),
                _ => false,
            });
    word(module) && declaration && !ms.is_empty() && ms.bytes().all(|b| b.is_ascii_digit())
}

/// A whole stop message, on its own (Lean's `leanchecker`), after `uncaught exception: ` (an error
/// that ends the program), or after lean4lean's `at <declaration>: ` (`Lean4Lean/Replay.lean`).
fn stop(l: &str) -> bool {
    let l = l.strip_prefix("uncaught exception: ").unwrap_or(l);
    let message = match l.strip_prefix("at ") {
        // A name with no space ends at the first `: `.
        Some(rest) => match rest.split_once(": ") {
            Some((name, message)) if word(name) => message,
            _ => return false,
        },
        None => l,
    };
    STOPS.contains(&message)
        || UNSUPPORTED.iter().any(|u| {
            message
                .strip_prefix(u)
                .and_then(|c| c.strip_suffix("' reduction"))
                .is_some_and(word)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernels_quiet_lines() {
        for l in [
            "",
            "checked 167 declarations",
            "lean4lean found a problem in Sol2Leaves:",
            "lean4lean found a problem in FormalConjectures.ErdosProblems.«231»:",
            "leanchecker found a problem in QedSubmission",
            "uncaught exception: while replaying declaration 'OMA.b153_c0._proof_1':",
            "while replaying declaration 'Nat.rec':",
            "Sol2Leaves:thmDecl OMA.SumDistinct9.b153_152_149_c0._proof_1: lean4lean took 2826",
            "WalkUnder:defnDecl walk: lean4lean took 1001",
            "M:quotDecl: lean4lean took 1200",
            "M:inductDecl [Foo, Bar]: lean4lean took 1200",
            "M:mutualDefnDecl [f]: lean4lean took 1200",
        ] {
            assert_eq!(line(l), Line::Quiet, "{l}");
        }
    }

    #[test]
    fn a_stop_is_a_whole_message() {
        for l in [
            "at walk_ok._proof_1_1: (kernel) deterministic timeout",
            "uncaught exception: at walk_ok._proof_1_1: (kernel) deterministic timeout",
            "uncaught exception: at Nat.modCore_lt: (kernel) deep recursion detected, use \
             `set_option maxRecDepth <num>` to increase the limit",
            "at T: (kernel) deep recursion: ElimNestedInductive.run.loop",
            "at T: (kernel) lean4lean does not support 'reduceBool T._nativeDecide_1' reduction",
            "at T: (kernel) lean4lean does not support 'reduceNat f'' reduction",
            "(kernel) excessive memory consumption detected",
            "uncaught exception: (kernel) interrupted",
        ] {
            assert_eq!(line(l), Line::Stop, "{l}");
        }
        for l in [
            "at X: (kernel) declaration type mismatch, 'X' has type",
            "at X: (kernel) deterministic timeout, and more",
            "at X: (kernel) deep recursion detected",
            "at a b: (kernel) deterministic timeout",
            "at : (kernel) deterministic timeout",
            "b: (kernel) deterministic timeout",
            "at X: (kernel) unknown constant 'Y: (kernel) deterministic timeout",
            "at X: (kernel) lean4lean does not support 'reduceBool a b' reduction",
            "(kernel) declaration has metavariables 'X'",
            "Invalid constructor Foo.mk",
            "uncaught exception: object file '/w/M.olean' of module M does not exist",
            "INTERNAL PANIC: out of memory",
            "M:thmDecl «a (kernel) interrupted»: lean4lean took 1200",
            "M:thmDecl X: (kernel) declaration has metavariables 'y: lean4lean took 5",
            "Invalid constructor b:thmDecl c: lean4lean took 5",
            "checked declarations",
        ] {
            assert_eq!(line(l), Line::Other, "{l}");
        }
    }

    /// lean4lean's own output, from the production `qed-lean4lean` (61ff34d, sha256 6ef5e1c9…) on
    /// a theorem whose name holds a newline and the text of a stop: the name breaks the line
    /// lean4lean prints, so the stop is not recognized, and the step keeps the rejection.
    #[test]
    fn a_name_that_breaks_a_line_leaves_other_lines() {
        let log = "lean4lean found a problem in Crafted:\nat a»\nat x: (kernel) deterministic \
                   timeout\nb: (kernel) deterministic timeout\n";
        let r = read(log);
        assert_eq!(r.first, Some("at a»"));
        assert_eq!(r.stop, Some("at x: (kernel) deterministic timeout"));
        assert_eq!(r.other, Some("at a»"));
    }
}
