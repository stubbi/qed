//! Kernel verdicts, read from `verifications.kernels`
//! (`[{"name", "version", "verdict", "seconds", "counts"}]`).
//!
//! The engine names each entry after its step (`kernel:lean-default`, `kernel:lean-4.33.1`,
//! `kernel:nanoda-4.36`) and records whether it counted toward the result; `compare:comparator` is
//! a step, not a kernel. A theorem's own verdicts come from its declaration (`declarations.kernels`,
//! `{step name: "accepted" | "declined"}`, migration 0003): a kernel that declined the
//! declaration's axioms is shown as declined even though its step passed. Theorem queries pass both
//! as `{"run": [...], "declaration": {...}}`.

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
            "" | "not_run" | "not run" | "skipped" | "not_applicable" | "pending" | "queued" => {
                Verdict::NotRun
            }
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
    /// The step the record names, such as `kernel:lean-default-4.36`; empty when it did not run.
    #[serde(skip)]
    pub step: String,
    pub version: Option<String>,
    pub verdict: Verdict,
    /// The word as recorded, e.g. `out_of_memory`.
    pub recorded: String,
    pub seconds: Option<f64>,
    pub reason: Option<String>,
    pub about: &'static str,
    /// False for an advisory kernel, whose verdict is recorded but did not decide the result.
    pub counts: bool,
}

/// Every kernel of a verification: the six of [`KERNELS`] in that order, then every other kernel
/// the record names. Kernels the record does not name are `NotRun`. When a run has two kernels of
/// one kind (the v4.33.1 profile runs Lean's kernel twice: v4.33.1's, counted, and v4.36's,
/// advisory), the counted one takes the slot and the other follows the six under a name with its
/// toolchain, so that no verdict is dropped.
pub fn from_json(v: &serde_json::Value) -> Vec<KernelResult> {
    let (run, declaration) = match v.get("run") {
        Some(run) => (run, v.get("declaration")),
        None => (v, None),
    };
    let items: Vec<&serde_json::Value> = run
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|k| {
                    !k.get("name")
                        .and_then(|n| n.as_str())
                        .is_some_and(|n| n.starts_with("compare:"))
                })
                .collect()
        })
        .unwrap_or_default();
    let counts = |k: &serde_json::Value| k.get("counts").and_then(|c| c.as_bool()) != Some(false);
    let step = |k: &serde_json::Value| {
        k.get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut taken = vec![false; items.len()];
    let mut out: Vec<KernelResult> = KERNELS
        .iter()
        .map(|(name, about)| {
            let mine: Vec<usize> = (0..items.len())
                .filter(|&i| normalise(&step(items[i])) == normalise(name))
                .collect();
            let pick = mine
                .iter()
                .copied()
                .find(|&i| counts(items[i]))
                .or(mine.first().copied());
            match pick {
                Some(i) => {
                    taken[i] = true;
                    result(name, about, items[i])
                }
                None => KernelResult {
                    name: name.to_string(),
                    step: String::new(),
                    version: None,
                    verdict: Verdict::NotRun,
                    recorded: String::new(),
                    seconds: None,
                    reason: None,
                    about,
                    counts: true,
                },
            }
        })
        .collect();
    for (i, k) in items.iter().enumerate() {
        let name = step(k);
        if taken[i] || name.is_empty() {
            continue;
        }
        match KERNELS
            .iter()
            .find(|(n, _)| normalise(n) == normalise(&name))
        {
            Some((kind, about)) => {
                let label = match toolchain_of(&name).or_else(|| super::jstr(k, "version")) {
                    Some(t) => format!("{kind} {t}"),
                    None => format!("{kind} ({})", name.trim_start_matches("kernel:")),
                };
                out.push(result(&label, about, k));
            }
            None => out.push(result(&name, "", k)),
        }
    }
    if let Some(d) = declaration.and_then(|d| d.as_object()) {
        for (step, word) in d {
            let Some(word) = word.as_str() else { continue };
            let target = match out.iter().position(|k| k.step == *step) {
                Some(i) => Some(i),
                None => out
                    .iter()
                    .position(|k| normalise(&k.name) == normalise(step)),
            };
            if let Some(k) = target.map(|i| &mut out[i]) {
                k.verdict = Verdict::parse(word);
                k.recorded = word.to_string();
                k.counts = true;
            }
        }
    }
    out
}

/// The toolchain a kernel step names: `kernel:lean-default-4.36` gives `4.36`.
pub fn toolchain_of(step: &str) -> Option<String> {
    let name = step.strip_prefix("kernel:").unwrap_or(step);
    let i = name
        .split('-')
        .position(|part| part.starts_with(|c: char| c.is_ascii_digit()))?;
    Some(name.split('-').skip(i).collect::<Vec<_>>().join("-"))
}

fn result(name: &str, about: &'static str, k: &serde_json::Value) -> KernelResult {
    let recorded = super::jstr(k, "verdict").unwrap_or_default();
    KernelResult {
        name: name.to_string(),
        step: super::jstr(k, "name").unwrap_or_default(),
        version: super::jstr(k, "version"),
        verdict: Verdict::parse(&recorded),
        recorded,
        seconds: super::jf64(k, "seconds"),
        reason: super::jstr(k, "reason"),
        about,
        counts: k.get("counts").and_then(|c| c.as_bool()) != Some(false),
    }
}

/// A kernel's name as one key, however it is written: `Lean default`, `lean-default`,
/// `kernel:lean-default-4.36` and `leanchecker` are the same kernel.
pub fn normalise(name: &str) -> String {
    // `kernel:lean-default-4.36` and `kernel:lean4lean-4.33.1` name the kernel and its toolchain.
    let name = name.strip_prefix("kernel:").unwrap_or(name);
    let name = name
        .split('-')
        .take_while(|part| !part.starts_with(|c: char| c.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join("-");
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

/// What the kernels of a record say, counted the way the listing rule counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    /// Counted kernels that accepted.
    pub accepted: usize,
    /// Kernels whose verdict counts for the record's Lean version.
    pub counted: usize,
    /// Advisory kernels that ran: their verdicts are recorded and decide nothing.
    pub advisory: usize,
}

impl Tally {
    /// "2 of 2 counted kernels accepted; 4 advisory kernels also ran".
    pub fn sentence(&self) -> String {
        let mut s = format!(
            "{} of {} counted kernels accepted",
            self.accepted, self.counted
        );
        match self.advisory {
            0 => {}
            1 => s.push_str("; 1 advisory kernel also ran"),
            n => s.push_str(&format!("; {n} advisory kernels also ran")),
        }
        s
    }
}

/// Count a record's kernels: counted ones, how many of them accepted, and advisory ones that ran.
pub fn tally(results: &[KernelResult]) -> Tally {
    Tally {
        accepted: results
            .iter()
            .filter(|k| k.counts && k.verdict == Verdict::Accepted)
            .count(),
        counted: results.iter().filter(|k| k.counts).count(),
        advisory: results
            .iter()
            .filter(|k| !k.counts && k.verdict != Verdict::NotRun)
            .count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v4.33.1 counts Lean's kernel and lean4lean; the v4.36 kernels are advisory and never in
    /// the count of accepted kernels.
    #[test]
    fn advisory_kernels_are_not_counted() {
        let v = serde_json::json!([
            {"name": "kernel:lean-4.33.1", "verdict": "ok", "counts": true},
            {"name": "kernel:lean4lean-4.33.1", "verdict": "ok", "counts": true},
            {"name": "kernel:lean-default-4.36", "verdict": "ok", "counts": false},
            {"name": "kernel:lean-paranoid-4.36", "verdict": "ok", "counts": false},
            {"name": "kernel:nanoda-4.36", "verdict": "ok", "counts": false},
            {"name": "kernel:con-leche-4.36", "verdict": "ok", "counts": false},
            {"name": "kernel:con-ron-4.36", "verdict": "ok", "counts": false}
        ]);
        let ks = from_json(&v);
        let t = tally(&ks);
        assert_eq!(
            t,
            Tally {
                accepted: 2,
                counted: 2,
                advisory: 5
            }
        );
        assert_eq!(
            t.sentence(),
            "2 of 2 counted kernels accepted; 5 advisory kernels also ran"
        );
        // Each of the seven kernels has its own verdict: v4.36's Lean kernel is not merged into
        // v4.33.1's.
        assert_eq!(ks.len(), 7);
        assert_eq!((ks[0].name.as_str(), ks[0].counts), ("Lean default", true));
        assert_eq!(ks[0].step, "kernel:lean-4.33.1");
        assert_eq!(
            (ks[6].name.as_str(), ks[6].counts, ks[6].verdict),
            ("Lean default 4.36", false, Verdict::Accepted)
        );
        let rejected = serde_json::json!([
            {"name": "kernel:lean-4.33.1", "verdict": "ok", "counts": true},
            {"name": "kernel:lean-default-4.36", "verdict": "rejected", "counts": false}
        ]);
        let ks = from_json(&rejected);
        assert_eq!(
            ks[6].verdict,
            Verdict::Rejected,
            "an advisory rejection is shown"
        );
        assert_eq!(tally(&ks).advisory, 1);
        // A conditional theorem's own verdicts: the con kernels declined it.
        let d = serde_json::json!({"run": [
            {"name": "kernel:lean-default", "verdict": "ok"}, {"name": "kernel:lean-paranoid", "verdict": "ok"},
            {"name": "kernel:nanoda", "verdict": "ok"}, {"name": "kernel:lean4lean", "verdict": "ok"},
            {"name": "kernel:con-leche", "verdict": "ok"}, {"name": "kernel:con-ron", "verdict": "ok"}],
            "declaration": {"kernel:con-leche": "declined", "kernel:con-ron": "declined"}});
        assert_eq!(
            tally(&from_json(&d)).sentence(),
            "4 of 6 counted kernels accepted"
        );
    }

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
    }

    #[test]
    fn reads_the_engines_step_names_and_a_declarations_own_verdicts() {
        let run = serde_json::json!([
            {"name": "kernel:lean-4.33.1", "verdict": "ok", "counts": true, "version": "4.33.1"},
            {"name": "kernel:lean4lean-4.33.1", "verdict": "ok", "counts": true},
            {"name": "kernel:lean-default-4.36", "verdict": "fault", "counts": false},
            {"name": "kernel:nanoda-4.36", "verdict": "ok", "counts": false},
            {"name": "kernel:con-leche-4.36", "verdict": "ok", "counts": false},
            {"name": "compare:comparator", "verdict": "not_applicable", "counts": false},
        ]);
        let ks = from_json(&run);
        assert_eq!(
            ks.len(),
            7,
            "the comparator is not a kernel; v4.36's Lean kernel has its own entry"
        );
        assert_eq!(
            (ks[6].name.as_str(), ks[6].verdict, ks[6].counts),
            ("Lean default 4.36", Verdict::NoVerdict, false)
        );
        assert_eq!((ks[0].verdict, ks[0].counts), (Verdict::Accepted, true));
        assert_eq!(ks[0].version.as_deref(), Some("4.33.1"));
        assert_eq!(ks[1].verdict, Verdict::NotRun);
        assert_eq!((ks[2].verdict, ks[2].counts), (Verdict::Accepted, false));
        assert_eq!(ks[3].verdict, Verdict::Accepted);
        let six = serde_json::json!({
            "run": [
                {"name": "kernel:lean-default", "verdict": "ok", "counts": true},
                {"name": "kernel:con-ron", "verdict": "ok", "counts": true},
            ],
            "declaration": {"kernel:lean-default": "accepted", "kernel:con-ron": "declined"},
        });
        let ks = from_json(&six);
        assert_eq!(ks[0].verdict, Verdict::Accepted);
        assert_eq!(ks[5].verdict, Verdict::Declined);
        assert_eq!(ks[5].recorded, "declined");
    }
}
