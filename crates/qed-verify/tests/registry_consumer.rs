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
        Artifact, ArtifactRole, BuildInputs, DependencyEdge, ImportOrigin, ImportPart, LakeArchive,
        LakeGitPin, LakeMapping, LakeSourcePins, LakeTransport, Layout, MODULE_KEY_SCHEMA,
        ModuleIdentity, ModuleImport, ModulePart, ModuleRecord, PACKAGE_BUILD_SCHEMA,
        PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Platform, RegistryBuildProfile,
        SourceTree, SourceTreeEntry, ToolchainManifest, ToolchainModuleParts,
    },
    run::{RunResult, StepRecord, StepVerdict},
    sha256_hex,
};
use qed_verify::{
    env::{Environment, KernelInput, KernelSpec, ROOT_MODULE, Reference},
    local::{Command, Outcome},
    pipeline::{
        Context, Executor, NoObserver, RegistryDependencyBudget, RegistryDependencyEvidence,
        RegistryDependencyResolver, RegistryDependencySelection, RegistryProducerProfile,
        RunOutput, run_registry_project,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Single,
    TwoDirect,
    Transitive,
    ChangedRevision,
    UnreachableInherited,
}

#[derive(Clone, Copy)]
struct Dep {
    package: &'static str,
    module: &'static str,
    subdir: &'static str,
    input: &'static str,
    archive: &'static str,
    olean_hash: &'static str,
    ilean_hash: &'static str,
    c_hash: &'static str,
    bytes: &'static [u8],
}
const BASE: Dep = Dep {
    package: "base",
    module: "Dep",
    subdir: SUBDIR,
    input: INPUT,
    archive: ARCHIVE,
    olean_hash: OH,
    ilean_hash: IH,
    c_hash: CH,
    bytes: MODULE_BYTES,
};
const OTHER: Dep = Dep {
    package: "other",
    module: "Other",
    subdir: "other-base",
    input: "a01e5b1d352b3449",
    archive: "a3895c3972c02ecd",
    olean_hash: "aaaaaaaaaaaaaaaa",
    ilean_hash: "bbbbbbbbbbbbbbbb",
    c_hash: "cccccccccccccccc",
    bytes: b"fixture second compiled dependency",
};
impl Dep {
    fn pin(self, inherited: bool, commit: &str) -> serde_json::Value {
        json!({"type":"git", "url":REPO, "scope":"", "name":self.package,
        "rev":commit, "inputRev":commit, "subDir":self.subdir, "inherited":inherited,
        "configFile":"lakefile.toml", "manifestFile":"lake-manifest.json"})
    }
    fn require(self, commit: &str) -> String {
        format!(
            "[[require]]\nname = \"{}\"\ngit = \"{REPO}\"\nrev = \"{commit}\"\nsubDir = \"{}\"\n",
            self.package, self.subdir
        )
    }
    fn olean(self) -> String {
        format!(".lake/build/lib/lean/{}.olean", self.module)
    }
    fn source(self) -> String {
        format!("{}.lean", self.module)
    }
}
impl Shape {
    fn deps(self) -> &'static [Dep] {
        match self {
            Self::Single => &[BASE],
            _ => &[BASE, OTHER],
        }
    }
    fn registry_eligible(self) -> bool {
        !matches!(self, Self::ChangedRevision | Self::UnreachableInherited)
    }
}
fn lock(shape: Shape) -> Vec<u8> {
    let mut pins = vec![BASE.pin(false, DEP_COMMIT)];
    if shape != Shape::Single {
        pins.push(OTHER.pin(
            matches!(shape, Shape::Transitive | Shape::UnreachableInherited),
            if shape == Shape::ChangedRevision {
                COMMIT
            } else {
                DEP_COMMIT
            },
        ));
    }
    manifest_json("client", json!(pins))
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
    dep: Dep,
    inherited: Option<&RegistryDependencySelection>,
) -> Result<RegistryDependencySelection> {
    let artifacts = tempfile::tempdir_in(parent)?;
    let store = artifacts.path();
    let mut files = Vec::new();
    let mut entries = Vec::new();
    let source = if inherited.is_some() {
        format!("import Other\n{SOURCE}")
    } else if dep.package == "other" {
        "theorem otherIdentity : True := True.intro\n".to_owned()
    } else {
        SOURCE.into()
    };
    let config = format!(
        "name = \"{}\"\n{}[[lean_lib]]\nname = \"{}\"\n",
        dep.package,
        if inherited.is_some() {
            OTHER.require(DEP_COMMIT)
        } else {
            String::new()
        },
        dep.module
    );
    let inherited_pins = if inherited.is_some() {
        json!([OTHER.pin(false, DEP_COMMIT)])
    } else {
        json!([])
    };
    let raw_lock = manifest_json(dep.package, inherited_pins);
    let source_pins = LakeSourcePins::parse(&raw_lock)?;
    let input = dep.input;
    let archive_hash = dep.archive;
    let (oh, ih, ch) = (dep.olean_hash, dep.ilean_hash, dep.c_hash);
    for (path, bytes) in [
        (dep.source().as_str(), source.as_bytes()),
        ("lake-manifest.json", raw_lock.as_slice()),
        ("lakefile.toml", config.as_bytes()),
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
        &json!({"synthetic":false,"schemaVersion":"2025-09-10","depHash":input,
        "outputs":{"o":[format!("{oh}.olean")],"m":false,"i":format!("{ih}.ilean"),"c":format!("{ch}.c")},
        "log":[],"inputs":[]}),
    )?;
    let olean = artifact(
        store,
        &dep.olean(),
        dep.bytes,
        ArtifactRole::Module,
        Some(oh),
    );
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: dep.module.into(),
        source_sha256: sha256_hex(source.as_bytes()),
        toolchain_manifest_sha256: profile.toolchain.digest()?,
        closure_sha256: "4".repeat(64),
    };
    let module = ModuleRecord {
        key: identity.key()?,
        identity,
        parts: vec![ModulePart {
            kind: PartKind::Olean,
            path: dep.olean(),
            sha256: olean.sha256.clone(),
        }],
        imports: inherited
            .map(|d| {
                vec![ModuleImport {
                    module: OTHER.module.into(),
                    origin: ImportOrigin::Package {
                        manifest_sha256: d.evidence.manifest_sha256.clone(),
                    },
                    mode: "ordinary".into(),
                    parts: vec![ImportPart {
                        kind: PartKind::Olean,
                        sha256: d.manifest.modules[0].parts[0].sha256.clone(),
                    }],
                }]
            })
            .unwrap_or_default(),
    };
    files.extend([
        olean,
        artifact(
            store,
            &format!(".lake/build/lib/lean/{}.ilean", dep.module),
            b"fixture ilean",
            ArtifactRole::Lake,
            Some(ih),
        ),
        artifact(
            store,
            &format!(".lake/build/ir/{}.c", dep.module),
            b"fixture C",
            ArtifactRole::Lake,
            Some(ch),
        ),
        artifact(
            store,
            &format!(".lake/build/lib/lean/{}.trace", dep.module),
            &trace,
            ArtifactRole::Lake,
            Some("4444444444444444"),
        ),
    ]);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: dep.package.into(),
        repository: "github.com/example/registry".into(),
        commit: DEP_COMMIT.into(),
        subdirectory: dep.subdir.into(),
        source_tree_sha256: source_tree.digest()?,
        toolchain_manifest_sha256: profile.toolchain.digest()?,
        build_profile_sha256: profile.build.digest()?,
        platform: profile.toolchain.platform().clone(),
        dependency_edges: inherited
            .map(|d| {
                vec![DependencyEdge {
                    name: d.manifest.build.package.clone(),
                    build_key: d.manifest.build_key.clone(),
                    manifest_sha256: d.evidence.manifest_sha256.clone(),
                    role: "lean".into(),
                    options: Default::default(),
                }]
            })
            .unwrap_or_default(),
        declared_inputs: vec![],
    };
    let manifest = PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key()?,
        build,
        mount_layout: Layout {
            version: "registry-v1".into(),
            module_roots: vec![dep.module.into()],
        },
        files,
        modules: vec![module],
    };
    let archive = dep.module.as_bytes();
    write(&store.join(sha256_hex(archive)), archive)?;
    let raw_mapping =
        format!("\"2026-03-17\"\n[\"{input}\",\"{archive_hash}.ltar\"]\n").into_bytes();
    let mapping = LakeMapping::parse(&raw_mapping)?;
    let manifest_sha256 = manifest.digest()?;
    let transport = LakeTransport::new(
        &manifest_sha256,
        &mapping,
        vec![LakeArchive {
            input_hash: input.into(),
            lake_hash: archive_hash.into(),
            sha256: sha256_hex(archive),
            bytes: archive.len() as u64,
        }],
    )?;
    let pin = LakeSourcePins::parse(&manifest_json(
        "fixture",
        json!([dep.pin(false, DEP_COMMIT)]),
    ))?
    .pins()[0]
        .clone();
    let seq = if dep.package == "base" { 8 } else { 4 };
    let evidence = RegistryDependencyEvidence {
        pin,
        build_key: manifest.build_key.clone(),
        transport_sha256: transport.digest(&manifest_sha256, &mapping)?,
        manifest_sha256,
        verification_id: Uuid::from_u128(if dep.package == "base" { 1 } else { 2 }),
        attestation_sha256: "5".repeat(64),
        log_entry_seq: seq,
        log_entry_sha256: "3".repeat(64),
        signed_head_seq: seq + 1,
        signed_head_sha256: "6".repeat(64),
        signing_key_sha256: "a".repeat(64),
    };
    Ok(RegistryDependencySelection {
        evidence,
        manifest,
        source_pins,
        dependencies: inherited
            .map(|d| vec![d.evidence.clone()])
            .unwrap_or_default(),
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
    MissingSecond,
    RevokedAfterFetch,
    ReplayRejected,
    MissingCommittedChild,
    DifferentChildTransport,
    DifferentChildVerification,
    DifferentChildEntry,
    DifferentChildHead,
    DifferentChildKey,
    WrongChildFlag,
    DifferentChildLock,
    WrongRootPin,
}
impl Mode {
    fn builds_from_registry(self) -> bool {
        matches!(self, Self::Selected | Self::ReplayRejected)
    }
}

struct Resolver {
    mode: Mode,
    calls: AtomicUsize,
    shape: Shape,
    evidence: Mutex<Vec<serde_json::Value>>,
}

#[async_trait]
impl RegistryDependencyResolver for Resolver {
    async fn resolve_one(
        &self,
        pin: &LakeGitPin,
        profile: RegistryProducerProfile<'_>,
        work: &Path,
        budget: RegistryDependencyBudget,
    ) -> Result<RegistryDependencySelection> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let dep = *self
            .shape
            .deps()
            .iter()
            .find(|d| d.package == pin.name)
            .unwrap();
        assert_eq!(pin.subdirectory, dep.subdir);
        assert_eq!(pin.repository, "github.com/example/registry");
        ensure!(
            self.mode != Mode::Unavailable
                && !(self.mode == Mode::MissingSecond && pin.name == "other"),
            "fixture registry unavailable"
        );
        let inherited = if self.shape == Shape::Transitive && dep.package == "base" {
            Some(selection(profile, work.parent().unwrap(), OTHER, None)?)
        } else {
            None
        };
        // ChangedRevision deliberately returns another commit's manifest.
        let mut selected = selection(profile, work.parent().unwrap(), dep, inherited.as_ref())?;
        selected.evidence.pin = pin.clone();
        if dep.package == "base" && self.shape == Shape::Transitive {
            match self.mode {
                Mode::MissingCommittedChild => selected.dependencies.clear(),
                Mode::DifferentChildTransport => {
                    selected.dependencies[0].transport_sha256 = "9".repeat(64)
                }
                Mode::DifferentChildVerification => {
                    selected.dependencies[0].verification_id = Uuid::from_u128(9)
                }
                Mode::DifferentChildEntry => {
                    selected.dependencies[0].log_entry_sha256 = "9".repeat(64)
                }
                Mode::DifferentChildHead => {
                    selected.dependencies[0].signed_head_sha256 = "9".repeat(64)
                }
                Mode::DifferentChildKey => {
                    selected.dependencies[0].signing_key_sha256 = "9".repeat(64)
                }
                Mode::WrongChildFlag => selected.dependencies[0].pin.inherited = true,
                Mode::DifferentChildLock => {
                    selected.source_pins = LakeSourcePins::parse(&manifest_json("base", json!([])))?
                }
                Mode::WrongRootPin => selected.evidence.pin.inherited = true,
                _ => {}
            }
        }
        budget.reserve(&selected.manifest, &selected.transport)?;
        self.evidence
            .lock()
            .unwrap()
            .push(serde_json::to_value(&selected.evidence)?);
        Ok(selected)
    }
    async fn confirm_one(
        &self,
        pin: &LakeGitPin,
        _profile: RegistryProducerProfile<'_>,
        evidence: &RegistryDependencyEvidence,
    ) -> Result<()> {
        assert!(
            self.evidence
                .lock()
                .unwrap()
                .contains(&serde_json::to_value(evidence)?)
        );
        // Refuse a public grant that was withdrawn after another package was fetched.
        ensure!(
            self.mode != Mode::RevokedAfterFetch || pin.name != "base",
            "fixture admission changed during closure resolution"
        );
        Ok(())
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
            reader: (input == KernelInput::Export).then(|| "fixture-export".to_string()),
            export_input: None,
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
        module_check_parts: false,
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
    shape: Shape,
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
    fn ordinary_dependency(&self, dep: Dep) -> PathBuf {
        self.ordinary_project()
            .join(".lake/packages")
            .join(dep.package)
            .join(dep.subdir)
    }

    fn libraries(&self, cmd: &Command) -> Result<()> {
        for dep in self.shape.deps() {
            let file = format!("{}.olean", dep.module);
            let dependency = lean_path(cmd)
                .split(':')
                .map(PathBuf::from)
                .find(|p| p.join(&file).is_file())
                .expect("every dependency library must be on LEAN_PATH");
            assert!(
                cmd.ro.iter().any(|p| dependency.starts_with(p)),
                "dependency library must be mounted read-only"
            );
            assert!(
                cmd.rw.iter().all(|p| !dependency.starts_with(p)),
                "dependency library must not be writable"
            );
            if self.mode.builds_from_registry() && self.shape.registry_eligible() {
                assert!(dependency.starts_with(self.work.join("dependencies")));
            } else {
                assert_eq!(
                    dependency,
                    self.ordinary_dependency(*dep).join(".lake/build/lib/lean")
                );
            }
            assert_eq!(std::fs::read(dependency.join(&file))?, dep.bytes);
        }
        Ok(())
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
                write(&project.join("lake-manifest.json"), lock(self.shape))?;
                let mut requires = BASE.require(DEP_COMMIT);
                if matches!(self.shape, Shape::TwoDirect | Shape::ChangedRevision) {
                    requires.push_str(&OTHER.require(if self.shape == Shape::ChangedRevision {
                        COMMIT
                    } else {
                        DEP_COMMIT
                    }));
                }
                write(
                    &project.join("lakefile.toml"),
                    format!("name = \"client\"\n{requires}[[lean_lib]]\nname = \"Client\"\n"),
                )?;
                write(
                    &project.join("Client.lean"),
                    if self.shape == Shape::TwoDirect {
                        format!("import Other\n{PROOF}")
                    } else {
                        PROOF.into()
                    },
                )?;
                write(&self.work.join("fetch-tmp/ancestry"), format!("{COMMIT}\n"))?;
                log.send(format!("{COMMIT}\n").into_bytes()).await?;
            }
            "sh" if cmd.network => {
                assert_eq!(cmd.cwd, self.ordinary_project());
                for dep in self.shape.deps() {
                    write(&self.ordinary_dependency(*dep).join(dep.source()), SOURCE)?;
                }
            }
            "lake" => {
                let selected = cmd.cwd == self.work.join("source");
                assert!(!cmd.network);
                if selected {
                    assert!(cmd.strict_dependency_readback);
                    let path = cmd
                        .argv
                        .iter()
                        .find_map(|a| a.strip_prefix("--packages="))
                        .unwrap();
                    let overrides: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(path)?)?;
                    let packages = overrides["packages"].as_array().unwrap();
                    assert_eq!(packages.len(), self.shape.deps().len());
                    for (entry, dep) in packages.iter().zip(self.shape.deps()) {
                        assert_eq!(entry["name"], dep.package);
                        assert_eq!(
                            entry["inherited"],
                            self.shape == Shape::Transitive && dep.package == "other"
                        );
                        let directory = cmd.cwd.join(entry["dir"].as_str().unwrap());
                        assert_eq!(std::fs::read(directory.join(dep.olean()))?, dep.bytes);
                    }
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
                    for dep in self.shape.deps() {
                        write(&self.ordinary_dependency(*dep).join(dep.olean()), dep.bytes)?;
                    }
                }
                if code == 0 {
                    write(
                        &cmd.cwd.join(".lake/build/lib/lean/Client.olean"),
                        b"fixture client module",
                    )?;
                }
            }
            "qed-modcheck" => {
                self.libraries(&cmd)?;
                for dep in self.shape.deps() {
                    assert!(cmd.argv.iter().any(|a| a == dep.module));
                }
                assert!(cmd.argv.iter().any(|a| a == "Client"));
                let root = cmd.argv.iter().position(|a| a == "--root").unwrap();
                write(Path::new(&cmd.argv[root + 1]), b"fixture replay root")?;
            }
            "qed-export" => {
                self.libraries(&cmd)?;
                for dep in self.shape.deps() {
                    assert!(cmd.argv.iter().any(|a| a == dep.module));
                }
                assert!(cmd.argv.iter().any(|a| a == "Client"));
                write(cmd.stdout_to.as_ref().unwrap(), EXPORT)?;
                let describe = cmd.argv.iter().position(|a| a == "--describe-out").unwrap();
                write(Path::new(&cmd.argv[describe+1]),b"{\"parts\":[\"identity\"],\"module\":\"Client\",\"line\":2}\n{\"parts\":[\"depIdentity\"],\"module\":\"Dep\",\"line\":1}\n")?;
            }
            "lean-4.33.1" | "lean4lean-4.33.1" => {
                self.libraries(&cmd)?;
                assert!(cmd.argv.iter().any(|a| a == ROOT_MODULE));
                assert!(cmd.ro.contains(&self.work.join("root")));
                if self.mode == Mode::ReplayRejected && program == "lean-4.33.1" {
                    code = 1;
                }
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

async fn run(mode: Mode, shape: Shape) -> Result<()> {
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
        shape,
        image: env.images["verify"].clone(),
        work: work.clone(),
        commands: Mutex::new(vec![]),
    };
    let resolver = Resolver {
        mode,
        shape,
        calls: AtomicUsize::new(0),
        evidence: Mutex::new(vec![]),
    };
    let blobs = LocalBlobStore::new(root.join("blobs"));
    // A project's exports are parsed in this process (`run_project_input`), never in an analysis
    // child: one that cannot start must change nothing here.
    let no_child = qed_verify::pipeline::Analyzer::child(
        "/nonexistent/qed-verify".into(),
        qed_verify::pipeline::analyze::DEFAULT_MEMORY_BYTES,
        1,
    );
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
        analyzer: &no_child,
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
    assert_eq!(
        resolver.calls.load(Ordering::Relaxed),
        if mode == Mode::Unavailable {
            1
        } else {
            shape.deps().len()
        }
    );
    assert_eq!(
        out.attestation.claim.result,
        if mode == Mode::ReplayRejected {
            RunResult::Fail
        } else {
            RunResult::Pass
        },
        "{:?}",
        out.attestation.steps
    );
    assert!(out.attestation.check_seal());
    assert!(
        out.registry_package.is_none(),
        "the fake executor did not establish independent package capture coverage"
    );
    if mode != Mode::ReplayRejected {
        assert_eq!(
            out.declarations
                .iter()
                .map(|d| d.hashes.name.as_str())
                .collect::<Vec<_>>(),
            ["identity"]
        );
    }
    assert_eq!(
        step(&out, "fetch:source").outputs["manifest_sha256"],
        sha256_hex(&lock(shape))
    );
    for kernel in &env.kernels {
        let s = step(&out, &format!("kernel:{}", kernel.name));
        assert_eq!(s.counts, kernel.counts);
        // Only a kernel whose environment names its reader records one: v4.33.1's fresh kernels
        // record none and are judged as before (qed_core::listing::CountedKernel::reader).
        assert_eq!(
            s.outputs.get("reader").and_then(|v| v.as_str()),
            kernel.reader.as_deref(),
            "{}",
            kernel.name
        );
        if mode == Mode::ReplayRejected && kernel.name == "lean-4.33.1" {
            assert_eq!(s.verdict, StepVerdict::Rejected);
        } else {
            assert_eq!(s.verdict, StepVerdict::Ok);
        }
    }
    for name in ["check:modules", "export:project", "analyze"] {
        let s = step(&out, name);
        assert!(s.counts);
        assert_eq!(s.verdict, StepVerdict::Ok);
    }
    match mode {
        Mode::Selected | Mode::ReplayRejected if shape.registry_eligible() => {
            let s = step(&out, "build:registry-project");
            assert!(s.counts);
            assert_eq!(s.verdict, StepVerdict::Ok);
            if mode == Mode::Selected {
                let capture = step(&out, "capture:registry-package");
                assert!(
                    !capture.counts && capture.verdict == StepVerdict::Fault,
                    "optional capture fault must preserve the ordinary pass"
                );
            }
            let selected = &resolver.evidence.lock().unwrap();
            assert_eq!(
                s.outputs["registry_dependencies"],
                json!(selected.as_slice())
            );
            if shape == Shape::Single {
                assert_eq!(
                    s.outputs["registry_dependency"],
                    json!({
                        "manifest_sha256": selected[0]["manifest_sha256"],
                        "transport_sha256": selected[0]["transport_sha256"],
                        "verification_id": selected[0]["verification_id"],
                        "attestation_sha256": selected[0]["attestation_sha256"],
                        "signed_head_seq": selected[0]["signed_head_seq"],
                        "signed_head_sha256": selected[0]["signed_head_sha256"],
                    })
                );
            } else {
                assert!(s.outputs["registry_dependency"].is_null());
            }
            for (evidence, dep) in selected.iter().zip(shape.deps()) {
                // The sealed coordinates include the exact source lock pin, build identity,
                // and independently checked log entry/key, not only a transport digest.
                assert_eq!(evidence["pin"]["name"], dep.package);
                assert_eq!(evidence["pin"]["repository"], "github.com/example/registry");
                assert_eq!(evidence["pin"]["commit"], DEP_COMMIT);
                assert_eq!(evidence["pin"]["subdirectory"], dep.subdir);
                assert_eq!(
                    evidence["pin"]["inherited"],
                    shape == Shape::Transitive && dep.package == "other"
                );
                assert_eq!(evidence["build_key"].as_str().unwrap().len(), 64);
                assert_eq!(evidence["log_entry_sha256"].as_str().unwrap().len(), 64);
                assert_eq!(evidence["signing_key_sha256"].as_str().unwrap().len(), 64);
                assert!(
                    evidence["log_entry_seq"].as_u64().unwrap()
                        <= evidence["signed_head_seq"].as_u64().unwrap()
                );
                let library = executor
                    .work
                    .join("dependencies")
                    .join(evidence["manifest_sha256"].as_str().unwrap());
                assert_eq!(std::fs::read(library.join(dep.olean()))?, dep.bytes);
            }
            assert!(!executor.ordinary_project().join(".lake").exists());
            assert_eq!(
                s.outputs["registry_source_lock_sha256"],
                sha256_hex(&lock(shape))
            );
            assert_eq!(
                step(&out, "check:modules").outputs["root_imports"],
                json!(if shape == Shape::Single {
                    vec!["Client", "Dep"]
                } else {
                    vec!["Client", "Dep", "Other"]
                })
            );
            assert!(
                !out.attestation
                    .steps
                    .iter()
                    .any(|s| s.name == "build:project" || s.name == "fetch:dependencies")
            );
        }
        _ => {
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
            (mode.builds_from_registry() && shape.registry_eligible()) || registry_build
        );
    }
    Ok(())
}

#[tokio::test]
async fn selected_nested_dependency_runs_full_project_replay() -> Result<()> {
    run(Mode::Selected, Shape::Single).await
}
#[tokio::test]
async fn unavailable_registry_uses_ordinary_nested_dependency() -> Result<()> {
    run(Mode::Unavailable, Shape::Single).await
}
#[tokio::test]
async fn optional_build_failure_uses_ordinary_nested_dependency() -> Result<()> {
    run(Mode::BuildFailed, Shape::Single).await
}

#[tokio::test]
async fn two_independently_selected_direct_pins_are_fully_replayed() -> Result<()> {
    run(Mode::Selected, Shape::TwoDirect).await
}
#[tokio::test]
async fn direct_and_inherited_pins_are_fully_replayed() -> Result<()> {
    run(Mode::Selected, Shape::Transitive).await
}
#[tokio::test]
async fn committed_child_lineage_cannot_be_replaced_or_omitted() -> Result<()> {
    for mode in [
        Mode::MissingCommittedChild,
        Mode::DifferentChildTransport,
        Mode::DifferentChildVerification,
        Mode::DifferentChildEntry,
        Mode::DifferentChildHead,
        Mode::DifferentChildKey,
        Mode::WrongChildFlag,
        Mode::DifferentChildLock,
        Mode::WrongRootPin,
    ] {
        run(mode, Shape::Transitive).await?;
    }
    Ok(())
}
#[tokio::test]
async fn changed_second_pin_rejects_old_selection_and_falls_back() -> Result<()> {
    run(Mode::Selected, Shape::ChangedRevision).await
}
#[tokio::test]
async fn unreachable_inherited_pin_uses_ordinary_checkout() -> Result<()> {
    run(Mode::Selected, Shape::UnreachableInherited).await
}

#[tokio::test]
async fn missing_second_package_does_not_use_partial_registry_stage() -> Result<()> {
    run(Mode::MissingSecond, Shape::TwoDirect).await
}

#[tokio::test]
async fn admission_withdrawn_between_deliveries_uses_ordinary_checkout() -> Result<()> {
    run(Mode::RevokedAfterFetch, Shape::TwoDirect).await
}

#[tokio::test]
async fn selected_closure_does_not_bypass_a_counting_kernel_rejection() -> Result<()> {
    run(Mode::ReplayRejected, Shape::TwoDirect).await
}

#[test]
fn spool_budget_checks_total_and_per_package_bytes_and_objects() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (_, tc, profile) = environment(temp.path())?;
    let mut d = selection(
        RegistryProducerProfile {
            toolchain: &tc,
            build: &profile,
        },
        temp.path(),
        BASE,
        None,
    )?;
    let budget = RegistryDependencyBudget::default();
    // Reserve by logical bytes, not deduplicated SHA-256. The budget is checked before download.
    for f in &mut d.manifest.files {
        f.size = 0;
    }
    d.transport.archives[0].bytes = 0;
    d.manifest.files[0].size = 128 << 20;
    let remaining = budget
        .reserve(&d.manifest, &d.transport)?
        .reserve(&d.manifest, &d.transport)?;
    assert!(remaining.reserve(&d.manifest, &d.transport).is_err());
    d.manifest.files[0].size += 1;
    assert!(budget.reserve(&d.manifest, &d.transport).is_err());
    // Object caps apply independently of bytes.
    d.manifest.files[0].size = 0;
    d.manifest.files = vec![d.manifest.files[0].clone(); 1023];
    let remaining = budget
        .reserve(&d.manifest, &d.transport)?
        .reserve(&d.manifest, &d.transport)?;
    assert!(remaining.reserve(&d.manifest, &d.transport).is_err());
    d.manifest.files.push(d.manifest.files[0].clone());
    assert!(budget.reserve(&d.manifest, &d.transport).is_err());
    Ok(())
}
