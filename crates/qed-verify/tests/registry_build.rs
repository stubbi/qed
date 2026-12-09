use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use qed_core::package::{
    BuildInputs, ClosurePlan, ClosureRequest, ImportPart, PACKAGE_BUILD_SCHEMA, PartKind, Platform,
    RegistryBuildProfile, Scope, SourceTree, ToolchainManifest, ToolchainModuleParts,
    ToolchainSelection, resolve_closure,
};
use qed_verify::{
    registry_build::{RegistryBuildPlan, RegistryBuildSpec},
    source_inventory::capture_source_tree,
};

fn setup(
    root: &Path,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    SourceTree,
    BuildInputs,
    ClosurePlan,
    ToolchainManifest,
    RegistryBuildProfile,
) {
    let work = root.join("run");
    let toolchain = root.join("toolchain");
    fs::create_dir_all(toolchain.join("bin")).unwrap();
    fs::write(toolchain.join("bin/lake"), b"fixture lake").unwrap();
    fs::write(toolchain.join("bin/lean"), b"fixture lean").unwrap();
    for dir in [
        "source",
        "dependencies",
        "lake-cache",
        "control",
        "home",
        "tmp",
    ] {
        let p = work.join(dir);
        fs::create_dir_all(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let source = work.join("source");
    for (name, bytes) in [
        ("lakefile.toml", "name = \"base\"\n"),
        ("lean-toolchain", "leanprover/lean4:v4.33.1\n"),
        (
            "lake-manifest.json",
            r#"{"version":"1.2.0","name":"base","lakeDir":".lake","packagesDir":".lake/packages","fixedToolchain":false,"packages":[]}"#,
        ),
        ("Base.lean", "theorem base : True := True.intro\n"),
    ] {
        let p = source.join(name);
        fs::write(&p, bytes).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let source_tree = capture_source_tree(&source).unwrap();
    let platform = Platform {
        os: "linux".into(),
        architecture: "amd64".into(),
        variant: String::new(),
    };
    let tc_manifest = ToolchainManifest::new(
        "leanprover/lean4:v4.33.1".into(),
        platform.clone(),
        "b".repeat(64),
        qed_core::sha256_hex(b"fixture lean"),
        qed_core::sha256_hex(b"fixture lake"),
        vec![ToolchainModuleParts {
            module: "Init".into(),
            parts: vec![ImportPart {
                kind: PartKind::Olean,
                sha256: "d".repeat(64),
            }],
        }],
    )
    .unwrap();
    let profile = RegistryBuildProfile::new(tc_manifest.release(), &"c".repeat(64)).unwrap();
    let inputs = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: "base".into(),
        repository: "github.com/example/base".into(),
        commit: "a".repeat(40),
        subdirectory: String::new(),
        source_tree_sha256: source_tree.digest().unwrap(),
        toolchain_manifest_sha256: tc_manifest.digest().unwrap(),
        platform,
        build_profile_sha256: profile.digest().unwrap(),
        dependency_edges: vec![],
        declared_inputs: vec![],
    };
    let request = ClosureRequest {
        scope: Scope::Public,
        toolchain_manifest_sha256: inputs.toolchain_manifest_sha256.clone(),
        build_profile_sha256: inputs.build_profile_sha256.clone(),
        platform: inputs.platform.clone(),
        layout_version: "registry-v1".into(),
        dependencies: vec![],
    };
    let roots = ["Init".into()];
    let selection = ToolchainSelection {
        manifest_sha256: &request.toolchain_manifest_sha256,
        platform: &request.platform,
        roots: &roots,
        modules: tc_manifest.modules(),
        authorized_for: Scope::Public,
        qualified: true,
    };
    let plan = resolve_closure(&request, &selection, &[]).unwrap();
    (
        work,
        toolchain,
        source_tree,
        inputs,
        plan,
        tc_manifest,
        profile,
    )
}

fn spec<'a>(
    work: &'a Path,
    toolchain: &'a Path,
    inputs: &'a BuildInputs,
    source_tree: &'a SourceTree,
    closure: &'a ClosurePlan,
    tc_manifest: &'a ToolchainManifest,
    profile: &'a RegistryBuildProfile,
) -> RegistryBuildSpec<'a> {
    RegistryBuildSpec {
        work,
        toolchain,
        toolchain_manifest: tc_manifest,
        build_profile: profile,
        inputs,
        source_tree,
        closure,
        selected_packages: &[],
        timeout: Duration::from_secs(120),
    }
}

#[test]
fn prepared_build_binds_actual_source_and_exact_closure_before_staging() {
    let temp = tempfile::tempdir().unwrap();
    let (work, tc, source, inputs, closure, tc_manifest, profile) =
        setup(&temp.path().canonicalize().unwrap());
    let bound = RegistryBuildPlan::prepare(spec(
        &work,
        &tc,
        &inputs,
        &source,
        &closure,
        &tc_manifest,
        &profile,
    ))
    .unwrap();
    assert_eq!(bound.build_key(), inputs.key().unwrap());
    assert_eq!(bound.source_tree_sha256(), inputs.source_tree_sha256);
    assert_eq!(bound.closure_sha256(), closure.digest().unwrap());
    assert!(work.join("source/.lake/build").is_dir());
    assert!(bound.command().ro.contains(&work.join("source")));
    assert!(bound.override_sha256().is_none());
}

#[test]
fn wrong_source_or_profile_refuses_before_output_scaffold() {
    let temp = tempfile::tempdir().unwrap();
    let (work, tc, source, mut inputs, closure, tc_manifest, profile) =
        setup(&temp.path().canonicalize().unwrap());
    inputs.build_profile_sha256 = "e".repeat(64);
    assert!(
        RegistryBuildPlan::prepare(spec(
            &work,
            &tc,
            &inputs,
            &source,
            &closure,
            &tc_manifest,
            &profile
        ))
        .is_err()
    );
    assert!(!work.join("source/.lake").exists());
    inputs.build_profile_sha256 = closure.request().build_profile_sha256.clone();
    fs::write(
        work.join("source/Base.lean"),
        "theorem changed : True := True.intro\n",
    )
    .unwrap();
    assert!(
        RegistryBuildPlan::prepare(spec(
            &work,
            &tc,
            &inputs,
            &source,
            &closure,
            &tc_manifest,
            &profile
        ))
        .is_err()
    );
    assert!(!work.join("source/.lake").exists());
}

#[test]
fn exact_toolchain_binary_is_required() {
    let temp = tempfile::tempdir().unwrap();
    let (work, tc, source, inputs, closure, tc_manifest, profile) =
        setup(&temp.path().canonicalize().unwrap());
    fs::write(tc.join("bin/lake"), b"another lake").unwrap();
    assert!(
        RegistryBuildPlan::prepare(spec(
            &work,
            &tc,
            &inputs,
            &source,
            &closure,
            &tc_manifest,
            &profile
        ))
        .is_err()
    );
    assert!(!work.join("source/.lake").exists());
}

#[test]
fn exact_build_image_and_terminal_readback_are_required() {
    use qed_verify::{
        local::Outcome,
        telemetry::{KubernetesPodTiming, StrictDependencyReadback},
    };
    let temp = tempfile::tempdir().unwrap();
    let (work, tc, source, inputs, closure, tc_manifest, profile) =
        setup(&temp.path().canonicalize().unwrap());
    let bound = RegistryBuildPlan::prepare(spec(
        &work,
        &tc,
        &inputs,
        &source,
        &closure,
        &tc_manifest,
        &profile,
    ))
    .unwrap();
    let image = format!(
        "ghcr.io/stubbi/qed-verify@sha256:{}",
        profile.verifier_image_sha256()
    );
    let mut outcome = Outcome {
        exit_code: Some(0),
        ..Outcome::default()
    };
    assert!(bound.check_execution(&image, &outcome).is_err());
    outcome.kubernetes_pod_timing = Some(KubernetesPodTiming {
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
            image: image.clone(),
            image_id: image.clone(),
            exit_code: Some(0),
            signal: None,
        }),
        ..KubernetesPodTiming::default()
    });
    bound.check_execution(&image, &outcome).unwrap();
    assert!(
        bound
            .check_execution(
                &format!("ghcr.io/stubbi/qed-verify@sha256:{}", "f".repeat(64)),
                &outcome
            )
            .is_err()
    );
    outcome.exit_code = Some(1);
    assert!(bound.check_execution(&image, &outcome).is_err());
}
