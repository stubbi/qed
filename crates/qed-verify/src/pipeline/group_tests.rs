//! Pairs verified in a group (ADR 0046): each member's attestation is the one it gets alone, apart
//! from times, logs and `outputs.batch`, whatever the other members do.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepVerdict};
use tokio::sync::mpsc::Sender;

use super::graph_tests::{
    Fake, Script, a_module_kernel_rejects, all_exit_0, blanked, environment,
    faults_the_challenges_export, pair, rejects_the_modules, rejects_the_proof, step_of,
    the_export_kernel_runs_out_of_memory,
};
use super::*;
use crate::group::{MemberRun, PairGroup, run_pair_group};

const WINDOW: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_millis(20);

fn the_comparator_says_no(step: &str) -> i32 {
    i32::from(step == "compare:comparator")
}

/// One outcome per member: a pass, three ways to fail, a fault, a pass whose advisory kernel ran
/// out of memory, and two passes whose advisory comparator says no, once with a rejection it
/// names and once without.
const SCRIPTS: [Script; 8] = [
    all_exit_0,
    rejects_the_proof,
    rejects_the_modules,
    faults_the_challenges_export,
    a_module_kernel_rejects,
    the_export_kernel_runs_out_of_memory,
    the_comparator_says_no,
    the_comparator_says_no,
];

/// What member `k`'s comparator prints last: a rejection it names for an even `k`, anything else
/// for an odd one, which is no verdict in a log not known to be complete.
fn comparator_line(k: usize) -> String {
    if k.is_multiple_of(2) {
        format!("error: Challenge and solution theorem statement do not match: member {k}\n")
    } else {
        format!("error: member {k} could not read its input\n")
    }
}

fn fake(places: usize, script: Script) -> Fake {
    Fake {
        places,
        script,
        exports: true,
        replay_fallback: None,
        commands: Mutex::default(),
    }
}

/// Sends each command to the fake of the member whose work directory it names, so that each
/// member ends as its own script says, with its own comparator line. Like the Kubernetes
/// executor, it never knows a log to be complete.
struct ByMember {
    places: usize,
    members: Vec<(PathBuf, Fake, usize)>,
    batch: Batches,
}

/// How [`ByMember`] runs batches.
#[derive(Default, Clone)]
struct Batches {
    /// Its batches share a sandbox, as a batch pod's do.
    shared: bool,
    /// Members whose commands get no outcome of their own from a shared batch, after the
    /// attempt sent a log line.
    no_outcome: Vec<usize>,
    /// The sandbox a batch's steps record; the steps alone record `test`.
    sandbox: &'static str,
}

impl ByMember {
    fn of(&self, cmd: &Command) -> &(PathBuf, Fake, usize) {
        let names = |work: &Path| {
            cmd.ro
                .iter()
                .chain(&cmd.rw)
                .chain(cmd.stdout_to.iter())
                .any(|p| p.starts_with(work))
                || cmd
                    .argv
                    .iter()
                    .any(|a| a.contains(&work.display().to_string()))
        };
        self.members
            .iter()
            .find(|(work, _, _)| names(work))
            .unwrap_or_else(|| panic!("a command that names no member: {:?}", cmd.argv))
    }
}

#[async_trait]
impl Executor for ByMember {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let (_, fake, k) = self.of(&cmd);
        let comparator = step_of(&cmd) == "compare:comparator";
        let mut o = fake.run(cmd, log.clone()).await?;
        if comparator {
            log.send(comparator_line(*k).into_bytes()).await?;
        }
        o.log_incomplete = true;
        Ok(o)
    }
    async fn run_batch(
        &self,
        batch: Vec<crate::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        let mut out = Vec::with_capacity(batch.len());
        for c in batch {
            let (_, _, k) = self.of(&c.cmd);
            if !(self.batch.shared && self.batch.no_outcome.contains(k)) {
                out.push(self.run(c.cmd, c.log).await);
                continue;
            }
            let _ = c.log.send(b"the batch attempt\n".to_vec()).await;
            out.push(if k.is_multiple_of(2) {
                Err(anyhow::anyhow!("the batch pod failed"))
            } else {
                Ok(Outcome {
                    sandbox_error: Some("no time left".into()),
                    ..Default::default()
                })
            });
        }
        out
    }
    fn batches_share_a_sandbox(&self) -> bool {
        self.batch.shared
    }
    fn batch_sandbox(&self) -> String {
        self.batch.sandbox.into()
    }
    fn steps_at_once(&self) -> usize {
        self.places
    }
    fn sandbox(&self) -> String {
        "test".into()
    }
    fn image(&self) -> String {
        "test".into()
    }
    fn host(&self) -> String {
        "test".into()
    }
}

fn reference(env: &Environment) -> Reference {
    Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    }
}

fn context<'a>(
    env: &'a Environment,
    reference: &'a Reference,
    executor: &'a dyn Executor,
    blobs: &'a LocalBlobStore,
    work: PathBuf,
) -> Context<'a> {
    std::fs::create_dir_all(&work).unwrap();
    Context {
        env,
        reference,
        reference_sha256: String::new(),
        executor,
        blobs,
        observer: &NoObserver,
        work,
        run_id: "group-test".into(),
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
        analyzer: &IN_PROCESS,
        modules: None,
    }
}

/// Each script's pair alone, with an executor of its own.
async fn alone(root: &Path, places: usize, scripts: &[Script]) -> Vec<Attestation> {
    let env = environment(root);
    let reference = reference(&env);
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let mut out = Vec::new();
    for (k, script) in scripts.iter().enumerate() {
        let work = root.join(format!("alone-{k}"));
        let executor = ByMember {
            places,
            members: vec![(work.clone(), fake(places, *script), k)],
            batch: Batches::default(),
        };
        let ctx = context(&env, &reference, &executor, &blobs, work);
        out.push(run_pair(&ctx, &pair()).await.unwrap().attestation);
    }
    out
}

/// The same pairs as members of one group, and every command each member's fake ran.
async fn grouped(
    root: &Path,
    places: usize,
    scripts: &[Script],
) -> (Vec<Attestation>, Vec<Vec<Command>>) {
    let batch = Batches {
        sandbox: "test",
        ..Default::default()
    };
    grouped_with(root, places, scripts, batch).await
}

async fn grouped_with(
    root: &Path,
    places: usize,
    scripts: &[Script],
    batch: Batches,
) -> (Vec<Attestation>, Vec<Vec<Command>>) {
    let (runs, commands) = grouped_runs(root, places, scripts, batch).await;
    let attestations = runs
        .into_iter()
        .map(|r| match r {
            MemberRun::Ran(out) => out.unwrap().attestation,
            MemberRun::RunAlone(why) => panic!("a member must run alone: {why}"),
        })
        .collect();
    (attestations, commands)
}

/// What the group gives each member, and every command each member's fake ran.
async fn grouped_runs(
    root: &Path,
    places: usize,
    scripts: &[Script],
    batch: Batches,
) -> (Vec<MemberRun>, Vec<Vec<Command>>) {
    let env = environment(root);
    let reference = reference(&env);
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let works: Vec<PathBuf> = (0..scripts.len())
        .map(|k| root.join(format!("group/m{k}")))
        .collect();
    let inner = ByMember {
        places,
        members: works
            .iter()
            .zip(scripts)
            .enumerate()
            .map(|(k, (w, s))| (w.clone(), fake(places, *s), k))
            .collect(),
        batch,
    };
    let group = PairGroup::new(&inner, scripts.len(), WINDOW, SETTLE, u64::MAX);
    let executors: Vec<_> = (0..scripts.len()).map(|k| group.member(k)).collect();
    let contexts: Vec<Context<'_>> = works
        .iter()
        .zip(&executors)
        .map(|(w, e)| context(&env, &reference, e, &blobs, w.clone()))
        .collect();
    let spec = pair();
    let members: Vec<(&Context<'_>, &PairSpec)> = contexts.iter().map(|c| (c, &spec)).collect();
    let runs = run_pair_group(&group, &members).await;
    drop(contexts);
    drop(executors);
    let commands = inner
        .members
        .into_iter()
        .map(|(_, f, _)| f.commands.into_inner().unwrap())
        .collect();
    (runs, commands)
}

/// The attestation without what differs between two runs of the same pair, and without the
/// batch each step ran in.
fn compared(a: &Attestation) -> serde_json::Value {
    let mut v = blanked(a);
    for s in v["steps"].as_array_mut().unwrap() {
        if let Some(outputs) = s["outputs"].as_object_mut() {
            outputs.remove("batch");
        }
    }
    v
}

async fn members_get_what_they_get_alone(places: usize) {
    let root = tempfile::tempdir().unwrap();
    let solo = alone(root.path(), places, &SCRIPTS).await;
    let (group, _) = grouped(root.path(), places, &SCRIPTS).await;
    let results: Vec<RunResult> = solo.iter().map(|a| a.claim.result).collect();
    assert_eq!(
        results,
        [
            RunResult::Pass,
            RunResult::Fail,
            RunResult::Fail,
            RunResult::Fault,
            RunResult::Fail,
            RunResult::Pass,
            RunResult::Pass,
            RunResult::Pass,
        ],
        "the scripts no longer cover a pass, fails, a fault and advisory faults"
    );
    let comparator = |a: &Attestation| {
        let s = a
            .steps
            .iter()
            .find(|s| s.name == "compare:comparator")
            .unwrap();
        (s.verdict, s.reason.clone())
    };
    assert_eq!(comparator(&solo[6]).0, StepVerdict::Rejected);
    assert!(comparator(&solo[6]).1.contains("member 6"));
    assert_eq!(comparator(&solo[7]).0, StepVerdict::Fault);
    for (k, (alone, member)) in solo.iter().zip(&group).enumerate() {
        assert_eq!(
            compared(member),
            compared(alone),
            "member {k} of the group differs from its run alone"
        );
    }
}

/// If this fails, a pair's attestation depends on the other pairs of its group.
#[tokio::test]
async fn members_with_different_outcomes_get_the_attestation_they_get_alone() {
    members_get_what_they_get_alone(8).await;
}

#[tokio::test]
async fn members_get_what_they_get_alone_with_one_place() {
    members_get_what_they_get_alone(1).await;
}

#[tokio::test]
async fn a_group_of_one_is_a_run_alone() {
    let root = tempfile::tempdir().unwrap();
    let solo = alone(root.path(), 8, &[all_exit_0 as Script]).await;
    let (group, _) = grouped(root.path(), 8, &[all_exit_0 as Script]).await;
    assert_eq!(compared(&group[0]), compared(&solo[0]));
}

/// Every step that ran a command records its batch; trusted steps record none. Members that run
/// in step share their batches.
#[tokio::test]
async fn each_command_step_records_the_batch_it_ran_in() {
    let root = tempfile::tempdir().unwrap();
    let (group, _) = grouped(root.path(), 8, &[all_exit_0 as Script; 3]).await;
    for a in &group {
        assert_eq!(a.claim.result, RunResult::Pass, "{}", a.claim.reason);
        for s in &a.steps {
            let batch = s.outputs.get("batch");
            assert_eq!(
                batch.is_some(),
                s.sandbox != "trusted" && !s.command.is_empty(),
                "{}: {batch:?}",
                s.name
            );
        }
        let build = a.steps.iter().find(|s| s.name == "build:solution").unwrap();
        assert_eq!(build.outputs["batch"]["members"], json!(3), "{build:?}");
    }
    let ids = |name: &str| -> Vec<serde_json::Value> {
        group
            .iter()
            .map(|a| {
                a.steps.iter().find(|s| s.name == name).unwrap().outputs["batch"]["id"].clone()
            })
            .collect()
    };
    let builds = ids("build:solution");
    assert!(builds.iter().all(|id| *id == builds[0]), "{builds:?}");
}

/// Every member's solution is `QedSubmission` and declares the same theorem. Each member's
/// commands name its own work directory and no other member's, so no command sees two solutions.
#[tokio::test]
async fn each_members_commands_name_only_its_own_tree() {
    let root = tempfile::tempdir().unwrap();
    let (_, commands) = grouped(root.path(), 8, &[all_exit_0 as Script; 3]).await;
    let works: Vec<String> = (0..3)
        .map(|k| {
            root.path()
                .join(format!("group/m{k}/"))
                .display()
                .to_string()
        })
        .collect();
    for (k, cmds) in commands.iter().enumerate() {
        assert!(!cmds.is_empty());
        for c in cmds {
            let paths: Vec<String> =
                c.ro.iter()
                    .chain(&c.rw)
                    .chain(&c.scratch)
                    .chain(c.stdout_to.iter())
                    .map(|p| format!("{}/", p.display()))
                    .chain(c.argv.iter().cloned())
                    .chain(c.env.iter().map(|(_, v)| v.clone()))
                    .collect();
            for (j, other) in works.iter().enumerate().filter(|(j, _)| *j != k) {
                assert!(
                    !paths.iter().any(|p| p.contains(other.as_str())),
                    "member {k}'s command names member {j}'s tree: {:?}",
                    c.argv
                );
            }
        }
    }
}

/// Members whose shared batch gave a command no outcome of their own must run again alone, and
/// their runs in the group count for nothing. Every other member's attestation equals that of its
/// pair alone, reasons and log digests included.
#[tokio::test]
async fn members_whose_shared_batch_gave_no_outcome_must_run_alone() {
    let root = tempfile::tempdir().unwrap();
    let solo = alone(root.path(), 8, &SCRIPTS).await;
    let batch = Batches {
        shared: true,
        no_outcome: vec![1, 4, 6, 7],
        sandbox: "test",
    };
    let (runs, _) = grouped_runs(root.path(), 8, &SCRIPTS, batch).await;
    for (k, (alone, run)) in solo.iter().zip(runs).enumerate() {
        match run {
            // Member 5's export kernel runs out of memory, which a shared batch cannot tell from
            // the batch's own.
            MemberRun::RunAlone(why) => assert!([1, 4, 5, 6, 7].contains(&k), "member {k}: {why}"),
            MemberRun::Ran(out) => {
                assert!(![1, 4, 5, 6, 7].contains(&k), "member {k} ran in the group");
                assert_eq!(
                    compared(&out.unwrap().attestation),
                    compared(alone),
                    "member {k} of the group differs from its run alone"
                );
            }
        }
    }
}

/// Review of #268, round 2, L2: a step a batch ran records the batch's sandbox.
#[tokio::test]
async fn a_step_a_batch_ran_records_the_batchs_sandbox() {
    let root = tempfile::tempdir().unwrap();
    let batch = Batches {
        sandbox: "test-batch",
        ..Default::default()
    };
    let (group, _) = grouped_with(root.path(), 8, &[all_exit_0 as Script; 2], batch).await;
    for a in &group {
        for s in &a.steps {
            let expected = if s.sandbox == "trusted" {
                "trusted"
            } else if s.command.is_empty() {
                "test"
            } else {
                "test-batch"
            };
            assert_eq!(s.sandbox, expected, "{}", s.name);
        }
    }
}

/// Review of #343, round 1: the environment record of a run names the library QED takes as given
/// when the run's environment and image are the ones `library_basis::GIVEN` names, so that the
/// basis of its kernels is in what the log seals (ADR 0058), and nothing otherwise.
#[test]
fn the_environment_record_names_a_library_taken_as_given() {
    let root = tempfile::tempdir().unwrap();
    let given = &qed_core::library_basis::GIVEN[0];
    let mut env = environment(root.path());
    let executor = fake(1, all_exit_0);
    let blobs = LocalBlobStore::new(root.path().join("blobs"));
    for (id, digest, named) in [
        (given.environment, given.image_sha256.to_string(), true),
        (given.environment, "c".repeat(64), false),
        ("graph-test", given.image_sha256.to_string(), false),
    ] {
        env.id = id.into();
        env.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{digest}"),
        );
        let reference = reference(&env);
        let ctx = context(
            &env,
            &reference,
            &executor,
            &blobs,
            root.path().join("work"),
        );
        let library = ctx.environment_record("x").library;
        match named {
            true => {
                let l = library.expect("a library taken as given");
                assert_eq!(l.basis, qed_core::library_basis::Basis::Given);
                assert_eq!(l.image, env.images["environment"]);
                assert_eq!(l.decision, qed_core::library_basis::DECISION);
                assert_eq!(l.note, qed_core::library_basis::GUARANTEE);
                assert!(l.valid());
            }
            false => assert_eq!(library, None, "{id} at {digest}"),
        }
    }
}
