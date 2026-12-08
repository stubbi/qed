use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, DependencyEdge, ImportOrigin, ImportPart, Layout,
    MODULE_KEY_SCHEMA, ModuleIdentity, ModuleImport, ModulePart, ModuleRecord,
    PACKAGE_BUILD_SCHEMA, PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Platform, Scope,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

fn digest(c: char) -> String {
    c.to_string().repeat(64)
}

fn build(name: &str, dependencies: Vec<DependencyEdge>) -> BuildInputs {
    BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: name.into(),
        repository: format!("github.com/example/{}", name.to_ascii_lowercase()),
        commit: "1234567890abcdef1234567890abcdef12345678".into(),
        subdirectory: String::new(),
        source_tree_sha256: digest('1'),
        toolchain_manifest_sha256: digest('2'),
        platform: Platform {
            os: "linux".into(),
            architecture: "amd64".into(),
            variant: String::new(),
        },
        build_profile_sha256: digest('3'),
        dependency_edges: dependencies,
        declared_inputs: vec![],
    }
}

fn edge(name: &str, key: String, manifest: String) -> DependencyEdge {
    DependencyEdge {
        name: name.into(),
        build_key: key,
        manifest_sha256: manifest,
        role: "lean".into(),
        options: BTreeMap::new(),
    }
}

fn version(
    build: BuildInputs,
    output_sha256: String,
    imports: Vec<ModuleImport>,
) -> PackageVersion {
    let name = build.package.clone();
    let part_path = format!(".lake/build/lib/lean/{name}.olean");
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: name.clone(),
        source_sha256: digest('4'),
        toolchain_manifest_sha256: build.toolchain_manifest_sha256.clone(),
        closure_sha256: digest('5'),
    };
    PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key().unwrap(),
        build,
        mount_layout: Layout {
            version: "registry-v1".into(),
            module_roots: vec![name],
        },
        files: vec![Artifact {
            path: part_path.clone(),
            mode: 0o644,
            sha256: output_sha256.clone(),
            size: 12,
            lake_hash: Some("0000000000000000".into()),
            role: ArtifactRole::Module,
        }],
        modules: vec![ModuleRecord {
            key: identity.key().unwrap(),
            identity,
            parts: vec![ModulePart {
                kind: PartKind::Olean,
                path: part_path,
                sha256: output_sha256,
            }],
            imports,
        }],
    }
}

fn imported_b(manifest: String, part: String) -> ModuleImport {
    ModuleImport {
        module: "B".into(),
        origin: ImportOrigin::Package {
            manifest_sha256: manifest,
        },
        mode: "plain".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: part,
        }],
    }
}

#[test]
fn generic_dependency_keys_pin_exact_selected_manifest_and_only_affected_dependents_change() {
    let b = build("B", vec![]);
    let b1 = version(b.clone(), digest('6'), vec![]);
    let b2 = version(b.clone(), digest('7'), vec![]);
    let unrelated = build("C", vec![]);
    let unrelated_key = unrelated.key().unwrap();
    let build_key = b.key().unwrap();
    assert_eq!(b1.build_key, b2.build_key);
    assert_ne!(b1.digest().unwrap(), b2.digest().unwrap());
    let roots = [b1, b2].map(|v| {
        let selected = v.digest().unwrap();
        let a = build("A", vec![edge("B", build_key.clone(), selected.clone())]);
        version(
            a,
            digest('8'),
            vec![imported_b(selected, v.files[0].sha256.clone())],
        )
    });
    assert_ne!(roots[0].build_key, roots[1].build_key);
    assert_ne!(roots[0].digest().unwrap(), roots[1].digest().unwrap());
    assert_eq!(unrelated.key().unwrap(), unrelated_key);
    let mut changed_source = b;
    changed_source.source_tree_sha256 = qed_core::sha256_hex(b"theorem b : True := by trivial\n");
    let changed_key = changed_source.key().unwrap();
    assert_ne!(changed_key, build_key);
    let new_b = version(changed_source, digest('6'), vec![]);
    let new_a = build("A", vec![edge("B", changed_key, new_b.digest().unwrap())]);
    assert_ne!(new_a.key().unwrap(), roots[0].build_key);
    assert_eq!(unrelated.key().unwrap(), unrelated_key);
}

#[test]
fn canonical_build_key_matches_independent_fixture_and_requires_every_field() {
    let b = build("B", vec![]);
    let canonical = String::from_utf8(b.canonical_bytes().unwrap()).unwrap();
    assert_eq!(
        canonical,
        r#"{"build_profile_sha256":"3333333333333333333333333333333333333333333333333333333333333333","commit":"1234567890abcdef1234567890abcdef12345678","declared_inputs":[],"dependency_edges":[],"package":"B","platform":{"architecture":"amd64","os":"linux","variant":""},"repository":"github.com/example/b","schema":"qed.package-build/v2","source_tree_sha256":"1111111111111111111111111111111111111111111111111111111111111111","subdirectory":"","toolchain_manifest_sha256":"2222222222222222222222222222222222222222222222222222222222222222"}"#
    );
    let expected = "e169e3ad1c38da115e70a40af010fc2ee75b024778246f26b55b469a7610b25e";
    assert_eq!(b.key().unwrap(), expected);
    let parsed: BuildInputs = serde_json::from_str(&canonical).unwrap();
    assert_eq!(parsed.key().unwrap(), expected);
    let raw = serde_json::to_value(&b).unwrap();
    for field in raw.as_object().unwrap().keys() {
        let mut missing = raw.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<BuildInputs>(missing).is_err(),
            "{field}"
        );
    }
    let mut unknown = raw;
    unknown["verified"] = Value::Bool(true);
    assert!(serde_json::from_value::<BuildInputs>(unknown).is_err());
}

#[test]
fn every_build_input_and_order_are_part_of_identity() {
    let first = edge("B", digest('a'), digest('b'));
    let second = edge("C", digest('c'), digest('d'));
    let mut a = build("A", vec![first, second]);
    a.declared_inputs = serde_json::from_value(json!([
        {"role":"recipe","destination":"inputs/one","manifest_sha256":digest('e')},
        {"role":"recipe","destination":"inputs/two","manifest_sha256":digest('f')}
    ]))
    .unwrap();
    a.dependency_edges[0]
        .options
        .insert("opt".into(), json!({"b":true,"a":"one"}));
    let key = a.key().unwrap();
    let changes: &[fn(&mut BuildInputs)] = &[
        |v| v.package = "Other".into(),
        |v| v.repository = "github.com/elsewhere/a".into(),
        |v| v.commit = "abcdef1234567890abcdef1234567890abcdef12".into(),
        |v| v.subdirectory = "packages/A".into(),
        |v| v.source_tree_sha256 = digest('9'),
        |v| v.toolchain_manifest_sha256 = digest('9'),
        |v| v.platform.architecture = "arm64".into(),
        |v| v.build_profile_sha256 = digest('9'),
        |v| v.dependency_edges.swap(0, 1),
        |v| v.dependency_edges[0].manifest_sha256 = digest('9'),
        |v| v.dependency_edges[0].build_key = digest('9'),
        |v| v.dependency_edges[0].role = "other".into(),
        |v| v.dependency_edges[0].name = "another".into(),
        |v| {
            v.dependency_edges[0].options.insert("opt".into(), json!(1));
        },
        |v| v.declared_inputs.swap(0, 1),
        |v| v.declared_inputs[0].manifest_sha256 = digest('9'),
    ];
    for apply in changes {
        let mut changed = a.clone();
        apply(&mut changed);
        assert_ne!(changed.key().unwrap(), key);
    }
}

#[test]
fn invalid_build_descriptors_never_produce_a_key() {
    let a = build("A", vec![edge("B", digest('a'), digest('b'))]);
    let changes: &[fn(&mut BuildInputs)] = &[
        |v| v.schema = "qed.package-build/v1".into(),
        |v| v.package = String::new(),
        |v| v.repository = "https://github.com/example/a".into(),
        |v| v.repository = "github.com/Example/A".into(),
        |v| v.commit = "main".into(),
        |v| v.source_tree_sha256 = digest('A'),
        |v| v.subdirectory = "packages/../".into(),
        |v| v.platform.os = String::new(),
        |v| v.dependency_edges[0].manifest_sha256 = "missing".into(),
        |v| v.dependency_edges.push(v.dependency_edges[0].clone()),
        |v| {
            v.dependency_edges[0]
                .options
                .insert("bad".into(), json!(1.5));
        },
        |v| {
            v.dependency_edges[0]
                .options
                .insert("big".into(), json!(9007199254740992u64));
        },
        |v| {
            v.dependency_edges[0]
                .options
                .insert("big".into(), json!("x".repeat(65537)));
        },
    ];
    for apply in changes {
        let mut changed = a.clone();
        apply(&mut changed);
        assert!(changed.key().is_err());
    }
    let mut a = a;
    a.declared_inputs = serde_json::from_value(json!([
        {"role":"recipe","destination":"../outside","manifest_sha256":digest('a')}
    ]))
    .unwrap();
    assert!(a.key().is_err());
}

#[test]
fn scope_names_build_reuse_but_does_not_change_build_digest_or_authorize_reads() {
    let b = build("B", vec![]);
    let public = b.scoped(Scope::Public).unwrap();
    let owner = b
        .scoped(Scope::Owner {
            owner_id: Uuid::from_u128(1),
        })
        .unwrap();
    let other = b
        .scoped(Scope::Owner {
            owner_id: Uuid::from_u128(2),
        })
        .unwrap();
    assert_eq!(public.key(), owner.key());
    assert_ne!(public, owner);
    assert_ne!(owner, other);
    assert!(
        b.scoped(Scope::Owner {
            owner_id: Uuid::nil()
        })
        .is_err()
    );
}

#[test]
fn version_checks_output_parts_identity_and_canonical_listing_without_verdicts() {
    let v = version(build("B", vec![]), digest('a'), vec![]);
    let digest = v.digest().unwrap();
    let bytes = v.canonical_bytes().unwrap();
    assert_eq!(qed_core::sha256_hex(&bytes), digest);
    let round_trip: PackageVersion = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(round_trip.digest().unwrap(), digest);
    let mut bad = serde_json::to_value(&v).unwrap();
    bad["verdict"] = json!("pass");
    assert!(serde_json::from_value::<PackageVersion>(bad).is_err());
    let changes: &[fn(&mut PackageVersion)] = &[
        |v| v.schema = "qed.package-version/v1".into(),
        |v| v.build_key = "wrong".into(),
        |v| v.build.commit = "abcdef1234567890abcdef1234567890abcdef12".into(),
        |v| v.files[0].sha256 = "a".repeat(63),
        |v| v.files[0].mode = 0o755,
        |v| v.files[0].size = (1 << 30) + 1,
        |v| v.files[0].lake_hash = None,
        |v| v.files[0].path = "../B.olean".into(),
        |v| v.files.push(v.files[0].clone()),
        |v| v.modules[0].parts[0].sha256 = "b".repeat(64),
        |v| v.modules[0].key = "b".repeat(64),
        |v| {
            let part = v.modules[0].parts[0].clone();
            v.modules[0].parts.push(part);
        },
        |v| v.mount_layout.module_roots.clear(),
        |v| v.modules.clear(),
    ];
    for apply in changes {
        let mut changed = v.clone();
        apply(&mut changed);
        assert!(changed.digest().is_err());
    }
}

#[test]
fn manifest_rejects_incomplete_module_system_parts_and_requires_sorted_file_list() {
    let mut v = version(build("B", vec![]), digest('a'), vec![]);
    v.files.push(Artifact {
        path: ".lake/build/lib/lean/B.olean.server".into(),
        mode: 0o644,
        sha256: digest('b'),
        size: 42,
        lake_hash: Some("0000000000000001".into()),
        role: ArtifactRole::Module,
    });
    v.modules[0].parts.push(ModulePart {
        kind: PartKind::OleanServer,
        path: v.files[1].path.clone(),
        sha256: v.files[1].sha256.clone(),
    });
    assert!(v.digest().is_err());
    for (kind, suffix) in [
        (PartKind::OleanPrivate, ".olean.private"),
        (PartKind::IrSig, ".ir.sig"),
        (PartKind::Ir, ".ir"),
    ] {
        let path = format!(".lake/build/lib/lean/B{suffix}");
        v.files.push(Artifact {
            path: path.clone(),
            mode: 0o644,
            sha256: digest('c'),
            size: 42,
            lake_hash: Some("0000000000000002".into()),
            role: ArtifactRole::Module,
        });
        v.modules[0].parts.push(ModulePart {
            kind,
            path,
            sha256: digest('c'),
        });
    }
    v.files.sort_by(|a, b| a.path.cmp(&b.path));
    assert!(v.digest().is_ok());
    v.files.reverse();
    assert!(v.digest().is_err());
}

#[test]
fn canonical_decode_refuses_alternate_encodings_and_incomplete_fields() {
    let b = build("B", vec![]);
    let canonical = b.canonical_bytes().unwrap();
    assert_eq!(BuildInputs::from_canonical(&canonical).unwrap(), b);
    let mut padded = canonical.clone();
    padded.push(b'\n');
    assert!(BuildInputs::from_canonical(&padded).is_err());
    let mut with_options = build("A", vec![edge("B", digest('a'), digest('b'))]);
    with_options.dependency_edges[0]
        .options
        .insert("flag".into(), json!(true));
    let encoded = String::from_utf8(with_options.canonical_bytes().unwrap()).unwrap();
    let duplicate = encoded.replace(
        r#""options":{"flag":true}"#,
        r#""options":{"flag":true,"flag":true}"#,
    );
    assert_ne!(duplicate, encoded);
    assert!(BuildInputs::from_canonical(duplicate.as_bytes()).is_err());
    let v = version(b, digest('a'), vec![]);
    let canonical = v.canonical_bytes().unwrap();
    assert_eq!(PackageVersion::from_canonical(&canonical).unwrap(), v);
    let mut alternate = canonical.clone();
    alternate.push(b' ');
    assert!(PackageVersion::from_canonical(&alternate).is_err());
    let mut value = serde_json::to_value(v).unwrap();
    value["files"][0]
        .as_object_mut()
        .unwrap()
        .remove("lake_hash");
    assert!(serde_json::from_value::<PackageVersion>(value).is_err());
}

#[test]
fn regular_file_listing_cannot_overlap_itself_or_reserved_dependency_roots() {
    let base = version(build("B", vec![]), digest('a'), vec![]);
    for paths in [
        vec!["docs", "docs-readme", "docs/readme"],
        vec![".lake/packages/B/file"],
        vec![".lake/config/cache"],
        vec![".git/config"],
    ] {
        let mut v = base.clone();
        v.files.extend(paths.into_iter().map(|p| Artifact {
            path: p.into(),
            mode: 0o644,
            sha256: digest('b'),
            size: 42,
            lake_hash: None,
            role: ArtifactRole::Source,
        }));
        v.files.sort_by(|a, b| a.path.cmp(&b.path));
        assert!(v.digest().is_err());
    }
}

#[test]
fn local_import_records_match_exact_parts_and_are_acyclic() {
    let mut b = version(build("B", vec![]), digest('a'), vec![]);
    let c = version(build("C", vec![]), digest('b'), vec![]);
    b.mount_layout.module_roots.push("C".into());
    b.files.extend(c.files);
    b.modules.extend(c.modules);
    let local = |module: &str, sha256: String| ModuleImport {
        module: module.into(),
        origin: ImportOrigin::Local,
        mode: "plain".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256,
        }],
    };
    b.modules[1].imports.push(local("B", digest('a')));
    assert!(b.digest().is_ok());
    let mut wrong = b.clone();
    wrong.modules[1].imports[0].parts[0].sha256 = digest('c');
    assert!(wrong.digest().is_err());
    b.modules[0].imports.push(local("C", digest('b')));
    assert!(b.digest().is_err());
}
