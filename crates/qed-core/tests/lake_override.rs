use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, ClosurePlan, ClosureRequest, DependencyEdge, ImportPart,
    LakeGitPin, LakeOverrideVersion, LakeSourcePins, Layout, MODULE_KEY_SCHEMA, ModuleIdentity,
    ModulePart, ModuleRecord, PACKAGE_BUILD_SCHEMA, PACKAGE_VERSION_SCHEMA, PackageVersion,
    PartKind, Platform, Scope, SelectedPackage, ToolchainModuleParts, ToolchainSelection,
    project_lake_overrides, resolve_closure,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const OLD: &[u8] = include_bytes!("fixtures/lake-source/lean4lean-v4.33.1.json");
const NEW: &[u8] = include_bytes!("fixtures/lake-source/registry-v4.36.0.json");
const LEGACY: &[u8] = include_bytes!("fixtures/lake-source/lean4-cli-v4.33.0.json");
const NATIVE_12: &[u8] = include_bytes!("fixtures/lake-override/native-v1.2-path-lock.json");
const NATIVE_13: &[u8] = include_bytes!("fixtures/lake-override/native-v1.3-packages.json");

fn digest(c: char) -> String {
    c.to_string().repeat(64)
}
fn platform() -> Platform {
    Platform {
        os: "linux".into(),
        architecture: "amd64".into(),
        variant: String::new(),
    }
}

fn manifest(pin: &LakeGitPin, module: &str, deps: Vec<DependencyEdge>) -> PackageVersion {
    // The exact source/manifest selectors are real shapes; the compiled part is a descriptor
    // fixture only. These tests assert no kernel verdict or actual admission.
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: pin.name.clone(),
        repository: pin.repository.clone(),
        commit: pin.commit.clone(),
        subdirectory: pin.subdirectory.clone(),
        source_tree_sha256: digest('1'),
        toolchain_manifest_sha256: digest('2'),
        platform: platform(),
        build_profile_sha256: digest('3'),
        dependency_edges: deps,
        declared_inputs: vec![],
    };
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: module.into(),
        source_sha256: digest('4'),
        toolchain_manifest_sha256: digest('2'),
        closure_sha256: digest('5'),
    };
    let file = format!(".lake/build/lib/lean/{module}.olean");
    PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key().unwrap(),
        build,
        mount_layout: Layout {
            version: "registry-v1".into(),
            module_roots: vec![module.into()],
        },
        files: vec![Artifact {
            path: file.clone(),
            mode: 0o644,
            sha256: digest('6'),
            size: 12,
            lake_hash: Some("0000000000000000".into()),
            role: ArtifactRole::Module,
        }],
        modules: vec![ModuleRecord {
            key: identity.key().unwrap(),
            identity,
            parts: vec![ModulePart {
                kind: PartKind::Olean,
                path: file,
                sha256: digest('6'),
            }],
            imports: vec![],
        }],
    }
}
fn edge(name: &str, v: &PackageVersion) -> DependencyEdge {
    DependencyEdge {
        name: name.into(),
        build_key: v.build_key.clone(),
        manifest_sha256: v.digest().unwrap(),
        role: "lean".into(),
        options: BTreeMap::new(),
    }
}
fn plan(roots: Vec<DependencyEdge>, packages: &[&PackageVersion]) -> ClosurePlan {
    plan_layout(roots, packages, "registry-v1")
}

fn plan_layout(
    roots: Vec<DependencyEdge>,
    packages: &[&PackageVersion],
    layout: &str,
) -> ClosurePlan {
    let request = ClosureRequest {
        scope: Scope::Public,
        toolchain_manifest_sha256: digest('2'),
        build_profile_sha256: digest('3'),
        platform: platform(),
        layout_version: layout.into(),
        dependencies: roots,
    };
    let tc_roots = ["Init".into()];
    let tc_modules = [ToolchainModuleParts {
        module: "Init".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: digest('a'),
        }],
    }];
    let tc = ToolchainSelection {
        manifest_sha256: &request.toolchain_manifest_sha256,
        platform: &request.platform,
        roots: &tc_roots,
        modules: &tc_modules,
        authorized_for: Scope::Public,
        qualified: true,
    };
    let hashes = packages
        .iter()
        .map(|p| p.digest().unwrap())
        .collect::<Vec<_>>();
    let selected = packages
        .iter()
        .zip(&hashes)
        .map(|(p, hash)| SelectedPackage {
            manifest_sha256: hash,
            scoped_build: p.build.scoped(Scope::Public).unwrap(),
            manifest: p,
            authorized_for: Scope::Public,
            admitted_and_redistributable: true,
        })
        .collect::<Vec<_>>();
    resolve_closure(&request, &tc, &selected).unwrap()
}

#[test]
fn projects_exact_git_pins_to_the_native_12_and_13_path_shapes() {
    for (raw, expected_shape, version) in [
        (OLD, NATIVE_12, LakeOverrideVersion::V1_2),
        (NEW, NATIVE_13, LakeOverrideVersion::V1_3),
    ] {
        let pins = LakeSourcePins::parse(raw).unwrap();
        let pin = &pins.pins()[0];
        let selected = manifest(pin, "Batteries", vec![]);
        let planned = plan(vec![edge(&pin.name, &selected)], &[&selected]);
        let projection = project_lake_overrides(&pins, &planned, &[&selected], version).unwrap();
        let actual: Value = serde_json::from_slice(projection.stock_json()).unwrap();
        let mut expected: Value = serde_json::from_slice(expected_shape).unwrap();
        expected["name"] = json!(pins.package());
        expected["packages"][0]["name"] = json!(pin.name);
        expected["packages"][0]["dir"] =
            json!(format!("../dependencies/{}", selected.digest().unwrap()));
        assert_eq!(actual, expected);
        assert_eq!(projection.source_lock_sha256(), qed_core::sha256_hex(raw));
        assert_eq!(projection.source_lock_bytes(), raw.len() as u64);
        assert_eq!(projection.closure_plan_sha256(), planned.digest().unwrap());
        assert_eq!(
            projection.stock_json_sha256(),
            qed_core::sha256_hex(projection.stock_json())
        );
        let original: Value = serde_json::from_slice(raw).unwrap();
        assert_eq!(original["packages"][0]["type"], "git");
    }
    // The independently qualified output format follows the selected reader, not the lock's age.
    let old = LakeSourcePins::parse(OLD).unwrap();
    let p = manifest(&old.pins()[0], "Batteries", vec![]);
    let closure = plan(vec![edge("batteries", &p)], &[&p]);
    let upgrade = project_lake_overrides(&old, &closure, &[&p], LakeOverrideVersion::V1_3).unwrap();
    let json: Value = serde_json::from_slice(upgrade.stock_json()).unwrap();
    assert_eq!(json["version"], "1.3.0");
    assert_eq!(json["packages"][0]["copy"], false);
    let new = LakeSourcePins::parse(NEW).unwrap();
    let p = manifest(&new.pins()[0], "Batteries", vec![]);
    let closure = plan(vec![edge("batteries", &p)], &[&p]);
    assert!(project_lake_overrides(&new, &closure, &[&p], LakeOverrideVersion::V1_2).is_err());
    let legacy = LakeSourcePins::parse(LEGACY).unwrap();
    let empty = plan(vec![], &[]);
    let projected =
        project_lake_overrides(&legacy, &empty, &[], LakeOverrideVersion::V1_2).unwrap();
    let json: Value = serde_json::from_slice(projected.stock_json()).unwrap();
    assert_eq!(json["version"], "1.2.0");
    assert_eq!(json["packages"], json!([]));
}

fn two_pins() -> LakeSourcePins {
    let mut lock: Value = serde_json::from_slice(NEW).unwrap();
    let mut other = lock["packages"][0].clone();
    other["name"] = json!("other");
    other["url"] = json!("https://github.com/example/other.git");
    other["scope"] = json!("example");
    other["subDir"] = json!("Lean/Other");
    other["inherited"] = json!(true);
    lock["fixedToolchain"] = json!(true);
    lock["packages"].as_array_mut().unwrap().push(other);
    LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).unwrap()
}

#[test]
fn preserves_flattened_pin_order_scope_and_inherited_flags_not_selection_order() {
    let pins = two_pins();
    let other = manifest(&pins.pins()[1], "Other", vec![]);
    let batteries = manifest(&pins.pins()[0], "Batteries", vec![edge("other", &other)]);
    let closure = plan(vec![edge("batteries", &batteries)], &[&other, &batteries]);
    let first = project_lake_overrides(
        &pins,
        &closure,
        &[&other, &batteries],
        LakeOverrideVersion::V1_3,
    )
    .unwrap();
    let reversed = project_lake_overrides(
        &pins,
        &closure,
        &[&batteries, &other],
        LakeOverrideVersion::V1_3,
    )
    .unwrap();
    assert_eq!(first, reversed);
    let json: Value = serde_json::from_slice(first.stock_json()).unwrap();
    assert_eq!(json["fixedToolchain"], true);
    assert_eq!(
        json["packages"][1],
        json!({"type":"path", "scope":"example", "name":"other", "manifestFile":"lake-manifest.json", "inherited":true, "configFile":"lakefile.toml", "dir": format!("../dependencies/{}", other.digest().unwrap()), "copy":false})
    );
    assert_eq!(json["packages"][0]["name"], "batteries");
    assert_eq!(json["packages"][0]["inherited"], false);
    assert!(
        project_lake_overrides(
            &pins,
            &closure,
            &[&batteries, &batteries],
            LakeOverrideVersion::V1_3
        )
        .is_err()
    );
    assert!(
        project_lake_overrides(&pins, &closure, &[&batteries], LakeOverrideVersion::V1_3).is_err()
    );
}

#[test]
fn refuses_changed_source_identity_or_unselected_exact_manifest() {
    let pins = LakeSourcePins::parse(NEW).unwrap();
    let original = manifest(&pins.pins()[0], "Batteries", vec![]);
    let closure = plan(vec![edge("batteries", &original)], &[&original]);
    for (field, value) in [
        ("url", json!("https://github.com/example/other")),
        ("rev", json!("1111111111111111111111111111111111111111")),
        ("subDir", json!("Lean/Other")),
        ("name", json!("other")),
        ("inherited", json!(true)),
    ] {
        let mut raw: Value = serde_json::from_slice(NEW).unwrap();
        raw["packages"][0][field] = value;
        let changed = LakeSourcePins::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(
            project_lake_overrides(&changed, &closure, &[&original], LakeOverrideVersion::V1_3)
                .is_err(),
            "{field}"
        );
    }
    let mut rebuilt = original.clone();
    rebuilt.files[0].sha256 = digest('7');
    rebuilt.modules[0].parts[0].sha256 = digest('7');
    assert_eq!(rebuilt.build_key, original.build_key);
    assert_ne!(rebuilt.digest().unwrap(), original.digest().unwrap());
    assert!(
        project_lake_overrides(&pins, &closure, &[&rebuilt], LakeOverrideVersion::V1_3).is_err()
    );
    assert!(
        project_lake_overrides(
            &pins,
            &closure,
            &[&original, &rebuilt],
            LakeOverrideVersion::V1_3
        )
        .is_err()
    );
}

#[test]
fn refuses_direct_or_transitive_aliases_even_when_the_closure_is_valid() {
    let pins = two_pins();
    let other = manifest(&pins.pins()[1], "Other", vec![]);
    let batteries = manifest(&pins.pins()[0], "Batteries", vec![edge("other", &other)]);
    let aliased = plan(vec![edge("alias", &batteries)], &[&other, &batteries]);
    assert!(
        project_lake_overrides(
            &pins,
            &aliased,
            &[&other, &batteries],
            LakeOverrideVersion::V1_3
        )
        .is_err()
    );
    let batteries_alias = manifest(&pins.pins()[0], "Batteries", vec![edge("alias", &other)]);
    let aliased = plan(
        vec![edge("batteries", &batteries_alias)],
        &[&other, &batteries_alias],
    );
    assert!(
        project_lake_overrides(
            &pins,
            &aliased,
            &[&other, &batteries_alias],
            LakeOverrideVersion::V1_3
        )
        .is_err()
    );
}

#[test]
fn fixed_override_layout_refuses_another_qualified_plan_layout() {
    let pins = LakeSourcePins::parse(OLD).unwrap();
    let mut selected = manifest(&pins.pins()[0], "Batteries", vec![]);
    selected.mount_layout.version = "other-layout".into();
    let closure = plan_layout(
        vec![edge(&pins.pins()[0].name, &selected)],
        &[&selected],
        "other-layout",
    );
    assert!(
        project_lake_overrides(&pins, &closure, &[&selected], LakeOverrideVersion::V1_2).is_err()
    );
}
