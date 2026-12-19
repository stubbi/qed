//! Refusals by the input policy (`qed_core::refusal`) through the pipeline. A fetch step that finds
//! what the policy refuses names the policy in its output `refusal_policy`, and the run is refused:
//! the worker ends its job, and the fault sweep does not run it again under the same verifier. A
//! fetch that failed is no refusal. The fake executor stands in for git and Lake.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;
use qed_core::blob::LocalBlobStore;
use qed_core::refusal::{self, INPUT_POLICY};
use qed_core::run::{RunResult, StepRecord, StepVerdict};
use qed_verify::env::{Environment, Reference};
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::{self, Context, Executor, NoObserver, RunOutput};
use qed_verify::spec::ProjectSpec;
use serde_json::json;

const TOOLCHAIN: &str = "leanprover/lean4:v4.33.1";
const COMMIT: &str = "1111111111111111111111111111111111111111";
const PROOFWIDGETS: &str = "2222222222222222222222222222222222222222";
/// ProofWidgets keeps its widget's npm lock next to its sources under a name that ends in
/// `.trace`, the name of a Lake build trace.
const LOCK_TRACE: &str = "widget/package-lock.json.trace";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Case {
    /// The project pins ProofWidgets, which Lake clones with its lock file.
    PinsProofWidgets,
    /// The project's own checkout holds the lock file.
    CommitsTrace,
    /// The dependency fetch fails, as when the network is down.
    FetchFails,
}

struct Fake {
    case: Case,
    work: PathBuf,
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, bytes)?;
    Ok(())
}

#[async_trait]
impl Executor for Fake {
    async fn run(&self, cmd: Command, log: tokio::sync::mpsc::Sender<Vec<u8>>) -> Result<Outcome> {
        let checkout = self.work.join("fetch-tmp");
        let project = checkout.join("src");
        let code = match cmd.argv.get(3).map(String::as_str) {
            Some("fetch") if cmd.network && cmd.cwd == checkout => {
                write(&project.join("lean-toolchain"), format!("{TOOLCHAIN}\n"))?;
                let pin = json!({"type": "git", "url": "https://github.com/leanprover-community/ProofWidgets4",
                    "name": "proofwidgets", "rev": PROOFWIDGETS, "inputRev": PROOFWIDGETS,
                    "subDir": null, "inherited": false, "scope": "leanprover-community",
                    "configFile": "lakefile.lean", "manifestFile": "lake-manifest.json"});
                write(
                    &project.join("lake-manifest.json"),
                    serde_json::to_vec(&json!({"version": "1.2.0", "name": "client",
                        "lakeDir": ".lake", "packagesDir": ".lake/packages", "packages": [pin]}))?,
                )?;
                write(
                    &project.join("lakefile.toml"),
                    "name = \"client\"\n[[lean_lib]]\nname = \"Client\"\n",
                )?;
                write(
                    &project.join("Client.lean"),
                    "theorem t : True := True.intro\n",
                )?;
                if self.case == Case::CommitsTrace {
                    write(&project.join(LOCK_TRACE), "{}\n")?;
                }
                write(&checkout.join("ancestry"), format!("{COMMIT}\n"))?;
                log.send(format!("{COMMIT}\n").into_bytes()).await?;
                0
            }
            Some("fetch-dependencies") if cmd.network && cmd.cwd == project => {
                if self.case == Case::FetchFails {
                    log.send(b"error: could not resolve host: github.com\n".to_vec())
                        .await?;
                    1
                } else {
                    let package = project.join(".lake/packages/proofwidgets");
                    write(&package.join("ProofWidgets.lean"), "-- widgets\n")?;
                    write(&package.join(LOCK_TRACE), "{}\n")?;
                    0
                }
            }
            _ => 1,
        };
        Ok(Outcome {
            exit_code: Some(code),
            ..Outcome::default()
        })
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

fn environment(root: &Path) -> Result<Environment> {
    let toolchain_dir = root.join("lean");
    std::fs::create_dir_all(toolchain_dir.join("lib/lean"))?;
    Ok(Environment {
        id: "v4.33.1-core".into(),
        toolchain: TOOLCHAIN.into(),
        toolchain_dir: toolchain_dir.clone(),
        lean_path: Vec::new(),
        read_only: Vec::new(),
        packages: Default::default(),
        packages_dir: None,
        roots: Vec::new(),
        exporter: toolchain_dir.join("qed-export"),
        reference: toolchain_dir.join("reference.json"),
        kernel_profile: "test".into(),
        kernels: Vec::new(),
        comparator: None,
        module_check: None,
        module_check_parts: false,
        images: Default::default(),
        step_timeout_secs: 1,
    })
}

async fn run(case: Case) -> Result<RunOutput> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let env = environment(&root)?;
    let reference = Reference {
        toolchain: TOOLCHAIN.into(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let work = root.join("run");
    std::fs::create_dir(&work)?;
    let executor = Fake {
        case,
        work: work.clone(),
    };
    let blobs = LocalBlobStore::new(root.join("blobs"));
    let context = Context {
        env: &env,
        reference: &reference,
        reference_sha256: String::new(),
        executor: &executor,
        blobs: &blobs,
        observer: &NoObserver,
        work,
        run_id: "refused".into(),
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
        analyzer: &pipeline::IN_PROCESS,
        modules: None,
    };
    let spec = ProjectSpec {
        source: "test".into(),
        external_id: "client".into(),
        repo: "https://github.com/example/client".into(),
        commit: COMMIT.into(),
        path: None,
        comparators: Vec::new(),
    };
    pipeline::run_project(&context, &spec).await
}

fn step<'a>(out: &'a RunOutput, name: &str) -> &'a StepRecord {
    out.attestation
        .steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no step {name}: {:?}", out.attestation.steps))
}

#[tokio::test]
async fn a_pinned_proofwidgets_is_refused_by_the_dependency_scan() -> Result<()> {
    let out = run(Case::PinsProofWidgets).await?;
    assert_eq!(out.attestation.claim.result, RunResult::Fault);
    assert_eq!(step(&out, "fetch:source").verdict, StepVerdict::Ok);
    let fetch = step(&out, "fetch:dependencies");
    assert_eq!(fetch.verdict, StepVerdict::Fault);
    assert!(
        fetch.reason.contains(
            ".lake/packages/proofwidgets/widget/package-lock.json.trace is a Lake build trace"
        ),
        "{}",
        fetch.reason
    );
    assert_eq!(fetch.outputs[refusal::OUTPUT], json!(INPUT_POLICY));
    assert_eq!(refusal::of_run(&out.attestation.steps), Some(INPUT_POLICY));
    assert!(out.attestation.check_seal());
    Ok(())
}

#[tokio::test]
async fn a_checkout_that_holds_a_trace_is_refused_by_the_source_scan() -> Result<()> {
    let out = run(Case::CommitsTrace).await?;
    assert_eq!(out.attestation.claim.result, RunResult::Fault);
    let fetch = step(&out, "fetch:source");
    assert_eq!(fetch.verdict, StepVerdict::Fault);
    assert!(fetch.reason.contains(LOCK_TRACE), "{}", fetch.reason);
    assert_eq!(fetch.outputs[refusal::OUTPUT], json!(INPUT_POLICY));
    assert_eq!(refusal::of_run(&out.attestation.steps), Some(INPUT_POLICY));
    Ok(())
}

#[tokio::test]
async fn a_dependency_fetch_that_failed_is_no_refusal() -> Result<()> {
    let out = run(Case::FetchFails).await?;
    assert_eq!(out.attestation.claim.result, RunResult::Fault);
    let fetch = step(&out, "fetch:dependencies");
    assert_eq!(fetch.verdict, StepVerdict::Fault);
    assert!(!fetch.outputs.contains_key(refusal::OUTPUT));
    assert_eq!(refusal::of_run(&out.attestation.steps), None);
    Ok(())
}
