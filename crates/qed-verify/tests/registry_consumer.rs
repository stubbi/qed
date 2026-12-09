//! Regression of the project pipeline with a nested Git dependency. The resolver and executor
//! are test doubles: no real registry admission, Lean execution, or gVisor qualification is
//! established by these tests. They check which actual pipeline commands and seals are produced.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use qed_core::{
    blob::LocalBlobStore,
    package::{
        Artifact, ArtifactRole, BuildInputs, ImportPart, LakeArchive, LakeGitPin, LakeMapping,
        LakeTransport, Layout, MODULE_KEY_SCHEMA, ModuleIdentity, ModulePart, ModuleRecord,
        PACKAGE_BUILD_SCHEMA, PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Platform,
        RegistryBuildProfile, SourceTree, SourceTreeEntry, ToolchainManifest, ToolchainModuleParts,
    },
    run::{RunResult, StepRecord, StepVerdict},
    sha256_hex,
};
use qed_verify::{
    env::{Environment, KernelInput, KernelSpec, ROOT_MODULE, Reference},
    local::{Command, Outcome},
    pipeline::{
        Context, Executor, NoObserver, RegistryDependencyEvidence, RegistryDependencyResolver,
        RegistryDependencySelection, RegistryProducerProfile, RunOutput, run_registry_project,
    },
    spec::ProjectSpec,
    telemetry::{KubernetesPodTiming, StrictDependencyReadback},
};
use serde_json::json;
use uuid::Uuid;

const TOOLCHAIN: &str = "leanprover/lean4:v4.33.1";
const COMMIT: &str = "1111111111111111111111111111111111111111";
const DEP_COMMIT: &str = "2222222222222222222222222222222222222222";
const REPO: &str = "https://github.com/example/registry";
const SUBDIR: &str = "registry-base";
const CLIENT: &str = "registry-client";
const INPUT: &str = "801e5b1d352b3449";
const ARCHIVE: &str = "f3895c3972c02ecd";
const OH: &str = "1111111111111111";
const IH: &str = "2222222222222222";
const CH: &str = "3333333333333333";
const LEAN_BYTES: &[u8] = b"fixture lean";
const LAKE_BYTES: &[u8] = b"fixture lake";
const MODULE_BYTES: &[u8] = b"fixture compiled dependency";
const SOURCE: &str = "theorem depIdentity : ∀ (p : Prop), p → p := fun _ h => h\n";
const PROOF: &str = "import Dep\ntheorem identity : ∀ (p : Prop), p → p := depIdentity\n";
const OLEAN: &str = ".lake/build/lib/lean/Dep.olean";
const ILEAN: &str = ".lake/build/lib/lean/Dep.ilean";
const TRACE: &str = ".lake/build/lib/lean/Dep.trace";
const C: &str = ".lake/build/ir/Dep.c";

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, bytes)?;
    Ok(())
}

fn manifest_json(package: &str, packages: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"version":"1.2.0", "name":package, "lakeDir":".lake",
        "packagesDir":".lake/packages", "fixedToolchain":false, "packages":packages}),
    )
    .unwrap()
}

fn lock() -> Vec<u8> {
    manifest_json(
        "client",
        json!([{"type":"git", "url":REPO, "scope":"", "name":"base",
        "rev":DEP_COMMIT, "inputRev":DEP_COMMIT, "subDir":SUBDIR, "inherited":false,
        "configFile":"lakefile.toml", "manifestFile":"lake-manifest.json"}]),
    )
}

fn artifact(
    store: &Path,
    path: &str,
    bytes: &[u8],
    role: ArtifactRole,
    hash: Option<&str>,
) -> Artifact {
    let sha256 = sha256_hex(bytes);
    write(&store.join(&sha256), bytes).unwrap();
    Artifact {
        path: path.into(),
        mode: 0o644,
        sha256,
        size: bytes.len() as u64,
        lake_hash: hash.map(str::to_owned),
        role,
    }
}

fn selection(
    profile: RegistryProducerProfile<'_>,
    parent: &Path,
) -> Result<RegistryDependencySelection> {
    let artifacts = tempfile::tempdir_in(parent)?;
    let store = artifacts.path();
    let mut files = Vec::new();
    let mut entries = Vec::new();
    for (path, bytes) in [
        ("Dep.lean", SOURCE.as_bytes()),
        (
            "lake-manifest.json",
            manifest_json("base", json!([])).as_slice(),
        ),
        (
            "lakefile.toml",
            b"name = \"base\"\n[[lean_lib]]\nname = \"Dep\"\n",
        ),
        ("lean-toolchain", b"leanprover/lean4:v4.33.1\n"),
    ] {
        let f = artifact(store, path, bytes, ArtifactRole::Source, None);
        entries.push(SourceTreeEntry::File {
            path: f.path.clone(),
            mode: f.mode,
            bytes: f.size,
            sha256: f.sha256.clone(),
        });
        files.push(f);
    }
    entries.sort_by(|a, b| a.path().cmp(b.path()));
    let source_tree = SourceTree::new(entries)?;
    let trace = serde_json::to_vec(
        &json!({"synthetic":false,"schemaVersion":"2025-09-10","depHash":INPUT,
        "outputs":{"o":[format!("{OH}.olean")],"m":false,"i":format!("{IH}.ilean"),"c":format!("{CH}.c")},
        "log":[],"inputs":[]}),
    )?;
    let olean = artifact(store, OLEAN, MODULE_BYTES, ArtifactRole::Module, Some(OH));
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: "Dep".into(),
        source_sha256: sha256_hex(SOURCE.as_bytes()),
        toolchain_manifest_sha256: profile.toolchain.digest()?,
        closure_sha256: "4".repeat(64),
    };
    let module = ModuleRecord {
        key: identity.key()?,
        identity,
        parts: vec![ModulePart {
            kind: PartKind::Olean,
            path: OLEAN.into(),
            sha256: olean.sha256.clone(),
        }],
        imports: vec![],
    };
    files.extend([
        olean,
        artifact(store, ILEAN, b"fixture ilean", ArtifactRole::Lake, Some(IH)),
        artifact(store, C, b"fixture C", ArtifactRole::Lake, Some(CH)),
        artifact(
            store,
            TRACE,
            &trace,
            ArtifactRole::Lake,
            Some("4444444444444444"),
        ),
    ]);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: "base".into(),
        repository: "github.com/example/registry".into(),
        commit: DEP_COMMIT.into(),
        subdirectory: SUBDIR.into(),
        source_tree_sha256: source_tree.digest()?,
        toolchain_manifest_sha256: profile.toolchain.digest()?,
        build_profile_sha256: profile.build.digest()?,
        platform: profile.toolchain.platform().clone(),
        dependency_edges: vec![],
        declared_inputs: vec![],
    };
    let manifest = PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key()?,
        build,
        mount_layout: Layout {
            version: "registry-v1".into(),
            module_roots: vec!["Dep".into()],
        },
        files,
        modules: vec![module],
    };
    let archive = b"fixture archive";
    write(&store.join(sha256_hex(archive)), archive)?;
    let raw_mapping = format!("\"2026-03-17\"\n[\"{INPUT}\",\"{ARCHIVE}.ltar\"]\n").into_bytes();
    let mapping = LakeMapping::parse(&raw_mapping)?;
    let manifest_sha256 = manifest.digest()?;
    let transport = LakeTransport::new(
        &manifest_sha256,
        &mapping,
        vec![LakeArchive {
            input_hash: INPUT.into(),
            lake_hash: ARCHIVE.into(),
            sha256: sha256_hex(archive),
            bytes: archive.len() as u64,
        }],
    )?;
    let evidence = RegistryDependencyEvidence {
        transport_sha256: transport.digest(&manifest_sha256, &mapping)?,
        manifest_sha256,
        verification_id: Uuid::from_u128(1),
        attestation_sha256: "5".repeat(64),
        signed_head_seq: 10,
        signed_head_sha256: "6".repeat(64),
    };
    Ok(RegistryDependencySelection {
        evidence,
        manifest,
        source_tree,
        transport,
        raw_mapping,
        artifacts,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Selected,
    Unavailable,
    BuildFailed,
}

struct Resolver {
    mode: Mode,
    calls: AtomicUsize,
    evidence: Mutex<Option<serde_json::Value>>,
}

#[async_trait]
impl RegistryDependencyResolver for Resolver {
    async fn resolve_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
    ) -> Result<RegistryDependencySelection> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(pin.subdirectory, SUBDIR);
        assert_eq!(pin.repository, "github.com/example/registry");
        assert_eq!(pin.commit, DEP_COMMIT);
        assert_eq!(pin.name, "base");
        ensure!(
            self.mode != Mode::Unavailable,
            "fixture registry unavailable"
        );
        let selected = selection(profile, work.parent().unwrap())?;
        *self.evidence.lock().unwrap() = Some(serde_json::to_value(&selected.evidence)?);
        Ok(selected)
    }
}

fn environment(root: &Path) -> Result<(Environment, ToolchainManifest, RegistryBuildProfile)> {
    let toolchain_dir = root.join("lean");
    std::fs::create_dir_all(toolchain_dir.join("lib/lean"))?;
    write(&toolchain_dir.join("bin/lean"), LEAN_BYTES)?;
    write(&toolchain_dir.join("bin/lake"), LAKE_BYTES)?;
    let platform = Platform {
        os: "linux".into(),
        architecture: "amd64".into(),
        variant: String::new(),
    };
    let tc = ToolchainManifest::new(
        TOOLCHAIN.into(),
        platform,
        "b".repeat(64),
        sha256_hex(LEAN_BYTES),
        sha256_hex(LAKE_BYTES),
        vec![ToolchainModuleParts {
            module: "Init".into(),
            parts: vec![ImportPart {
                kind: PartKind::Olean,
                sha256: "d".repeat(64),
            }],
        }],
    )?;
    let profile = RegistryBuildProfile::new(TOOLCHAIN, &"a".repeat(64))?;
    let mut kernels = Vec::new();
    for (name, input, counts) in [
        ("lean-4.33.1", KernelInput::Fresh, true),
        ("lean4lean-4.33.1", KernelInput::Fresh, true),
        ("lean-default-4.36", KernelInput::Export, false),
        ("lean-paranoid-4.36", KernelInput::Export, false),
        ("nanoda-4.36", KernelInput::Export, false),
        ("con-leche-4.36", KernelInput::Export, false),
        ("con-ron-4.36", KernelInput::Export, false),
    ] {
        let bin = toolchain_dir.join("bin").join(name);
        write(&bin, name)?;
        kernels.push(KernelSpec {
            name: name.into(),
            input,
            argv: vec![
                bin.display().to_string(),
                match input {
                    KernelInput::Fresh => "{root}",
                    _ => "{export}",
                }
                .into(),
            ],
            shared_module_imports: false,
            from: "fixture".into(),
            version: "fixture".into(),
            counts,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: None,
            own: counts,
        });
    }
    let exporter = toolchain_dir.join("bin/qed-export");
    let module_check = toolchain_dir.join("bin/qed-modcheck");
    write(&exporter, b"fixture export")?;
    write(&module_check, b"fixture module check")?;
    let env = Environment {
        id: "v4.33.1-core".into(),
        toolchain: TOOLCHAIN.into(),
        toolchain_dir,
        lean_path: vec![],
        read_only: vec![],
        packages: Default::default(),
        packages_dir: None,
        roots: vec!["Init".into()],
        exporter,
        module_check: Some(module_check),
        reference: root.join("reference.json"),
        kernel_profile: "v4.33-fresh+v4.36-advisory".into(),
        kernels,
        comparator: None,
        images: [(
            "verify".into(),
            format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64)),
        )]
        .into_iter()
        .collect(),
        step_timeout_secs: 60,
    };
    Ok((env, tc, profile))
}

// Two ordinary identity theorems. Only the project's own theorem should be listed. The fake
// export is valid NDJSON for the real project analysis; fake replayers never run Lean.
const EXPORT: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"p"}}
{"in":2,"str":{"pre":0,"str":"h"}}
{"in":3,"str":{"pre":0,"str":"depIdentity"}}
{"in":4,"str":{"pre":0,"str":"identity"}}
{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":2,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":1,"type":0,"body":3,"binderInfo":"default"}}
{"ie":5,"lam":{"name":2,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":1,"type":0,"body":5,"binderInfo":"default"}}
{"thm":{"name":3,"levelParams":[],"type":4,"value":6,"all":[3]}}
{"thm":{"name":4,"levelParams":[],"type":4,"value":6,"all":[4]}}
"#;

struct FakeExecutor {
    mode: Mode,
    image: String,
    work: PathBuf,
    commands: Mutex<Vec<Command>>,
}

fn lean_path(cmd: &Command) -> &str {
    &cmd.env
        .iter()
        .find(|(key, _)| key == "LEAN_PATH")
        .unwrap()
        .1
}

impl FakeExecutor {
    fn ordinary_project(&self) -> PathBuf {
        self.work.join("fetch-tmp/src").join(CLIENT)
    }
    fn ordinary_dependency(&self) -> PathBuf {
        self.ordinary_project()
            .join(".lake/packages/base")
            .join(SUBDIR)
    }

    fn library(&self, cmd: &Command) -> Result<PathBuf> {
        let dependency = lean_path(cmd)
            .split(':')
            .map(PathBuf::from)
            .find(|p| p.join("Dep.olean").is_file())
            .expect("dependency library must be on LEAN_PATH");
        assert!(
            cmd.ro.iter().any(|p| dependency.starts_with(p)),
            "dependency library must be mounted read-only"
        );
        assert!(
            cmd.rw.iter().all(|p| !dependency.starts_with(p)),
            "dependency library must not be writable"
        );
        if self.mode == Mode::Selected {
            assert!(dependency.starts_with(self.work.join("dependencies")));
        } else {
            assert_eq!(
                dependency,
                self.ordinary_dependency().join(".lake/build/lib/lean")
            );
        }
        assert_eq!(std::fs::read(dependency.join("Dep.olean"))?, MODULE_BYTES);
        Ok(dependency)
    }
}

#[async_trait]
impl Executor for FakeExecutor {
    async fn run(&self, cmd: Command, log: tokio::sync::mpsc::Sender<Vec<u8>>) -> Result<Outcome> {
        self.commands.lock().unwrap().push(cmd.clone());
        let program = Path::new(&cmd.argv[0])
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let mut code = 0;
        match program {
            "sh" if cmd.network && cmd.cwd == self.work.join("fetch-tmp") => {
                let project = self.ordinary_project();
                write(&project.join("lean-toolchain"), format!("{TOOLCHAIN}\n"))?;
                write(&project.join("lake-manifest.json"), lock())?;
                write(
                    &project.join("lakefile.toml"),
                    format!(
                        "name = \"client\"\n[[require]]\nname = \"base\"\ngit = \"{REPO}\"\nrev = \"{DEP_COMMIT}\"\nsubDir = \"{SUBDIR}\"\n[[lean_lib]]\nname = \"Client\"\n"
                    ),
                )?;
                write(&project.join("Client.lean"), PROOF)?;
                write(&self.work.join("fetch-tmp/ancestry"), format!("{COMMIT}\n"))?;
                log.send(format!("{COMMIT}\n").into_bytes()).await?;
            }
            "sh" if cmd.network => {
                assert_eq!(cmd.cwd, self.ordinary_project());
                write(&self.ordinary_dependency().join("Dep.lean"), SOURCE)?;
            }
            "lake" => {
                let selected = cmd.cwd == self.work.join("source");
                assert!(!cmd.network);
                if selected {
                    assert!(cmd.strict_dependency_readback);
                    assert!(cmd.argv.iter().any(|a| a.starts_with("--packages=")));
                    assert!(cmd.ro.contains(&self.work.join("dependencies")));
                    assert!(!cmd.rw.contains(&self.work.join("dependencies")));
                    if self.mode == Mode::BuildFailed {
                        code = 1;
                        log.send(b"fixture optional registry build failed\n".to_vec())
                            .await?;
                    }
                } else {
                    assert!(!cmd.strict_dependency_readback);
                    assert_eq!(cmd.cwd, self.ordinary_project());
                    assert!(
                        cmd.ro
                            .iter()
                            .all(|p| !p.starts_with(self.work.join("dependencies")))
                    );
                    assert!(
                        cmd.rw
                            .iter()
                            .all(|p| !p.starts_with(self.work.join("dependencies")))
                    );
                    write(&self.ordinary_dependency().join(OLEAN), MODULE_BYTES)?;
                }
                if code == 0 {
                    write(
                        &cmd.cwd.join(".lake/build/lib/lean/Client.olean"),
                        b"fixture client module",
                    )?;
                }
            }
            "qed-modcheck" => {
                self.library(&cmd)?;
                assert!(cmd.argv.iter().any(|a| a == "Dep"));
                assert!(cmd.argv.iter().any(|a| a == "Client"));
                let root = cmd.argv.iter().position(|a| a == "--root").unwrap();
                write(Path::new(&cmd.argv[root + 1]), b"fixture replay root")?;
            }
            "qed-export" => {
                self.library(&cmd)?;
                assert!(cmd.argv.iter().any(|a| a == "Dep"));
                assert!(cmd.argv.iter().any(|a| a == "Client"));
                write(cmd.stdout_to.as_ref().unwrap(), EXPORT)?;
                let describe = cmd.argv.iter().position(|a| a == "--describe-out").unwrap();
                write(Path::new(&cmd.argv[describe+1]),b"{\"parts\":[\"identity\"],\"module\":\"Client\",\"line\":2}\n{\"parts\":[\"depIdentity\"],\"module\":\"Dep\",\"line\":1}\n")?;
            }
            "lean-4.33.1" | "lean4lean-4.33.1" => {
                self.library(&cmd)?;
                assert!(cmd.argv.iter().any(|a| a == ROOT_MODULE));
                assert!(cmd.ro.contains(&self.work.join("root")));
            }
            _ => {
                assert!(
                    cmd.argv
                        .iter()
                        .any(|a| a.ends_with("exports/project.ndjson")),
                    "expected real project export reader: {:?}",
                    cmd.argv
                );
                assert_eq!(
                    std::fs::read_to_string(self.work.join("exports/project.ndjson"))?,
                    EXPORT
                );
            }
        }
        Ok(Outcome {
            exit_code: Some(code),
            kubernetes_pod_timing: cmd.strict_dependency_readback.then(|| KubernetesPodTiming {
                strict_dependency_readback: Some(StrictDependencyReadback {
                    schema: StrictDependencyReadback::SCHEMA.into(),
                    submitted_job_spec_sha256: "a".repeat(64),
                    admitted_job_spec_sha256: "a".repeat(64),
                    final_job_spec_sha256: "a".repeat(64),
                    pod_spec_sha256: "b".repeat(64),
                    pod_labels_sha256: "b".repeat(64),
                    job_uid_sha256: "c".repeat(64),
                    pod_uid_sha256: "d".repeat(64),
                    terminal_status_sha256: "e".repeat(64),
                    image: self.image.clone(),
                    image_id: self.image.clone(),
                    exit_code: Some(code),
                    signal: None,
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
    }
    // These are fixture labels needed to enter the qualified pipeline; no actual sandbox is run.
    fn image(&self) -> String {
        self.image.clone()
    }
    fn sandbox(&self) -> String {
        "job:gvisor-qed".into()
    }
    fn host(&self) -> String {
        "fixture".into()
    }
}

fn step<'a>(out: &'a RunOutput, name: &str) -> &'a StepRecord {
    out.attestation
        .steps
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("missing {name}, {:?}", out.attestation.steps))
}

async fn run(mode: Mode) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let (env, toolchain, build) = environment(&root)?;
    let reference = Reference {
        toolchain: TOOLCHAIN.into(),
        lean_githash: "x".into(),
        export_sha256: String::new(),
        constants: Default::default(),
    };
    let work = root.join("run");
    std::fs::create_dir(&work)?;
    let executor = FakeExecutor {
        mode,
        image: env.images["verify"].clone(),
        work: work.clone(),
        commands: Mutex::new(vec![]),
    };
    let resolver = Resolver {
        mode,
        calls: AtomicUsize::new(0),
        evidence: Mutex::new(None),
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
        run_id: "fixture".into(),
        runner: "fixture".into(),
        operated_by: "fixture".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
    };
    let project = ProjectSpec {
        source: "fixture".into(),
        external_id: "nested".into(),
        repo: REPO.into(),
        commit: COMMIT.into(),
        path: Some(CLIENT.into()),
        comparators: vec![],
    };
    let out = run_registry_project(
        &context,
        &project,
        RegistryProducerProfile {
            toolchain: &toolchain,
            build: &build,
        },
        &resolver,
    )
    .await?;
    assert_eq!(resolver.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        out.attestation.claim.result,
        RunResult::Pass,
        "{:?}",
        out.attestation.steps
    );
    assert!(out.attestation.check_seal());
    assert!(
        out.registry_package.is_none(),
        "dependent packages are not admitted by this profile"
    );
    assert_eq!(
        out.declarations
            .iter()
            .map(|d| d.hashes.name.as_str())
            .collect::<Vec<_>>(),
        ["identity"]
    );
    assert_eq!(
        step(&out, "fetch:source").outputs["manifest_sha256"],
        sha256_hex(&lock())
    );
    for kernel in &env.kernels {
        let s = step(&out, &format!("kernel:{}", kernel.name));
        assert_eq!(s.counts, kernel.counts);
        assert_eq!(s.verdict, StepVerdict::Ok);
    }
    for name in ["check:modules", "export:project", "analyze"] {
        let s = step(&out, name);
        assert!(s.counts);
        assert_eq!(s.verdict, StepVerdict::Ok);
    }
    match mode {
        Mode::Selected => {
            let s = step(&out, "build:registry-project");
            assert!(s.counts);
            assert_eq!(s.verdict, StepVerdict::Ok);
            assert_eq!(
                s.outputs["registry_dependency"],
                *resolver.evidence.lock().unwrap().as_ref().unwrap()
            );
            let selected = &s.outputs["registry_dependency"];
            let library = executor
                .work
                .join("dependencies")
                .join(selected["manifest_sha256"].as_str().unwrap())
                .join(".lake/build/lib/lean");
            assert_eq!(std::fs::read(library.join("Dep.olean"))?, MODULE_BYTES);
            assert!(!executor.ordinary_project().join(".lake").exists());
            assert_eq!(
                s.outputs["registry_source_lock_sha256"],
                sha256_hex(&lock())
            );
            assert_eq!(
                step(&out, "check:modules").outputs["root_imports"],
                json!(["Client", "Dep"])
            );
            assert!(
                !out.attestation
                    .steps
                    .iter()
                    .any(|s| s.name == "build:project" || s.name == "fetch:dependencies")
            );
        }
        Mode::Unavailable | Mode::BuildFailed => {
            let s = step(&out, "build:project");
            assert!(s.counts);
            assert_eq!(s.verdict, StepVerdict::Ok);
            let fetch = step(&out, "fetch:dependencies");
            assert!(fetch.counts);
            assert_eq!(fetch.verdict, StepVerdict::Ok);
            if mode == Mode::BuildFailed {
                assert!(!step(&out, "build:registry-project").counts);
            } else {
                assert_eq!(
                    step(&out, "prepare:registry-package").verdict,
                    StepVerdict::NotApplicable
                );
            }
        }
    }
    let commands = executor.commands.lock().unwrap();
    for cmd in commands.iter().filter(|c| !c.network) {
        let registry_build = cmd.cwd == executor.work.join("source");
        assert_eq!(
            cmd.strict_dependency_readback,
            mode == Mode::Selected || registry_build
        );
    }
    Ok(())
}

#[tokio::test]
async fn selected_nested_dependency_runs_full_project_replay() -> Result<()> {
    run(Mode::Selected).await
}
#[tokio::test]
async fn unavailable_registry_uses_ordinary_nested_dependency() -> Result<()> {
    run(Mode::Unavailable).await
}
#[tokio::test]
async fn optional_build_failure_uses_ordinary_nested_dependency() -> Result<()> {
    run(Mode::BuildFailed).await
}
