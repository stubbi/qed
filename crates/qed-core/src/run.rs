//! A verification run and its steps, as the attestation, the database and the site show them.
//!
//! A run is a sequence of steps, like a CI run: fetch the sources, build, export, one step per
//! kernel, the axiom and statement analysis, the comparator for pairs, the seal. Every step records
//! what ran (the command line and the image digest), when, how it ended, what it cost and where
//! its full log is. These types are public: the web agent reads them from the database and from
//! attestations, so their JSON shape is stable and documented in `docs/schema-changes.md`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a step is for. Kept small on purpose: the site groups steps by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// Bring sources and inputs into the run (git, the source's files, dependency fetch).
    Fetch,
    /// Run Lean or Lake on untrusted code.
    Build,
    /// Write the compiled environment as an NDJSON export.
    Export,
    /// QED's own reading of an export: declarations, axioms, statement hashes, the pair check.
    Analyze,
    /// One kernel replaying an export (or, for older toolchains, a compiled module).
    Kernel,
    /// `lake comparator` on a challenge and a solution export.
    Compare,
    /// Assemble and seal the attestation.
    Seal,
}

/// How a step ended. Only `Ok` lets a run pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepVerdict {
    /// The step did its job: the build succeeded, the kernel accepted, the analysis found nothing wrong.
    Ok,
    /// A checker examined the input and said no: a kernel rejected it, the statement differs, a
    /// forbidden axiom is used, the code does not compile.
    Rejected,
    /// The step did not reach a verdict: time or memory limit, a crash, a kernel that could not run,
    /// an infrastructure error. Says nothing about the proof.
    Fault,
    /// Not run, because an earlier step already decided the run.
    Skipped,
    /// Not part of this run's configuration, with the reason in `reason` (for example a kernel that
    /// does not support the toolchain, measured). Never counts as a pass of that check.
    NotApplicable,
}

impl StepVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            StepVerdict::Ok => "ok",
            StepVerdict::Rejected => "rejected",
            StepVerdict::Fault => "fault",
            StepVerdict::Skipped => "skipped",
            StepVerdict::NotApplicable => "not_applicable",
        }
    }
}

/// Where a step's log is, and what it held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRef {
    /// SHA-256 of the stored log object; it is also its address in the blob store (`sha256/<hex>`).
    pub sha256: String,
    /// Bytes the step wrote, in all.
    pub bytes: u64,
    /// Bytes stored. Smaller than `bytes` only when the log was cut at the cap.
    pub stored_bytes: u64,
    /// True when the stored log was cut; it then holds an explicit `[qed: … bytes dropped …]` marker.
    pub truncated: bool,
    /// SHA-256 of everything the step wrote, before any cut.
    pub stream_sha256: String,
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    /// Position in the run, from 0.
    pub idx: u32,
    /// Stable name, e.g. `build:solution`, `kernel:nanoda`, `analyze`, `compare:comparator`.
    pub name: String,
    pub kind: StepKind,
    /// The command line as run, one argument per item. Never holds a secret.
    pub command: Vec<String>,
    /// The container image, by digest (`registry/name@sha256:…`), or `local:<sha256 of the binary>`
    /// for a local run.
    pub image: String,
    /// How the step was isolated: `pod:gvisor`, `bwrap`, `none`.
    pub sandbox: String,
    /// RFC 3339, UTC, seconds.
    pub started_at: String,
    pub finished_at: String,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub peak_memory_bytes: u64,
    /// The process's exit code; `None` when it was killed by a signal or never started.
    pub exit_code: Option<i32>,
    /// The signal that ended it, if any.
    pub signal: Option<i32>,
    pub verdict: StepVerdict,
    /// False for a check recorded for the reader that does not decide the run: a kernel from
    /// another toolchain whose built-in definitions differ from this toolchain's (measured, see
    /// `docs/verification.md`). Its verdict is shown, and compared with witnesses, but a pass never
    /// rests on it and a rejection by it alone does not fail the run.
    #[serde(default = "yes")]
    pub counts: bool,
    /// Empty on `Ok`. Otherwise what decided the verdict, in one line, for people.
    pub reason: String,
    pub log: Option<LogRef>,
    /// What the step produced: values later steps or witnesses compare (`export_sha256`,
    /// `export_bytes`, `olean_sha256`, `declarations_sha256`; witnesses compare the keys that end in
    /// `sha256`), and display data no check reads (`fetch:source`'s `lake_package`). Sealed with
    /// the rest of the attestation. Strings and integers only.
    pub outputs: BTreeMap<String, Value>,
}

fn yes() -> bool {
    true
}

/// The state of a step while its run is live (the `run_steps` table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Running,
    Done,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Running => "running",
            StepState::Done => "done",
        }
    }
}

/// The result of a whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunResult {
    Pass,
    Fail,
    Fault,
}

impl RunResult {
    pub fn as_str(self) -> &'static str {
        match self {
            RunResult::Pass => "pass",
            RunResult::Fail => "fail",
            RunResult::Fault => "fault",
        }
    }

    /// The result the steps imply: a pass only when every step that counts is `Ok`; a fail when a
    /// checker rejected something; otherwise a fault. `NotApplicable` steps do not count either way:
    /// they are recorded so the reader sees which checks this configuration lacks.
    /// Steps with `counts: false` are left out the same way.
    pub fn of_steps(steps: &[StepRecord]) -> RunResult {
        let counted = steps
            .iter()
            .filter(|s| s.counts && !matches!(s.verdict, StepVerdict::NotApplicable));
        let mut any = false;
        let mut fault = false;
        for s in counted {
            any = true;
            match s.verdict {
                StepVerdict::Rejected => return RunResult::Fail,
                StepVerdict::Fault | StepVerdict::Skipped => fault = true,
                _ => {}
            }
        }
        if !any || fault {
            RunResult::Fault
        } else {
            RunResult::Pass
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str, verdict: StepVerdict) -> StepRecord {
        StepRecord {
            idx: 0,
            name: name.into(),
            kind: StepKind::Kernel,
            command: vec![],
            image: String::new(),
            sandbox: "none".into(),
            started_at: String::new(),
            finished_at: String::new(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: Some(0),
            signal: None,
            verdict,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: BTreeMap::new(),
        }
    }

    #[test]
    fn a_run_passes_only_when_every_counted_step_is_ok() {
        use StepVerdict::*;
        assert_eq!(
            RunResult::of_steps(&[step("a", Ok), step("b", Ok)]),
            RunResult::Pass
        );
        assert_eq!(
            RunResult::of_steps(&[step("a", Ok), step("b", NotApplicable)]),
            RunResult::Pass
        );
        assert_eq!(
            RunResult::of_steps(&[step("a", Ok), step("b", Fault)]),
            RunResult::Fault
        );
        assert_eq!(
            RunResult::of_steps(&[step("a", Fault), step("b", Rejected)]),
            RunResult::Fail
        );
        assert_eq!(
            RunResult::of_steps(&[step("a", Ok), step("b", Skipped)]),
            RunResult::Fault
        );
        assert_eq!(RunResult::of_steps(&[]), RunResult::Fault);
        assert_eq!(
            RunResult::of_steps(&[step("a", NotApplicable)]),
            RunResult::Fault
        );
        let mut advisory = step("b", Rejected);
        advisory.counts = false;
        assert_eq!(
            RunResult::of_steps(&[step("a", Ok), advisory]),
            RunResult::Pass
        );
    }
}
