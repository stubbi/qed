use std::{fs, path::Path, time::Duration};

use qed_verify::{local::Stage, package_build::PackageBuildPlan};

fn staged(root: &Path, with_dependency: bool) -> (std::path::PathBuf, std::path::PathBuf) {
    let work = root.join("run");
    let toolchain = root.join("toolchain");
    fs::create_dir_all(toolchain.join("bin")).unwrap();
    fs::write(toolchain.join("bin/lake"), b"fixture tool identity").unwrap();
    for dir in [
        "source/.lake/build",
        "source/.lake/config",
        "source/.lake/packages",
        "dependencies",
        "lake-cache",
        "control",
        "home",
        "tmp",
    ] {
        fs::create_dir_all(work.join(dir)).unwrap();
    }
    fs::write(work.join("control/lake-config.toml"), b"").unwrap();
    if with_dependency {
        fs::create_dir(work.join("dependencies").join("a".repeat(64))).unwrap();
        fs::create_dir(work.join("lake-cache/artifacts")).unwrap();
        fs::create_dir(work.join("lake-cache/outputs")).unwrap();
        fs::write(work.join("control/lake-packages.json"), b"fixture override").unwrap();
    }
    (work, toolchain)
}

#[test]
fn package_build_uses_only_generated_writable_paths_and_disables_remote_fetch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (work, toolchain) = staged(&root, false);
    let plan =
        PackageBuildPlan::prepare(&work, &toolchain, &[], None, Duration::from_secs(120)).unwrap();
    let cmd = plan.command();
    assert_eq!(cmd.cwd, work.join("source"));
    assert!(!cmd.network);
    assert_eq!(cmd.stage, Stage::Build);
    assert!(cmd.strict_dependency_readback);
    assert_eq!(
        cmd.rw,
        [
            work.join("source/.lake/build"),
            work.join("source/.lake/config"),
            work.join("lake-cache"),
        ]
    );
    assert_eq!(cmd.scratch, [work.join("home"), work.join("tmp")]);
    assert!(cmd.ro.contains(&work.join("source")));
    assert!(cmd.ro.contains(&work.join("control")));
    assert!(cmd.ro.contains(&toolchain));
    assert!(cmd.argv.iter().any(|arg| arg == "--no-cache"));
    assert!(cmd.argv.iter().any(|arg| arg == "--file=lakefile.toml"));
    assert!(cmd.argv.iter().any(|arg| arg == "-o"));
    assert_eq!(plan.mapping_path(), work.join("lake-cache/mappings.jsonl"));
    let env: std::collections::BTreeMap<_, _> = cmd.env.iter().cloned().collect();
    assert_eq!(env.get("LAKE_ARTIFACT_CACHE").unwrap(), "true");
    assert_eq!(env.get("LAKE_RESTORE_ARTIFACTS").unwrap(), "true");
    assert!(!env.contains_key("LAKE_CACHE_ARTIFACT_ENDPOINT"));
}

#[test]
fn build_overrides_are_bound_to_exact_selected_dependency_mounts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (work, toolchain) = staged(&root, true);
    let manifests = vec!["a".repeat(64)];
    let override_sha = qed_core::sha256_hex(b"fixture override");
    let plan = PackageBuildPlan::prepare(
        &work,
        &toolchain,
        &manifests,
        Some(&override_sha),
        Duration::from_secs(120),
    )
    .unwrap();
    let cmd = plan.command();
    assert!(cmd.ro.contains(&work.join("dependencies")));
    assert!(cmd.argv.iter().any(|arg| arg
        == &format!(
            "--packages={}",
            work.join("control/lake-packages.json").display()
        )));
    assert!(
        cmd.rw
            .iter()
            .chain(&cmd.scratch)
            .all(|p| !work.join("dependencies").starts_with(p))
    );
    assert!(
        PackageBuildPlan::prepare(
            &work,
            &toolchain,
            &manifests,
            Some(&"b".repeat(64)),
            Duration::from_secs(120)
        )
        .is_err()
    );
    assert!(
        PackageBuildPlan::prepare(&work, &toolchain, &[], None, Duration::from_secs(120)).is_err()
    );
}

#[test]
fn build_requires_fresh_output_and_valid_deadline() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (work, toolchain) = staged(&root, false);
    let prepare = |timeout| PackageBuildPlan::prepare(&work, &toolchain, &[], None, timeout);
    assert!(prepare(Duration::ZERO).is_err());
    assert!(prepare(Duration::from_secs(1801)).is_err());
    fs::write(work.join("source/.lake/build/old.olean"), b"old output").unwrap();
    assert!(prepare(Duration::from_secs(120)).is_err());
}

#[test]
fn control_configuration_must_be_new_and_exact() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (work, toolchain) = staged(&root, false);
    let prepare =
        || PackageBuildPlan::prepare(&work, &toolchain, &[], None, Duration::from_secs(120));
    fs::write(work.join("control/lake-config.toml"), b"nonempty").unwrap();
    assert!(prepare().is_err());
    fs::write(work.join("control/lake-config.toml"), b"").unwrap();
    fs::write(work.join("lake-cache/mappings.jsonl"), b"old mapping").unwrap();
    assert!(prepare().is_err());
}

#[test]
fn control_file_requires_independent_regular_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (work, toolchain) = staged(&root, false);
    fs::hard_link(
        work.join("control/lake-config.toml"),
        root.join("config-copy"),
    )
    .unwrap();
    assert!(
        PackageBuildPlan::prepare(&work, &toolchain, &[], None, Duration::from_secs(120)).is_err()
    );
}
