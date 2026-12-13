//! Pairs verified in a group (ADR 0046): each member's attestation is the one it gets alone, apart
//! from times, logs and `outputs.batch`, whatever the other members do.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::blob::LocalBlobStore;
use qed_core::run::RunResult;
use tokio::sync::mpsc::Sender;

use super::graph_tests::{
    Fake, Script, a_module_kernel_rejects, all_exit_0, blanked, environment,
    faults_the_challenges_export, pair, rejects_the_modules, rejects_the_proof,
    the_export_kernel_runs_out_of_memory,
};
use super::*;
use crate::group::{PairGroup, run_pair_group};

const WINDOW: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_millis(20);

/// One outcome per member: a pass, three ways to fail, a fault, and a pass whose advisory kernel
/// ran out of memory.
const SCRIPTS: [Script; 6] = [
    all_exit_0,
    rejects_the_proof,
    rejects_the_modules,
    faults_the_challenges_export,
    a_module_kernel_rejects,
    the_export_kernel_runs_out_of_memory,
];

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
/// member ends as its own script says.
struct ByMember {
    places: usize,
    members: Vec<(PathBuf, Fake)>,
}

impl ByMember {
    fn of(&self, cmd: &Command) -> &Fake {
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
        &self
            .members
            .iter()
            .find(|(work, _)| names(work))
            .unwrap_or_else(|| panic!("a command that names no member: {:?}", cmd.argv))
            .1
    }
}

#[async_trait]
impl Executor for ByMember {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.of(&cmd).run(cmd, log).await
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
        let executor = fake(places, *script);
        let ctx = context(
            &env,
            &reference,
            &executor,
            &blobs,
            root.join(format!("alone-{k}")),
        );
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
            .map(|(w, s)| (w.clone(), fake(places, *s)))
            .collect(),
    };
    let group = PairGroup::new(&inner, scripts.len(), WINDOW, SETTLE);
    let executors: Vec<_> = (0..scripts.len()).map(|k| group.member(k)).collect();
    let contexts: Vec<Context<'_>> = works
        .iter()
        .zip(&executors)
        .map(|(w, e)| context(&env, &reference, e, &blobs, w.clone()))
        .collect();
    let spec = pair();
    let members: Vec<(&Context<'_>, &PairSpec)> = contexts.iter().map(|c| (c, &spec)).collect();
    let attestations = run_pair_group(&group, &members)
        .await
        .into_iter()
        .map(|r| r.unwrap().attestation)
        .collect();
    drop(contexts);
    drop(executors);
    let commands = inner
        .members
        .into_iter()
        .map(|(_, f)| f.commands.into_inner().unwrap())
        .collect();
    (attestations, commands)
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
        ],
        "the scripts no longer cover a pass, fails, a fault and an advisory fault"
    );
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
