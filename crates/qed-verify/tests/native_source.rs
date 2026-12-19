use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use qed_core::attestation::Subject;
use qed_core::blob::LocalBlobStore;
use qed_core::run::{RunResult, StepVerdict};
use qed_source::{Revision, SOURCE_FILE};
use qed_verify::env::{Environment, Reference};
use qed_verify::local::{Command, LOG_QUEUE_CHUNKS, Outcome, Sandbox, Stage};
use qed_verify::pipeline::{
    self, Context, Executor, LocalExecutor, NoObserver, Observer, RunOutput,
};
use qed_verify::spec::{SourceSpec, Spec};

const PROOF: &str = "theorem nativeProof : True := True.intro\n";
const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";

#[derive(Default)]
struct Commands(Mutex<Vec<Command>>);

#[async_trait]
impl Executor for Commands {
    async fn run(
        &self,
        command: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> Result<Outcome> {
        self.0.lock().unwrap().push(command);
        log.send(b"Proof.lean:1:0: error: read-only file system\n".to_vec())
            .await?;
        Ok(Outcome {
            exit_code: Some(1),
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

fn test_environment(root: &Path) -> Result<Environment> {
    let toolchain_dir = root.join("lean");
    std::fs::create_dir_all(toolchain_dir.join("lib/lean"))?;
    Ok(Environment {
        id: "native-test".into(),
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

async fn run(
    executor: &dyn Executor,
    environment: &Environment,
    reference: &Reference,
    reference_sha256: String,
    work: &Path,
    spec: &SourceSpec,
    observer: &dyn Observer,
) -> Result<RunOutput> {
    let directory = tempfile::tempdir()?;
    let blobs = LocalBlobStore::new(directory.path());
    let context = Context {
        env: environment,
        reference,
        reference_sha256,
        executor,
        blobs: &blobs,
        observer,
        work: work.to_path_buf(),
        run_id: "native-test".into(),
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
    pipeline::run_source(&context, spec, false).await
}

#[tokio::test]
async fn native_build_receives_exact_read_only_source_and_no_network() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let env = test_environment(directory.path())?;
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Commands::default();
    let revision = Revision::new(TOOLCHAIN.into(), PROOF.into(), None)?;
    let json = serde_json::json!({"kind":"source","revision":revision});
    let Spec::Source(spec) = serde_json::from_value(json)? else {
        panic!("expected a source revision");
    };
    let result = run(
        &executor,
        &env,
        &reference,
        String::new(),
        directory.path(),
        &spec,
        &NoObserver,
    )
    .await?;
    let commands = executor.0.lock().unwrap();
    let [build] = commands.as_slice() else {
        panic!("expected only the rejected build command");
    };
    assert_eq!(build.stage, Stage::Build);
    assert!(!build.network);
    assert!(build.ro.contains(&build.cwd));
    assert_eq!(build.rw, [build.cwd.join(".lake")]);
    assert!(build.prestage_source_export_dirs);
    assert!(directory.path().join("exports/describe").is_dir());
    assert!(
        !build
            .ro
            .iter()
            .any(|p| p.starts_with(directory.path().join("exports")))
    );
    assert_eq!(std::fs::read_to_string(build.cwd.join(SOURCE_FILE))?, PROOF);
    assert!(!build.cwd.join(".git").exists());
    assert_eq!(result.attestation.claim.result, RunResult::Fail);
    assert!(
        result
            .attestation
            .claim
            .reason
            .contains("read-only file system")
    );
    assert!(result.attestation.check_seal());
    let Subject::Source(subject) = result.attestation.subject else {
        panic!("expected a native source attestation");
    };
    assert_eq!(subject.revision_sha256, spec.revision.id());
    assert_eq!(subject.input.sha256, qed_core::sha256_hex(PROOF.as_bytes()));
    assert_eq!(subject.toolchain, TOOLCHAIN);
    Ok(())
}

#[tokio::test]
async fn mismatched_toolchain_stops_before_build() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let env = test_environment(directory.path())?;
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let executor = Commands::default();
    let spec = SourceSpec {
        revision: Revision::new("leanprover/lean4:v4.33.1".into(), PROOF.into(), None)?,
    };
    let result = run(
        &executor,
        &env,
        &reference,
        String::new(),
        directory.path(),
        &spec,
        &NoObserver,
    )
    .await?;
    assert!(executor.0.lock().unwrap().is_empty());
    assert_eq!(result.attestation.claim.result, RunResult::Fault);
    let first = &result.attestation.steps[0];
    assert_eq!(first.name, "prepare:source");
    assert_eq!(first.verdict, StepVerdict::Fault);
    assert!(
        first
            .reason
            .contains("the revision pins leanprover/lean4:v4.33.1")
    );
    assert!(!directory.path().join("fetch-tmp/src").exists());
    Ok(())
}

#[tokio::test]
async fn native_proof_passes_the_real_pipeline() -> Result<()> {
    let Some(path) = std::env::var_os("QED_TEST_ENV") else {
        eprintln!("QED_TEST_ENV is needed for the Lean-backed test");
        return Ok(());
    };
    let env = Environment::load(Path::new(&path))?;
    let (reference, reference_sha256) = Reference::load(&env.reference)?;
    let executor = LocalExecutor::new(if Sandbox::available() {
        Sandbox::Bwrap
    } else {
        Sandbox::None
    });
    let work = tempfile::Builder::new()
        .prefix("qed-native-")
        .tempdir_in("/var/tmp")?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(work.path(), std::fs::Permissions::from_mode(0o755))?;
    let spec = SourceSpec {
        revision: Revision::new(env.toolchain.clone(), PROOF.into(), None)?,
    };
    let result = run(
        &executor,
        &env,
        &reference,
        reference_sha256,
        work.path(),
        &spec,
        &NoObserver,
    )
    .await?;
    assert_eq!(
        result.attestation.claim.result,
        RunResult::Pass,
        "{}",
        result.attestation.claim.reason
    );
    assert!(
        result
            .declarations
            .iter()
            .any(|declaration| declaration.hashes.name == "nativeProof")
    );
    assert!(result.attestation.check_seal());
    Ok(())
}

const STREAM_CHUNK: &[u8] = b"small output without a newline";
const STREAM_CHUNKS: usize = LOG_QUEUE_CHUNKS * 3;

struct StreamingBuild {
    incomplete: bool,
}

#[async_trait]
impl Executor for StreamingBuild {
    async fn run(
        &self,
        command: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> Result<Outcome> {
        let produce = async {
            for _ in 0..STREAM_CHUNKS {
                log.send(STREAM_CHUNK.to_vec()).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(command.timeout, produce).await??;
        Ok(Outcome {
            exit_code: Some(1),
            log_incomplete: self.incomplete,
            ..Default::default()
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

struct StalledLiveWriter;

#[async_trait]
impl Observer for StalledLiveWriter {
    async fn step_log(&self, _idx: u32, chunk: &[u8]) {
        if chunk == STREAM_CHUNK {
            std::future::pending::<()>().await;
        }
    }
}

#[tokio::test]
async fn authoritative_capture_does_not_wait_for_live_storage() -> Result<()> {
    let toolchain = tempfile::tempdir()?;
    let env = test_environment(toolchain.path())?;
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: String::new(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let spec = SourceSpec {
        revision: Revision::new(TOOLCHAIN.into(), PROOF.into(), None)?,
    };
    for incomplete in [false, true] {
        let directory = tempfile::tempdir()?;
        let executor = StreamingBuild { incomplete };
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            run(
                &executor,
                &env,
                &reference,
                String::new(),
                directory.path(),
                &spec,
                &StalledLiveWriter,
            ),
        )
        .await??;
        assert_eq!(result.attestation.claim.result, RunResult::Fail);
        let build = result
            .attestation
            .steps
            .iter()
            .find(|step| step.kind == qed_core::run::StepKind::Build)
            .expect("recorded build");
        let mut observed = format!("$ {}\n", build.command.join(" ")).into_bytes();
        for _ in 0..STREAM_CHUNKS {
            observed.extend_from_slice(STREAM_CHUNK);
        }
        let digest = qed_core::sha256_hex(&observed);
        let log = build.log.as_ref().expect("stored capture");
        assert_eq!(log.bytes, observed.len() as u64);
        assert_eq!(log.sha256, digest);
        if incomplete {
            assert_eq!(build.outputs["log_incomplete"], true);
            assert_eq!(build.outputs["log_capture_digest"], digest);
            let encoded = serde_json::to_value(log)?;
            assert_eq!(encoded["stream_sha256"], "");
            let decoded = serde_json::from_value::<qed_core::run::LogRef>(encoded)?;
            assert!(decoded.stream_sha256.is_empty());
        } else {
            assert_eq!(log.stream_sha256, digest);
        }
        assert!(result.attestation.check_seal());
    }
    Ok(())
}
