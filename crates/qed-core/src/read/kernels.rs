//! Kernel verdicts, read from `verifications.kernels`
//! (`[{"name", "version", "verdict", "seconds"}]`).

use serde::Serialize;

/// The kernels QED runs, in the order the site shows them, with the names PISA and Lake use.
pub const KERNELS: &[(&str, &str)] = &[
    ("Lean default", "Lean's own kernel, as leanchecker runs it"),
    (
        "Lean paranoid",
        "Lean's kernel with every optional check turned on",
    ),
    ("nanoda", "An independent kernel written in Rust"),
    ("lean4lean", "Lean's kernel reimplemented in Lean"),
    ("con-leche", "An independent kernel bundled with Lean"),
    ("con-ron", "An independent kernel bundled with Lean"),
];

/// What one kernel said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The kernel checked the declarations and accepted them.
    Accepted,
    /// The kernel rejected a declaration.
    Rejected,
    /// The kernel declined: it does not support an axiom the declaration uses (con-leche and
    /// con-ron decline `Lean.ofReduceBool`). A conditional theorem may have these.
    Declined,
    /// The kernel ran but gave no verdict: it crashed or ran out of time or memory. A theorem
    /// with one is not listed.
    NoVerdict,
    /// The kernel was not run.
    NotRun,
}

impl Verdict {
    /// Read a verdict word as the worker, PISA or Lake writes it.
    pub fn parse(word: &str) -> Verdict {
        match word.to_ascii_lowercase().as_str() {
            "accepted" | "accept" | "pass" | "passed" | "ok" => Verdict::Accepted,
            "rejected" | "reject" | "fail" | "failed" | "refused" => Verdict::Rejected,
            "" | "not_run" | "not run" | "skipped" | "pending" | "queued" => Verdict::NotRun,
            "unsupported" | "declined" | "unsupported_axiom" | "declined_axiom" => {
                Verdict::Declined
            }
            _ => Verdict::NoVerdict,
        }
    }
    /// The word the site prints.
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Accepted => "accepted",
            Verdict::Rejected => "rejected",
            Verdict::Declined => "declined",
            Verdict::NoVerdict => "no verdict",
            Verdict::NotRun => "not run",
        }
    }
    /// The CSS class of the square mark.
    pub fn class(self) -> &'static str {
        match self {
            Verdict::Accepted => "acc",
            Verdict::Rejected => "rej",
            Verdict::Declined => "dec",
            Verdict::NoVerdict => "nov",
            Verdict::NotRun => "nr",
        }
    }
}

/// One kernel's result in a verification.
#[derive(Debug, Clone, Serialize)]
pub struct KernelResult {
    pub name: String,
    pub version: Option<String>,
    pub verdict: Verdict,
    /// The word as recorded, e.g. `out_of_memory`.
    pub recorded: String,
    pub seconds: Option<f64>,
    pub reason: Option<String>,
    pub about: &'static str,
}

/// The six kernels of a verification, in [`KERNELS`] order. Kernels the record does not name are
/// `NotRun`; kernels the record names that QED does not know are appended.
pub fn from_json(v: &serde_json::Value) -> Vec<KernelResult> {
    let items: Vec<&serde_json::Value> =
        v.as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let find = |name: &str| {
        items.iter().find(|k| {
            k.get("name")
                .and_then(|n| n.as_str())
                .map(|n| normalise(n) == normalise(name))
                .unwrap_or(false)
        })
    };
    let mut out: Vec<KernelResult> = KERNELS
        .iter()
        .map(|(name, about)| match find(name) {
            Some(k) => result(name, about, k),
            None => KernelResult {
                name: name.to_string(),
                version: None,
                verdict: Verdict::NotRun,
                recorded: String::new(),
                seconds: None,
                reason: None,
                about,
            },
        })
        .collect();
    for k in &items {
        let name = k.get("name").and_then(|n| n.as_str()).unwrap_or("");
        if !KERNELS.iter().any(|(n, _)| normalise(n) == normalise(name)) && !name.is_empty() {
            out.push(result(name, "", k));
        }
    }
    out
}

fn result(name: &str, about: &'static str, k: &serde_json::Value) -> KernelResult {
    let recorded = super::jstr(k, "verdict").unwrap_or_default();
    KernelResult {
        name: name.to_string(),
        version: super::jstr(k, "version"),
        verdict: Verdict::parse(&recorded),
        recorded,
        seconds: super::jf64(k, "seconds"),
        reason: super::jstr(k, "reason"),
        about,
    }
}

fn normalise(name: &str) -> String {
    let n: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    match n.as_str() {
        "lean" | "leankernel" | "leanchecker" | "leandefault" => "leandefault".into(),
        "leancheckerparanoid" | "leanparanoid" | "paranoid" => "leanparanoid".into(),
        "nanodabin" => "nanoda".into(),
        other => other.to_string(),
    }
}

/// How many of the kernels accepted, and whether all six did.
pub fn summary(results: &[KernelResult]) -> (usize, usize, bool) {
    let accepted = results
        .iter()
        .filter(|k| k.verdict == Verdict::Accepted)
        .count();
    let ran = results
        .iter()
        .filter(|k| k.verdict != Verdict::NotRun)
        .count();
    (
        accepted,
        ran,
        accepted == KERNELS.len() && results.len() == KERNELS.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_six_kernels_in_order() {
        let v = serde_json::json!([
            {"name": "nanoda", "verdict": "accepted", "seconds": 1.5},
            {"name": "Lean default", "verdict": "accepted"},
            {"name": "con-ron", "verdict": "out_of_memory"},
            {"name": "lean4lean", "verdict": "rejected"},
        ]);
        let ks = from_json(&v);
        assert_eq!(ks.len(), 6);
        assert_eq!(ks[0].name, "Lean default");
        assert_eq!(ks[0].verdict, Verdict::Accepted);
        assert_eq!(ks[1].verdict, Verdict::NotRun);
        assert_eq!(ks[2].seconds, Some(1.5));
        assert_eq!(ks[3].verdict, Verdict::Rejected);
        assert_eq!(ks[5].verdict, Verdict::NoVerdict);
        assert_eq!(summary(&ks), (2, 4, false));
    }
}
