//! Refusals: faults that QED's own policy decided from a run's inputs alone (docs/verification.md,
//! "Refusals").
//!
//! A refusal is a fault. It is never a pass or a fail, since QED did not check the proof. The same
//! inputs under the same policy and verifier are refused again, so running them again costs a run
//! and changes nothing. The refusing step names the policy and its version in its output
//! [`OUTPUT`]. The worker records a run's refusal in `input_refusals` with the verifier it ran
//! under. Neither the job's retries nor the fault sweep runs those inputs again under that policy
//! and verifier; under a new one they run once more. A registry capture's refusal ends its row in
//! `registry_package_capture_retries` for good, since the row's build profile names the verify
//! image. Every other fault is retried as before.

use crate::run::{StepRecord, StepVerdict};

/// The step output that marks a refusal. Its value is the policy that refused, with its version,
/// such as [`INPUT_POLICY`].
pub const OUTPUT: &str = "refusal_policy";

/// What a checkout and the packages fetched for it may hold: no compiled Lean file, Lake build
/// directory or trace, or native library, and every fetched package a directory Lake cloned
/// (docs/verification.md, "What a run may bring").
pub const INPUT_POLICY: &str = "qed.input-policy/1";

/// What a registry package capture requires of the import views it observed
/// (`import_coverage::check_package_ordinary_coverage`).
pub const CAPTURE_POLICY: &str = "qed.registry-capture-policy/1";

/// The steps whose refusal decides a run: the trusted checks after each fetch.
const RUN_STEPS: [&str; 2] = ["fetch:source", "fetch:dependencies"];

/// Make `step` a refusal by `policy`: a fault with `reason` and the output [`OUTPUT`].
pub fn refuse(step: &mut StepRecord, policy: &str, reason: String) {
    step.verdict = StepVerdict::Fault;
    step.reason = reason;
    step.outputs.insert(OUTPUT.into(), policy.into());
}

/// The policy that refused at `step`, when the step is a refusal: a fault with [`OUTPUT`].
pub fn of_step(step: &StepRecord) -> Option<&str> {
    if step.verdict != StepVerdict::Fault {
        return None;
    }
    step.outputs.get(OUTPUT)?.as_str()
}

/// The policy that refused a run, when the run's first counted fault is a refusal at one of the
/// fetch steps. `None` for every other run, also for one that faulted for another reason before a
/// refusal could be reached.
pub fn of_run(steps: &[StepRecord]) -> Option<&str> {
    let first = steps
        .iter()
        .find(|s| s.counts && s.verdict == StepVerdict::Fault)?;
    if !RUN_STEPS.contains(&first.name.as_str()) {
        return None;
    }
    of_step(first)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::run::StepKind;

    fn step(name: &str, verdict: StepVerdict) -> StepRecord {
        StepRecord {
            idx: 0,
            name: name.into(),
            kind: StepKind::Fetch,
            command: vec![],
            image: String::new(),
            sandbox: String::new(),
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
    fn only_a_counted_fetch_refusal_that_decides_the_run_refuses_it() {
        let source = step("fetch:source", StepVerdict::Ok);
        let mut deps = step("fetch:dependencies", StepVerdict::Ok);
        assert_eq!(of_run(&[source.clone(), deps.clone()]), None);
        // The dependency scan of a ProofWidgets checkout: its widget lock file has a `.trace` name.
        refuse(
            &mut deps,
            INPUT_POLICY,
            ".lake/packages/proofwidgets/widget/package-lock.json.trace is a Lake build trace"
                .into(),
        );
        assert_eq!(deps.verdict, StepVerdict::Fault);
        assert_eq!(of_step(&deps), Some(INPUT_POLICY));
        assert_eq!(of_run(&[source.clone(), deps.clone()]), Some(INPUT_POLICY));
        // A fault that came first decides: the refusal was not reached by that run.
        let network = step("fetch:source", StepVerdict::Fault);
        assert_eq!(of_run(&[network, deps.clone()]), None);
        // A step that does not count, or that is no fetch, never refuses a run.
        let mut uncounted = deps.clone();
        uncounted.counts = false;
        assert_eq!(of_run(&[source.clone(), uncounted]), None);
        let mut build = deps.clone();
        build.name = "build:project".into();
        assert_eq!(of_run(&[source, build]), None);
        // The marker on a step that did not fault is no refusal.
        deps.verdict = StepVerdict::Ok;
        assert_eq!(of_step(&deps), None);
    }
}
