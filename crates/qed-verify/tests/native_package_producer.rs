//! Opt-in native qualification for a known benign two-module package. Run with a pinned
//! Lean 4.33.1 toolchain, its independently captured toolchain manifest and separately built
//! `qed-view-report` binary. This runs only fixture code locally under macOS sandbox-exec,
//! without testing the production sandbox or admission.
#![cfg(target_os = "macos")]
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use qed_core::package::{
    ArtifactRole, BuildInputs, ClosureRequest, DependencyEdge, Layout, PACKAGE_BUILD_SCHEMA,
    RegistryBuildProfile, Scope, SelectedPackage, SourceTreeEntry, ToolchainManifest,
    ToolchainSelection, resolve_closure,
};
use qed_verify::{
    import_observation::{FrozenImportHashes, Mode, Observer, Root, RootRole},
    lake_capture::measure,
    local::{Command, Outcome},
    package_build::PackageBuildPlan,
    package_producer::{StockHashPlan, assemble},
    package_view::{OrdinaryPackageViewBindings, project_ordinary_module},
    registry_build::{RegistryBuildPlan, RegistryBuildSpec},
    registry_delivery::{FrozenArtifactDirectory, SelectedDelivery, stage},
    source_inventory::capture_source_tree,
};

async fn run(command: &Command) -> Vec<u8> {
    assert!(!command.network);
    let mut profile =
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n".to_string();
    for dir in command.rw.iter().chain(&command.scratch) {
        assert_eq!(dir.canonicalize().unwrap(), *dir);
        profile.push_str(&format!(
            "(allow file-write* (subpath {}))\n",
            serde_json::to_string(dir.to_str().unwrap()).unwrap()
        ));
    }
    let start = Instant::now();
    let output = tokio::time::timeout(
        command.timeout,
        tokio::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile])
            .args(&command.argv)
            .env_clear()
            .envs(command.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&command.cwd)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    println!(
        "native {:?} {:.3}s",
        command.stage,
        start.elapsed().as_secs_f64()
    );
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
#[ignore = "requires QED_TEST_LEAN_4331, QED_TEST_VIEW_REPORT and QED_TEST_TOOLCHAIN_MANIFEST"]
async fn ordinary_base_build_assemble_deliver_and_build_mid() {
    let toolchain = PathBuf::from(std::env::var_os("QED_TEST_LEAN_4331").unwrap())
        .canonicalize()
        .unwrap();
    let observer = PathBuf::from(std::env::var_os("QED_TEST_VIEW_REPORT").unwrap())
        .canonicalize()
        .unwrap();
    let tc_manifest = ToolchainManifest::from_canonical(
        &fs::read(std::env::var_os("QED_TEST_TOOLCHAIN_MANIFEST").unwrap()).unwrap(),
    )
    .unwrap();
    let tc_sha = tc_manifest.digest().unwrap();
    let build_profile = RegistryBuildProfile::new(tc_manifest.release(), &"a".repeat(64)).unwrap();
    // The image digest here is an explicit fixture identity. The native binary and
    // distribution were measured separately; no production image receipt is claimed.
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
    // Native sandbox-exec denies writes outside the explicit writable and scratch roots.
    // Independently confirm the source inputs did not change.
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
    let mut cache = FrozenImportHashes::new(&toolchain, &tc_manifest, &tc_sha, &roots).unwrap();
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
        bound.push(
            cache
                .bind(report, Mode::Module, name, Observer::Lean)
                .unwrap(),
        );
    }
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: "base".into(),
        repository: "github.com/example/base".into(),
        commit: "1".repeat(40),
        subdirectory: String::new(),
        source_tree_sha256: source.digest().unwrap(),
        toolchain_manifest_sha256: tc_sha.clone(),
        platform: tc_manifest.platform().clone(),
        build_profile_sha256: build_profile.digest().unwrap(),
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
                    toolchain_modules: tc_manifest.modules(),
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

    // Transfer only the exact objects in the assembled descriptors to a separate
    // frozen fixture store. No producer's working tree, sidecar or cache output
    // record is copied into the consumer.
    let store = root.join("store");
    fs::create_dir(&store).unwrap();
    for file in &result.manifest.files {
        write(
            &store,
            &file.sha256,
            &fs::read(project.join(&file.path)).unwrap(),
        );
    }
    for archive in &result.capture.transport.archives {
        write(
            &store,
            &archive.sha256,
            &fs::read(
                work.join("lake-cache/artifacts")
                    .join(format!("{}.ltar", archive.lake_hash)),
            )
            .unwrap(),
        );
    }
    let original_store = snapshot(&store);
    let original_store_dirs = directory_snapshot(&store);
    assert!(original_store.values().all(|e| e.4 == 1));
    let mid = root.join("mid");
    let mid_project = mid.join("source");
    for child in [
        "source",
        "dependencies",
        "lake-cache",
        "control",
        "home",
        "tmp",
    ] {
        fs::create_dir_all(mid.join(child)).unwrap();
    }
    let mapping = fs::read(plan.mapping_path()).unwrap();
    let transport_sha256 = result
        .capture
        .transport
        .digest(&result.manifest_sha256, &result.capture.mapping)
        .unwrap();
    let delivery_start = Instant::now();
    stage(
        &mid,
        &[SelectedDelivery {
            manifest_sha256: &result.manifest_sha256,
            manifest: &result.manifest,
            source_tree: &source,
            transport_sha256: &transport_sha256,
            transport: &result.capture.transport,
            raw_mapping: &mapping,
        }],
        &FrozenArtifactDirectory::new(&store).unwrap(),
    )
    .unwrap();
    println!(
        "native delivery {:.3}s",
        delivery_start.elapsed().as_secs_f64()
    );
    let dep = mid.join("dependencies").join(&result.manifest_sha256);
    let frozen_dep = snapshot(&dep);
    let frozen_dep_dirs = directory_snapshot(&dep);
    assert!(frozen_dep.values().all(|e| e.4 == 1));
    let seed_cache = snapshot(&mid.join("lake-cache"));
    assert!(seed_cache.values().all(|e| e.4 == 1));
    assert_eq!(seed_cache.len(), 2 * 5); // olean, ilean, c, ltar and output record per module
    assert!(!dep.join(".lake/config").exists());
    assert!(!dep.join(".lake/build/ir/Base/Core.ltar").exists());
    assert!(!dep.join(".lake/build/ir/Base/Core.setup.json").exists());
    write(
        &mid_project,
        "Mid/Core.lean",
        b"import Base.Core\ntheorem mid_add (n : Nat) : 0 + n = n := Base.zero_add n\n",
    );
    write(
        &mid_project,
        "lean-toolchain",
        b"leanprover/lean4:v4.33.1\n",
    );
    write(&mid_project,"lakefile.toml",format!("name = \"mid\"\ndefaultTargets = [\"Mid\"]\n[[require]]\nname = \"base\"\ngit = \"https://github.com/example/base\"\nrev = \"{}\"\n[[lean_lib]]\nname = \"Mid\"\nglobs = [\"Mid.+\"]\n",result.manifest.build.commit).as_bytes());
    write(&mid_project,"lake-manifest.json",&serde_json::to_vec(&serde_json::json!({
        "version":"1.2.0","packagesDir":".lake/packages","name":"mid","lakeDir":".lake","fixedToolchain":false,
        "packages":[{"type":"git","name":"base","scope":"","inherited":false,"configFile":"lakefile.toml","manifestFile":"lake-manifest.json","url":"https://github.com/example/base","rev":result.manifest.build.commit,"inputRev":result.manifest.build.commit,"subDir":null}]
    })).unwrap());
    let mid_source = capture_source_tree(&mid_project).unwrap();
    let mut mid_inputs = result.manifest.build.clone();
    mid_inputs.package = "mid".into();
    mid_inputs.repository = "github.com/example/mid".into();
    mid_inputs.source_tree_sha256 = mid_source.digest().unwrap();
    mid_inputs.dependency_edges = vec![DependencyEdge {
        name: "base".into(),
        build_key: result.manifest.build_key.clone(),
        manifest_sha256: result.manifest_sha256.clone(),
        role: "lean".into(),
        options: BTreeMap::new(),
    }];
    let request = ClosureRequest {
        scope: Scope::Public,
        toolchain_manifest_sha256: tc_sha.clone(),
        build_profile_sha256: mid_inputs.build_profile_sha256.clone(),
        platform: mid_inputs.platform.clone(),
        layout_version: "registry-v1".into(),
        dependencies: mid_inputs.dependency_edges.clone(),
    };
    let tc_roots: Vec<_> = tc_manifest.roots().iter().map(|r| r.to_string()).collect();
    // These qualification flags are local fixture assumptions only; production admission
    // must independently establish them before selecting any artifact source.
    let closure = resolve_closure(
        &request,
        &ToolchainSelection {
            manifest_sha256: &tc_sha,
            platform: tc_manifest.platform(),
            roots: &tc_roots,
            modules: tc_manifest.modules(),
            authorized_for: Scope::Public,
            qualified: true,
        },
        &[SelectedPackage {
            manifest_sha256: &result.manifest_sha256,
            scoped_build: result.manifest.build.scoped(Scope::Public).unwrap(),
            manifest: &result.manifest,
            authorized_for: Scope::Public,
            admitted_and_redistributable: true,
        }],
    )
    .unwrap();
    let mid_plan = RegistryBuildPlan::prepare(RegistryBuildSpec {
        work: &mid,
        toolchain: &toolchain,
        toolchain_manifest: &tc_manifest,
        build_profile: &build_profile,
        inputs: &mid_inputs,
        source_tree: &mid_source,
        closure: &closure,
        selected_packages: &[&result.manifest],
        timeout: Duration::from_secs(120),
    })
    .unwrap();
    assert!(mid_plan.command().ro.contains(&mid.join("dependencies")));
    let output = String::from_utf8(run(mid_plan.command()).await).unwrap();
    println!("native Mid output:\n{output}");
    assert!(output.contains("Built Mid.Core"));
    assert!(!output.contains("Built Base"));
    let setup: serde_json::Value = serde_json::from_slice(
        &fs::read(mid_project.join(".lake/build/ir/Mid/Core.setup.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        setup["importArts"]["Base.Core"],
        serde_json::json!([[dep
            .join(".lake/build/lib/lean/Base/Core.olean")
            .to_str()
            .unwrap()]])
    );
    assert!(
        mid_project
            .join(".lake/build/lib/lean/Mid/Core.olean")
            .is_file()
    );
    let new_map =
        qed_core::package::LakeMapping::parse(&fs::read(mid_plan.mapping_path()).unwrap()).unwrap();
    assert_eq!(new_map.rows().len(), 1);
    assert!(
        !result
            .capture
            .mapping
            .rows()
            .iter()
            .any(|r| r.input_hash == new_map.rows()[0].input_hash)
    );
    assert_eq!(snapshot(&dep), frozen_dep);
    assert_eq!(directory_snapshot(&dep), frozen_dep_dirs);
    assert_eq!(snapshot(&store), original_store);
    assert_eq!(directory_snapshot(&store), original_store_dirs);
    let after = snapshot(&mid.join("lake-cache"));
    for (path, entry) in seed_cache {
        assert_eq!(
            after.get(&path),
            Some(&entry),
            "seed changed: {}",
            path.display()
        );
    }
    println!(
        "derived delivery: two frozen Base modules, ten exact private seed files, one new Mid mapping, no Base rebuild"
    );
}

// Every regular file identity, including unchanged mode and mtime; directory
// creation times are not used to compare a writable cache that gets new entries.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (String, u32, i64, i64, u64)> {
    fn walk(
        root: &Path,
        path: &Path,
        result: &mut BTreeMap<PathBuf, (String, u32, i64, i64, u64)>,
    ) {
        let meta = path.symlink_metadata().unwrap();
        if meta.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(root, &entry.unwrap().path(), result);
            }
        } else {
            assert!(meta.is_file());
            result.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                (
                    sha(path),
                    meta.mode(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.nlink(),
                ),
            );
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}

fn directory_snapshot(root: &Path) -> BTreeMap<PathBuf, (u32, i64, i64)> {
    fn walk(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, (u32, i64, i64)>) {
        let meta = path.symlink_metadata().unwrap();
        if meta.is_dir() {
            result.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                (meta.mode(), meta.mtime(), meta.mtime_nsec()),
            );
            for entry in fs::read_dir(path).unwrap() {
                walk(root, &entry.unwrap().path(), result);
            }
        } else {
            assert!(meta.is_file());
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}
