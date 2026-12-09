//! Opt-in native qualification for a known benign two-module package. Run with a pinned
//! Lean 4.33.1 toolchain and its separately built `qed-view-report` binary. This runs only
//! fixture code locally, without testing the production sandbox or admission.
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use qed_core::package::{
    ArtifactRole, BuildInputs, ImportPart, Layout, PACKAGE_BUILD_SCHEMA, PartKind, Platform,
    SourceTreeEntry, ToolchainModuleParts,
};
use qed_verify::{
    import_observation::{self as obs, Mode, Root, RootRole},
    lake_capture::measure,
    local::{Command, Outcome},
    package_build::PackageBuildPlan,
    package_producer::{StockHashPlan, assemble},
    package_view::{OrdinaryPackageViewBindings, project_ordinary_module},
    source_inventory::capture_source_tree,
};

async fn run(command: &Command) -> Vec<u8> {
    let output = tokio::time::timeout(
        command.timeout,
        tokio::process::Command::new(&command.argv[0])
            .args(&command.argv[1..])
            .env_clear()
            .envs(command.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&command.cwd)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if let Some(path) = &command.stdout_to {
        fs::write(path, &output.stdout).unwrap();
    }
    output.stdout
}
fn write(root: &Path, path: &str, bytes: &[u8]) {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}
fn sha(path: &Path) -> String {
    qed_core::sha256_hex(&fs::read(path).unwrap())
}

#[tokio::test]
#[ignore = "requires QED_TEST_LEAN_4331 and QED_TEST_VIEW_REPORT native binaries"]
async fn ordinary_base_build_project_measure_and_assemble() {
    let toolchain = PathBuf::from(std::env::var_os("QED_TEST_LEAN_4331").unwrap())
        .canonicalize()
        .unwrap();
    let observer = PathBuf::from(std::env::var_os("QED_TEST_VIEW_REPORT").unwrap())
        .canonicalize()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let work = root.join("work");
    let project = work.join("source");
    write(
        &project,
        "Base/Core.lean",
        b"namespace Base\ntheorem zero_add (n : Nat) : 0 + n = n := Nat.zero_add n\nend Base\n",
    );
    write(
        &project,
        "Base/Unused.lean",
        b"namespace Base\ntheorem unused (n : Nat) : n = n := rfl\nend Base\n",
    );
    write(&project, "lean-toolchain", b"leanprover/lean4:v4.33.1\n");
    write(&project,"lakefile.toml",b"name = \"base\"\ndefaultTargets = [\"Base\"]\n[[lean_lib]]\nname = \"Base\"\nglobs = [\"Base.+\"]\n");
    write(&project,"lake-manifest.json",b"{\"version\":\"1.2.0\",\"packagesDir\":\".lake/packages\",\"packages\":[],\"name\":\"base\",\"lakeDir\":\".lake\",\"fixedToolchain\":false}\n");
    // Capture the exact source before adding Lake's code-owned mounts.
    let source = capture_source_tree(&project).unwrap();
    for path in [
        "source/.lake/build",
        "source/.lake/config",
        "source/.lake/packages",
        "home",
        "tmp",
        "dependencies",
        "lake-cache",
        "control",
    ] {
        fs::create_dir_all(work.join(path)).unwrap();
    }
    write(&work, "control/lake-config.toml", b"");
    let plan =
        PackageBuildPlan::prepare(&work, &toolchain, &[], None, Duration::from_secs(120)).unwrap();
    run(plan.command()).await;
    // This native test does not mount a production RO filesystem. Independently confirm the
    // source inputs did not change, while production must enforce immutability during the build.
    for entry in &source.entries {
        if let SourceTreeEntry::File { path, sha256, .. } = entry {
            assert_eq!(&sha(&project.join(path)), sha256);
        }
    }
    let names = vec!["Base.Core".to_string(), "Base.Unused".to_string()];
    let measured = measure(
        &project,
        &work.join("lake-cache"),
        plan.mapping_path(),
        &names,
    )
    .unwrap();
    assert_eq!(measured.modules().len(), 2);
    let hash_work = root.join("stock-hash");
    fs::create_dir(&hash_work).unwrap();
    let hash_plan = StockHashPlan::prepare(&hash_work, &project, &toolchain, &measured).unwrap();
    run(hash_plan.command()).await;
    let hashes = hash_plan
        .finish(
            &Outcome {
                exit_code: Some(0),
                ..Outcome::default()
            },
            &measured,
        )
        .unwrap();
    let tc = toolchain.join("lib/lean");
    let own = project.join(".lake/build/lib/lean");
    let roots = [
        Root {
            path: tc.clone(),
            role: RootRole::Toolchain,
        },
        Root {
            path: own.clone(),
            role: RootRole::Solution,
        },
    ];
    let mut bound = Vec::new();
    for name in &names {
        let cmd = Command {
            argv: vec![
                observer.display().to_string(),
                "--module".into(),
                name.clone(),
                "--root".into(),
                tc.display().to_string(),
                "--root".into(),
                own.display().to_string(),
            ],
            env: vec![
                ("LEAN_SYSROOT".into(), toolchain.display().to_string()),
                (
                    "LEAN_PATH".into(),
                    format!("{}:{}", tc.display(), own.display()),
                ),
                ("HOME".into(), work.join("home").display().to_string()),
                ("TMPDIR".into(), work.join("tmp").display().to_string()),
            ],
            cwd: root.clone(),
            timeout: Duration::from_secs(120),
            ..Command::default()
        };
        let report = serde_json::from_slice(&run(&cmd).await).unwrap();
        bound.push(obs::bind(report, &roots, Mode::Module, name).unwrap());
    }
    // Qualification only: independently read the complete loaded groups of pinned toolchain
    // files for this fixture. This subset is not a full toolchain manifest or provenance proof.
    let mut inventory = Vec::new();
    for module in &bound[0].observation.modules {
        assert_eq!(module.oleans[0].root_index, 0);
        let prefix = module.module.replace('.', "/");
        let parts = [
            (PartKind::Olean, "olean"),
            (PartKind::OleanServer, "olean.server"),
            (PartKind::OleanPrivate, "olean.private"),
            (PartKind::IrSig, "ir.sig"),
            (PartKind::Ir, "ir"),
        ]
        .into_iter()
        .map(|(kind, ext)| ImportPart {
            kind,
            sha256: sha(&tc.join(format!("{prefix}.{ext}"))),
        })
        .collect();
        inventory.push(ToolchainModuleParts {
            module: module.module.clone(),
            parts,
        });
    }
    inventory.sort_by(|a, b| a.module.cmp(&b.module));
    // The other run identities are explicit fixture placeholders; no real provenance or
    // toolchain-wide admission is claimed by this native local qualification.
    let tc_sha = qed_core::canonical::sha256_of_serializable(&inventory).unwrap();
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: "base".into(),
        repository: "github.com/example/base".into(),
        commit: "1".repeat(40),
        subdirectory: String::new(),
        source_tree_sha256: source.digest().unwrap(),
        toolchain_manifest_sha256: tc_sha.clone(),
        platform: Platform {
            os: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            variant: String::new(),
        },
        build_profile_sha256: qed_core::sha256_hex(b"ordinary native qualification fixture"),
        dependency_edges: vec![],
        declared_inputs: vec![],
    };
    let projections: Vec<_> = bound
        .iter()
        .zip(&names)
        .map(|(report, name)| {
            project_ordinary_module(
                report,
                name,
                &sha(&project.join(format!("{}.lean", name.replace('.', "/")))),
                &OrdinaryPackageViewBindings {
                    toolchain_manifest_sha256: &tc_sha,
                    toolchain_modules: &inventory,
                    local_root_index: 1,
                    dependency: None,
                },
            )
            .unwrap()
        })
        .collect();
    let result = assemble(
        build,
        &source,
        Layout {
            version: "registry-v1".into(),
            module_roots: vec!["Base".into()],
        },
        projections,
        measured,
        hashes,
    )
    .unwrap();
    assert_eq!(result.manifest.modules.len(), 2);
    assert_eq!(result.manifest.files.len(), 13);
    assert_eq!(result.capture.transport.archives.len(), 2);
    assert_eq!(result.manifest_sha256, result.manifest.digest().unwrap());
    result
        .capture
        .transport
        .validate(&result.manifest_sha256, &result.capture.mapping)
        .unwrap();
    for artifact in &result.manifest.files {
        assert_eq!(artifact.sha256, sha(&project.join(&artifact.path)));
        if artifact.role != ArtifactRole::Source && !artifact.path.ends_with(".trace") {
            assert_eq!(
                artifact.lake_hash.as_deref(),
                Some(
                    fs::read_to_string(project.join(format!("{}.hash", artifact.path)))
                        .unwrap()
                        .as_str()
                )
            );
        }
    }
    println!(
        "native package {}, modules {}, files {}, map rows {}, normalized bytes {}",
        result.manifest_sha256,
        result.manifest.modules.len(),
        result.manifest.files.len(),
        result.capture.mapping.rows().len(),
        result
            .normalized_views
            .values()
            .map(Vec::len)
            .sum::<usize>()
    );
}
