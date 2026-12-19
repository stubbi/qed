//! The replay of a library image's own modules (ADR 0048): what a run in a library environment
//! names so that its declarations are judged with its counted kernels.
//!
//! A library image is replayed root by root. Each root's record (`qed.library-replay/v3`, written
//! by `qed_verify::pipeline::run_library_root`) says which modules it covered and what every step
//! did. Once passing records cover every module of the image and no record failed, the worker seals
//! a replay set (`qed.library-replay-set/v1`) that lists them. A run's attestation names that set
//! ([`LibraryReplayRef`]), and `crate::listing` counts the run's kernels only when the set was
//! replayed by the same kernel binaries on the same image.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{self, CanonicalError};

/// The record of one root. Version 2 adds the attempt and the interruptions before it, version 3
/// the memory a step of the attempt could run with (`memory_bytes`).
pub const RECORD_SCHEMA: &str = "qed.library-replay/v3";
/// The sealed list of passing roots that covers a whole image.
pub const SET_SCHEMA: &str = "qed.library-replay-set/v1";
/// What binds a replay to the programs that checked it (`qed_verify::library_replay`).
pub const KERNELS_SCHEMA: &str = "qed.library-replay-kernels/v1";

/// One passing root of a set: its name, the SHA-256 of the modules it covered, and the SHA-256 of
/// its record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRecord {
    pub root: String,
    pub modules_sha256: String,
    pub record_sha256: String,
}

/// Passing roots that together cover every module of one library image, replayed by one kernel
/// profile. Immutable: a later set for the same image and kernels is a new record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryReplaySet {
    pub schema: String,
    pub environment: String,
    /// The library image with its digest, as `environment.images["environment"]` names it.
    pub image: String,
    pub kernel_profile: String,
    pub kernels_sha256: String,
    /// Each counted module kernel's name with the SHA-256 of its binary.
    pub kernels: BTreeMap<String, String>,
    /// Every module of the image: how many, and the SHA-256 of their sorted names.
    pub modules: u64,
    pub modules_sha256: String,
    /// Sorted by root.
    pub records: Vec<SetRecord>,
}

impl LibraryReplaySet {
    pub fn sha256(&self) -> Result<String, CanonicalError> {
        canonical::sha256_of_serializable(self)
    }

    /// What a run's attestation says of this set.
    pub fn reference(&self) -> Result<LibraryReplayRef, CanonicalError> {
        Ok(LibraryReplayRef {
            schema: SET_SCHEMA.into(),
            set_sha256: self.sha256()?,
            image: self.image.clone(),
            kernel_profile: self.kernel_profile.clone(),
            kernels_sha256: self.kernels_sha256.clone(),
            kernels: self.kernels.clone(),
            modules: self.modules,
            modules_sha256: self.modules_sha256.clone(),
        })
    }
}

/// The replay set a run rests on, in its attestation: the run took the library's compiled modules
/// from an image whose every module the same counted kernels replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryReplayRef {
    pub schema: String,
    /// SHA-256 of the set's canonical JSON, under which the blob store keeps it.
    pub set_sha256: String,
    pub image: String,
    pub kernel_profile: String,
    pub kernels_sha256: String,
    pub kernels: BTreeMap<String, String>,
    pub modules: u64,
    pub modules_sha256: String,
}

impl LibraryReplayRef {
    /// Well formed: the schema, lowercase SHA-256 digests, an image pinned by digest, at least one
    /// kernel, at least one module.
    pub fn valid(&self) -> bool {
        self.schema == SET_SCHEMA
            && is_sha256(&self.set_sha256)
            && is_sha256(&self.kernels_sha256)
            && is_sha256(&self.modules_sha256)
            && image_sha256(&self.image).is_some()
            && !self.kernel_profile.is_empty()
            && !self.kernels.is_empty()
            && self
                .kernels
                .iter()
                .all(|(name, sha)| !name.is_empty() && is_sha256(sha))
            && self.modules > 0
    }
}

/// The SHA-256 digest of an image reference pinned by digest (`name@sha256:<hex>`).
pub fn image_sha256(image: &str) -> Option<&str> {
    let (name, digest) = image.split_once("@sha256:")?;
    (!name.is_empty() && is_sha256(digest)).then_some(digest)
}

/// Lowercase hexadecimal SHA-256.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// SHA-256 of the canonical JSON array of module names, sorted and without repeats: the identity
/// of a set of modules.
pub fn modules_sha256(modules: &[String]) -> String {
    let mut sorted: Vec<&str> = modules.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    canonical::sha256_of_serializable(&sorted).expect("a list of strings serializes")
}

/// What a root's row says of it, for [`cover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootOutcome {
    pub root: String,
    pub modules_sha256: String,
    pub modules: Vec<String>,
    /// `running`, `waiting`, `pass`, `fail` or `fault`.
    pub state: String,
    pub record_sha256: Option<String>,
}

/// The passing roots that cover every one of `modules`, sorted, or `None` when some module has no
/// passing root or any root failed. A failed root is a counted kernel or check that rejected a
/// module of the image: no run in it lists, whatever else passed.
pub fn cover(outcomes: &[RootOutcome], modules: &[String]) -> Option<Vec<SetRecord>> {
    if outcomes.iter().any(|o| o.state == "fail") {
        return None;
    }
    let passed: Vec<&RootOutcome> = outcomes.iter().filter(|o| o.state == "pass").collect();
    let covered: std::collections::BTreeSet<&str> = passed
        .iter()
        .flat_map(|o| o.modules.iter().map(String::as_str))
        .collect();
    if modules.is_empty() || !modules.iter().all(|m| covered.contains(m.as_str())) {
        return None;
    }
    let mut records: Vec<SetRecord> = passed
        .iter()
        .map(|o| {
            Some(SetRecord {
                root: o.root.clone(),
                modules_sha256: o.modules_sha256.clone(),
                record_sha256: o.record_sha256.clone()?,
            })
        })
        .collect::<Option<_>>()?;
    records.sort();
    Some(records)
}

/// What ended a step that faulted for want of a resource, as its record shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    /// The container was killed for its memory limit (`out_of_memory_limit_bytes`).
    Memory,
    /// Exit code 128 with no signal: the container runtime's internal error code, which runsc
    /// 20261012.0 also gives a memory kill under the systemd cgroup driver (ADR 0048, decision 2).
    #[serde(rename = "exit_128")]
    Exit128,
    /// The step's time limit.
    Time,
}

impl Resource {
    pub fn as_str(self) -> &'static str {
        match self {
            Resource::Memory => "memory",
            Resource::Exit128 => "exit_128",
            Resource::Time => "time",
        }
    }
}

/// One run of a step in the cluster: the memory it had and how its container ended
/// (`kubernetes_timing.attempts`). A step that used all of its memory runs a second time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepRun {
    pub memory_limit_bytes: u64,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub out_of_memory: Option<bool>,
    pub timed_out: Option<bool>,
    /// The container's own run time, in milliseconds, when the runtime reported it.
    pub container_wall_ms: Option<u64>,
}

/// How one step of a root's record ended: numbers and QED's own step names, no log text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepEvidence {
    /// `check:modules`, or `kernel:<name>` for a counted kernel.
    pub name: String,
    /// `ok`, `rejected` or `fault`.
    pub verdict: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub wall_ms: Option<u64>,
    /// The most resident memory measured, when the executor measured it; Kubernetes gives none.
    pub peak_memory_bytes: Option<u64>,
    /// `shared` or `per-module`, for a kernel step.
    pub module_replay_mode: Option<String>,
    /// What ended a fault for want of a resource; null for any other ending.
    pub resource: Option<Resource>,
    /// Each run of the step in the cluster, in order.
    pub runs: Vec<StepRun>,
}

/// What a root's record (`qed.library-replay/v2` or later) says of its last attempt, read
/// without trusting its shape: a field it lacks is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RootEvidence {
    pub attempt: Option<u32>,
    /// `shared` or `per-module`.
    pub mode: Option<String>,
    pub modules: Option<u64>,
    pub targets: Option<u64>,
    /// The most a step of the attempt could use (`memory_bytes`, version 3 on).
    pub memory_bytes: Option<u64>,
    /// The memory a step asked for that the cluster had no room for, once the root had no
    /// interruption left to wait with (`refused_memory_bytes`).
    pub refused_memory_bytes: Option<u64>,
    /// The steps the cluster had no room for (`refused_steps`).
    pub refused_steps: Vec<String>,
    /// The steps that ran, in order: every step but those skipped or not applicable.
    pub steps: Vec<StepEvidence>,
}

impl RootEvidence {
    /// The evidence of `record`, or `None` when it has no steps, as the record of an abandoned
    /// root or of an error on QED's own side has none.
    pub fn of(record: &Value) -> Option<RootEvidence> {
        let steps = record.get("steps")?.as_array()?;
        let u64_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        let i32_of = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_i64)
                .and_then(|n| i32::try_from(n).ok())
        };
        let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let steps = steps
            .iter()
            .filter_map(|step| {
                let verdict = str_of(step, "verdict")?;
                if matches!(verdict.as_str(), "skipped" | "not_applicable") {
                    return None;
                }
                let outputs = step.get("outputs").cloned().unwrap_or(Value::Null);
                let timing = outputs.get("kubernetes_timing");
                let runs: Vec<StepRun> = timing
                    .and_then(|t| t.get("attempts"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|r| StepRun {
                                memory_limit_bytes: u64_of(r, "memory_limit_bytes").unwrap_or(0),
                                exit_code: i32_of(r, "job_exit_code"),
                                signal: i32_of(r, "job_signal"),
                                out_of_memory: r.get("job_out_of_memory").and_then(Value::as_bool),
                                timed_out: r.get("job_timed_out").and_then(Value::as_bool),
                                container_wall_ms: u64_of(r, "container_wall_ms"),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let exit_code = i32_of(step, "exit_code");
                let signal = i32_of(step, "signal");
                let last = runs.last();
                let resource = if verdict != "fault" {
                    None
                } else if outputs.get("out_of_memory_limit_bytes").is_some()
                    || last.is_some_and(|r| r.out_of_memory == Some(true))
                {
                    Some(Resource::Memory)
                } else if last.is_some_and(|r| r.timed_out == Some(true))
                    || str_of(step, "reason").is_some_and(|r| r.starts_with("time limit:"))
                {
                    Some(Resource::Time)
                } else if exit_code == Some(128) && signal.is_none() {
                    Some(Resource::Exit128)
                } else {
                    None
                };
                let peak = u64_of(step, "peak_memory_bytes")
                    .filter(|p| *p > 0)
                    .or_else(|| timing.and_then(|t| u64_of(t, "peak_memory_bytes")));
                Some(StepEvidence {
                    name: str_of(step, "name")?,
                    verdict,
                    exit_code,
                    signal,
                    wall_ms: u64_of(step, "wall_ms"),
                    peak_memory_bytes: peak,
                    module_replay_mode: str_of(&outputs, "module_replay_mode"),
                    resource,
                    runs,
                })
            })
            .collect();
        let count = |k: &str| {
            record
                .get(k)
                .and_then(Value::as_array)
                .map(|a| a.len() as u64)
        };
        Some(RootEvidence {
            attempt: u64_of(record, "attempt").and_then(|n| u32::try_from(n).ok()),
            mode: str_of(record, "mode"),
            modules: count("modules"),
            targets: count("targets"),
            memory_bytes: u64_of(record, "memory_bytes"),
            refused_memory_bytes: u64_of(record, "refused_memory_bytes"),
            refused_steps: record
                .get("refused_steps")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|n| n.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            steps,
        })
    }

    /// Whether the attempt faulted only for want of memory or time: a step faulted, and every step
    /// that faulted ran out of memory, ended with exit code 128 or reached its time limit, or was
    /// a step the cluster had no room for at the memory it asked for (`refused_memory_bytes` and
    /// `refused_steps`). Fewer modules in a step need less of both, so the worker may split such a
    /// root (ADR 0048, decision 8). Any other fault, such as a kernel's exit 1 without a verdict,
    /// is not one, also beside a refusal, and neither is an attempt in which a step rejected.
    pub fn resource_fault(&self) -> bool {
        let refused = |s: &StepEvidence| {
            self.refused_memory_bytes.is_some() && self.refused_steps.contains(&s.name)
        };
        let mut faults = self
            .steps
            .iter()
            .filter(|s| s.verdict == "fault")
            .peekable();
        faults.peek().is_some()
            && faults.all(|s| s.resource.is_some() || refused(s))
            && self.steps.iter().all(|s| s.verdict != "rejected")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn outcome(root: &str, modules: &[&str], state: &str) -> RootOutcome {
        let modules: Vec<String> = modules.iter().map(|m| m.to_string()).collect();
        RootOutcome {
            root: root.into(),
            modules_sha256: modules_sha256(&modules),
            modules,
            state: state.into(),
            record_sha256: matches!(state, "pass" | "fail" | "fault").then(|| "e".repeat(64)),
        }
    }

    #[test]
    fn a_set_needs_every_module_passed_and_no_failure() {
        let all: Vec<String> = ["A", "B", "C"].iter().map(|m| m.to_string()).collect();
        let ab = outcome("A..B", &["A", "B"], "pass");
        let c = outcome("C", &["C"], "pass");
        let covered = cover(&[c.clone(), ab.clone()], &all).unwrap();
        assert_eq!(
            covered.iter().map(|r| r.root.as_str()).collect::<Vec<_>>(),
            ["A..B", "C"]
        );
        for missing in ["running", "waiting", "fault"] {
            let c = outcome("C", &["C"], missing);
            assert!(cover(&[ab.clone(), c], &all).is_none(), "{missing}");
        }
        // Another split of the same modules may cover what a fault left out.
        let c_alone = outcome("=C", &["C"], "pass");
        assert!(cover(&[ab.clone(), outcome("C", &["C"], "fault"), c_alone], &all).is_some());
        // One rejection anywhere blocks the set.
        let failed = outcome("Z", &["Z"], "fail");
        assert!(cover(&[ab.clone(), c.clone(), failed], &all).is_none());
        assert!(cover(&[ab, c], &[]).is_none());
    }

    pub fn set() -> LibraryReplaySet {
        LibraryReplaySet {
            schema: SET_SCHEMA.into(),
            environment: "v4.33.1-fc-9097e2f9".into(),
            image: format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64)),
            kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
            kernels_sha256: "b".repeat(64),
            kernels: BTreeMap::from([
                ("lean-4.33.1".to_string(), "c".repeat(64)),
                ("lean4lean-4.33.1".to_string(), "d".repeat(64)),
            ]),
            modules: 2,
            modules_sha256: modules_sha256(&["B".into(), "A".into()]),
            records: vec![SetRecord {
                root: "A..B".into(),
                modules_sha256: modules_sha256(&["A".into(), "B".into()]),
                record_sha256: "e".repeat(64),
            }],
        }
    }

    #[test]
    fn a_set_names_itself_by_its_digest() {
        let s = set();
        let r = s.reference().unwrap();
        assert!(r.valid());
        assert_eq!(r.set_sha256, s.sha256().unwrap());
        let mut other = s.clone();
        other.records[0].record_sha256 = "f".repeat(64);
        assert_ne!(other.sha256().unwrap(), r.set_sha256);
    }

    #[test]
    fn a_reference_must_pin_everything_it_names() {
        let good = set().reference().unwrap();
        let broken: [fn(&mut LibraryReplayRef); 7] = [
            |r| r.schema = "qed.library-replay-set/v0".into(),
            |r| r.set_sha256 = "A".repeat(64),
            |r| r.image = "ghcr.io/stubbi/qed-env:latest".into(),
            |r| r.kernels.clear(),
            |r| {
                r.kernels.insert("lean".into(), "missing".into());
            },
            |r| r.modules = 0,
            |r| r.kernel_profile.clear(),
        ];
        for b in broken {
            let mut r = good.clone();
            b(&mut r);
            assert!(!r.valid(), "{r:?}");
        }
    }

    /// A step as `qed-verify` records it, with the Kubernetes executor's runs.
    fn step(name: &str, verdict: &str, exit: Option<i32>, runs: &[(u64, Option<i32>)]) -> Value {
        let attempts: Vec<Value> = runs
            .iter()
            .map(|(gib, code)| {
                serde_json::json!({"memory_limit_bytes": gib << 30, "total_elapsed_ms": 1,
                    "job_exit_code": code, "job_signal": null, "job_timed_out": false,
                    "job_out_of_memory": false, "container_wall_ms": 60000})
            })
            .collect();
        serde_json::json!({"idx": 0, "name": name, "verdict": verdict, "exit_code": exit,
            "signal": null, "wall_ms": 90000, "peak_memory_bytes": 0, "reason": "",
            "outputs": {"module_replay_mode": "shared",
                        "kubernetes_timing": {"attempts": attempts, "cpu_ms": null,
                                              "peak_memory_bytes": null}}})
    }

    fn root_record(steps: Vec<Value>) -> Value {
        serde_json::json!({"schema": RECORD_SCHEMA, "mode": "shared", "attempt": 2,
            "memory_bytes": 16u64 << 30, "modules": ["A", "B", "C"], "targets": ["A", "B"],
            "steps": steps})
    }

    /// The root of 15 Dec 2026: lean's kernel step ended with 128 at 10 GiB and again at 16 GiB.
    #[test]
    fn a_record_shows_each_run_of_a_step_and_what_ended_it() {
        let record = root_record(vec![
            serde_json::json!({"name": "check:library-parts", "verdict": "ok", "outputs": {}}),
            step("check:modules", "ok", Some(0), &[(10, Some(0))]),
            step(
                "kernel:lean",
                "fault",
                Some(128),
                &[(10, Some(128)), (16, Some(128))],
            ),
            step("kernel:lean4lean", "skipped", None, &[]),
        ]);
        let e = RootEvidence::of(&record).unwrap();
        assert_eq!(
            (
                e.attempt,
                e.mode.as_deref(),
                e.modules,
                e.targets,
                e.memory_bytes
            ),
            (Some(2), Some("shared"), Some(3), Some(2), Some(16 << 30))
        );
        let names: Vec<&str> = e.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["check:library-parts", "check:modules", "kernel:lean"]
        );
        let k = &e.steps[2];
        assert_eq!(k.resource, Some(Resource::Exit128));
        assert_eq!(k.peak_memory_bytes, None, "Kubernetes measures no peak");
        let limits: Vec<u64> = k.runs.iter().map(|r| r.memory_limit_bytes >> 30).collect();
        assert_eq!(limits, [10, 16]);
        assert_eq!(k.runs[1].exit_code, Some(128));
        assert!(e.resource_fault());
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["steps"][2]["resource"], "exit_128");
    }

    #[test]
    fn only_memory_and_time_are_resource_faults() {
        let mut oom = step("kernel:lean", "fault", None, &[(20, None)]);
        oom["outputs"]["out_of_memory_limit_bytes"] = serde_json::json!(20u64 << 30);
        let mut time = step("kernel:lean4lean", "fault", None, &[(10, None)]);
        time["reason"] = serde_json::json!("time limit: the step did not finish within 1800s");
        let e = RootEvidence::of(&root_record(vec![oom.clone(), time.clone()])).unwrap();
        assert_eq!(e.steps[0].resource, Some(Resource::Memory));
        assert_eq!(e.steps[1].resource, Some(Resource::Time));
        assert!(e.resource_fault());
        // An exit 1 without a verdict, or a fault that is anything else, is no resource fault.
        let crash = step("kernel:lean", "fault", Some(1), &[(10, Some(1))]);
        assert!(
            !RootEvidence::of(&root_record(vec![oom.clone(), crash]))
                .unwrap()
                .resource_fault()
        );
        let mut setup = step("kernel:lean", "fault", None, &[]);
        setup["reason"] = serde_json::json!("the step could not be run: no such image");
        assert!(
            !RootEvidence::of(&root_record(vec![setup]))
                .unwrap()
                .resource_fault()
        );
        // Steps the cluster had no room for, at the memory the attempt asked for, are want of
        // memory; a crash beside them is the step's own and is not.
        let mut refused = step("kernel:lean4lean", "fault", None, &[]);
        refused["reason"] =
            serde_json::json!("the step could not be run: no node had room for the step's pod");
        let with = |steps: Vec<Value>, names: &[&str]| {
            let mut r = root_record(steps);
            r["refused_memory_bytes"] = serde_json::json!(20u64 << 30);
            r["refused_steps"] = serde_json::json!(names);
            RootEvidence::of(&r).unwrap()
        };
        let ok = step("check:modules", "ok", Some(0), &[(10, Some(0))]);
        let e = with(vec![ok.clone(), refused.clone()], &["kernel:lean4lean"]);
        assert_eq!(e.refused_memory_bytes, Some(20 << 30));
        assert!(e.resource_fault());
        let crash = step("kernel:lean", "fault", Some(1), &[(20, Some(1))]);
        assert!(
            !with(vec![crash.clone(), refused.clone()], &["kernel:lean4lean"]).resource_fault(),
            "a crash before the refusal is no want of memory"
        );
        assert!(
            !with(vec![refused.clone(), crash], &["kernel:lean4lean"]).resource_fault(),
            "nor beside it"
        );
        assert!(
            !with(vec![ok, refused], &[]).resource_fault(),
            "a refusal names its steps"
        );
        // A pass, or a fail, has no fault to split for.
        let ok = step("kernel:lean", "ok", Some(0), &[(10, Some(0))]);
        assert!(
            !RootEvidence::of(&root_record(vec![ok]))
                .unwrap()
                .resource_fault()
        );
        let rejected = step("kernel:lean", "rejected", Some(1), &[(10, Some(1))]);
        assert!(
            !RootEvidence::of(&root_record(vec![rejected, oom]))
                .unwrap()
                .resource_fault()
        );
        // A record without steps (an abandoned root, an error on QED's side) gives none.
        assert_eq!(RootEvidence::of(&serde_json::json!({})), None);
        assert_eq!(
            RootEvidence::of(&serde_json::json!({"schema": "qed.library-replay-error/v1"})),
            None
        );
    }

    #[test]
    fn modules_are_named_as_a_sorted_set() {
        let a = modules_sha256(&["Mathlib.B".into(), "Mathlib.A".into(), "Mathlib.A".into()]);
        assert_eq!(a, modules_sha256(&["Mathlib.A".into(), "Mathlib.B".into()]));
        assert_ne!(a, modules_sha256(&["Mathlib.A".into()]));
    }
}
