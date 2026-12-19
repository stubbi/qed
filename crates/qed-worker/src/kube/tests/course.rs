//! A course check on the fake cluster, as the interactive lane runs it (ADR 0055): a standalone
//! source that imports nothing, its steps at the memory its environment measured
//! (`crate::step_memory`) and, for comparison, at `QED_STEP_MEMORY`. The run has production's
//! settings: 10 GiB a step, 20 GiB and 6 steps a run.
//!
//! It needs `QED_TEST_ENV`, a core environment of the verifier image. Under runsc with
//! `QED_FAKE_CLUSTER_CGROUP` each step runs in a cgroup whose `memory.max` is its pod's limit;
//! the test then prints each step's peak and requires that no step was ended for memory. The
//! numbers in the pull request of ADR 0055's lane come from this test.

use std::time::Instant;

use qed_core::blob::LocalBlobStore;
use qed_core::run::RunResult;
use qed_verify::env::{Environment, Reference};
use qed_verify::pipeline::{self, Context, NoObserver};
use qed_verify::spec::Spec;

use super::*;
use crate::step_memory::{Sized, Table};

/// Small course tasks: evaluation, a definition by recursion with a proof by induction, and a
/// structure with proofs by `rfl` and `decide`.
const SOURCES: [(&str, &str); 3] = [
    (
        "eval",
        "-- A first look at Lean: evaluation.\n\n#eval 2 ^ 10\n#eval 7 / 2\n\
         #eval [1, 2, 3].map (· * 2)\n",
    ),
    (
        "induction",
        "-- Lists by recursion, and a proof by induction.\n\n\
         def double : List Nat → List Nat\n  | [] => []\n  | x :: xs => (2 * x) :: double xs\n\n\
         theorem double_length (xs : List Nat) : (double xs).length = xs.length := by\n  \
         induction xs with\n  | nil => rfl\n  | cons x xs ih => simp [double, ih]\n",
    ),
    (
        "structure",
        "structure Point where\n  x : Nat\n  y : Nat\n\n\
         def Point.add (p q : Point) : Point := ⟨p.x + q.x, p.y + q.y⟩\n\n\
         theorem Point.add_x (p q : Point) : (p.add q).x = p.x + q.x := rfl\n\n\
         theorem four : 2 + 2 = 4 := by decide\n",
    ),
];

fn production(s: &mut JobSettings) {
    s.step_memory = "10Gi".into();
    s.run_memory = "20Gi".into();
    s.run_steps = 6;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_course_check_passes_within_the_memory_its_environment_measured() {
    let Some(path) = std::env::var_os("QED_TEST_ENV") else {
        assert!(
            std::env::var_os("QED_FAKE_CLUSTER_RUNSC").is_none(),
            "set QED_TEST_ENV to a core environment from the verifier image"
        );
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let path = Path::new(&path);
    let env = if std::env::var_os("QED_FAKE_CLUSTER_RUNSC").is_some() {
        Environment::load_mounted(path)
    } else {
        Environment::load(path)
    }
    .unwrap();
    let (reference, reference_sha256) = Reference::load(&env.reference).unwrap();
    let mut ro: Vec<PathBuf> = env.mounts();
    ro.push(env.exporter.clone());
    let table = Table::default();
    for (name, lean) in SOURCES {
        let spec = crate::testing::source_spec(&env.toolchain, lean);
        let measured = table
            .for_run(&env.id, &Spec::Source(spec.clone()))
            .unwrap_or_else(|| panic!("{} is not in the measured table", env.id));
        // What the pipeline measured for a step itself (a kernel that does not count), which the
        // table never changes.
        let mut own: Vec<u64> = vec![];
        for memory in [None, Some(measured.clone())] {
            let Some(s) = setup_with(1 << 30, ro.clone(), production) else {
                return;
            };
            let sized = Sized::new(&s.exec, &env.id, memory.clone());
            let blobs_dir = tempfile::tempdir().unwrap();
            let blobs = LocalBlobStore::new(blobs_dir.path());
            let ctx = Context {
                env: &env,
                reference: &reference,
                reference_sha256: reference_sha256.clone(),
                executor: &sized,
                blobs: &blobs,
                observer: &NoObserver,
                work: s.dir.clone(),
                run_id: "kube-course".into(),
                runner: "qed".into(),
                operated_by: "qed".into(),
                keep_exports_up_to: 0,
                limits: Default::default(),
                allow_shared_module_replay: false,
                replay_memory_canary: false,
                stage_codec_canary: false,
                comparator_derive_canary: false,
                warm_placement_canary: false,
                pair_readers_prestage_canary: false,
                library_replay: None,
                modules: None,
                analyzer: &qed_verify::pipeline::IN_PROCESS,
            };
            let started = Instant::now();
            let a = pipeline::run_source(&ctx, &spec, true)
                .await
                .unwrap()
                .attestation;
            let took = started.elapsed();
            for st in &a.steps {
                eprintln!("  {}: {} {}", st.name, st.verdict.as_str(), st.reason);
            }
            assert_eq!(
                a.claim.result,
                RunResult::Pass,
                "{name}: {}",
                a.claim.reason
            );
            let jobs = s.cluster.jobs.lock().unwrap().clone();
            let steps: Vec<Value> = jobs
                .iter()
                .map(FakeCluster::job_value)
                .filter(|j| j["metadata"]["name"].as_str().unwrap().ends_with("-step"))
                .collect();
            let limits: Vec<u64> = steps
                .iter()
                .map(|j| {
                    let limit = &j["spec"]["template"]["spec"]["containers"][0]["resources"]
                        ["limits"]["memory"];
                    spec::bytes(limit.as_str().unwrap()).unwrap()
                })
                .collect();
            // Unsized, a step asks for QED_STEP_MEMORY or what the pipeline measured for it; sized,
            // for its role's memory instead of QED_STEP_MEMORY.
            match &memory {
                None => {
                    assert!(limits.contains(&(10 << 30)), "{name}: {limits:?}");
                    own = limits.iter().copied().filter(|l| *l != 10 << 30).collect();
                }
                Some(sizes) => {
                    for limit in &limits {
                        assert!(
                            sizes.values().any(|m| m == limit) || own.contains(limit),
                            "{name}: {limit} of {sizes:?} and {own:?}"
                        );
                    }
                }
            }
            let peaks = s
                .cluster
                .runsc
                .as_ref()
                .map(|r| r.memory.lock().unwrap().clone())
                .unwrap_or_default();
            let peak = peaks.iter().map(|p| p.peak).max().unwrap_or(0);
            eprintln!(
                "course check {name} in {} with steps at {}: {:.2} s, {} step Jobs, highest \
                 step peak {} MiB",
                env.id,
                match &memory {
                    Some(sizes) => format!("{sizes:?}"),
                    None => "QED_STEP_MEMORY".into(),
                },
                took.as_secs_f64(),
                steps.len(),
                peak >> 20
            );
            for p in &peaks {
                eprintln!(
                    "  step {}: peak {} MiB of {} MiB, {} OOM kills",
                    p.command,
                    p.peak >> 20,
                    p.limit >> 20,
                    p.oom_kills
                );
                assert_eq!(p.oom_kills, 0, "{name}: {p:?}");
            }
            s.exec.finish(&s.dir).await;
        }
    }
}
