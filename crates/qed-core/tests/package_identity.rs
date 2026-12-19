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

// Held closure graph resolution. Inputs model an already authorized exact selection, never a
// search across visibility scopes, and do not establish a real admission.
use qed_core::package::{
    ClosureError, ClosureRequest, SelectedPackage, ToolchainModuleParts, ToolchainSelection,
    resolve_closure,
};

fn root_edge(v: &PackageVersion) -> DependencyEdge {
    edge(&v.build.package, v.build_key.clone(), v.digest().unwrap())
}

fn closure_request(dependencies: Vec<DependencyEdge>, scope: Scope) -> ClosureRequest {
    ClosureRequest {
        scope,
        toolchain_manifest_sha256: digest('2'),
        build_profile_sha256: digest('3'),
        platform: build("Root", vec![]).platform,
        layout_version: "registry-v1".into(),
        dependencies,
    }
}

fn selected<'a>(v: &'a PackageVersion, hash: &'a str, scope: Scope) -> SelectedPackage<'a> {
    SelectedPackage {
        manifest_sha256: hash,
        scoped_build: v.build.scoped(Scope::Public).unwrap(),
        manifest: v,
        authorized_for: scope,
        admitted_and_redistributable: true,
    }
}

fn toolchain_parts() -> Vec<ToolchainModuleParts> {
    vec![ToolchainModuleParts {
        module: "Init".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: digest('a'),
        }],
    }]
}

fn toolchain<'a>(
    request: &'a ClosureRequest,
    roots: &'a [String],
    modules: &'a [ToolchainModuleParts],
) -> ToolchainSelection<'a> {
    ToolchainSelection {
        manifest_sha256: &request.toolchain_manifest_sha256,
        platform: &request.platform,
        roots,
        modules,
        authorized_for: request.scope,
        qualified: true,
    }
}

fn tc_import(sha256: String) -> ModuleImport {
    ModuleImport {
        module: "Init".into(),
        origin: ImportOrigin::Toolchain,
        mode: "plain".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256,
        }],
    }
}

#[test]
fn closure_resolves_generic_diamond_and_preserves_pins_independent_of_input_order() {
    let c = version(
        build("C", vec![]),
        digest('c'),
        vec![tc_import(digest('a'))],
    );
    let c_sha = c.digest().unwrap();
    let b = version(build("B", vec![root_edge(&c)]), digest('b'), vec![]);
    let b_sha = b.digest().unwrap();
    let a = version(
        build("A", vec![root_edge(&b), root_edge(&c)]),
        digest('d'),
        vec![imported_b(b_sha.clone(), digest('b'))],
    );
    let a_sha = a.digest().unwrap();
    let request = closure_request(vec![root_edge(&a)], Scope::Public);
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let tc = toolchain(&request, &roots, &parts);
    let a_sel = || selected(&a, &a_sha, Scope::Public);
    let b_sel = || selected(&b, &b_sha, Scope::Public);
    let c_sel = || selected(&c, &c_sha, Scope::Public);
    let plan = resolve_closure(&request, &tc, &[a_sel(), c_sel(), b_sel()]).unwrap();
    let again = resolve_closure(&request, &tc, &[b_sel(), a_sel(), c_sel()]).unwrap();
    assert_eq!(plan.digest().unwrap(), again.digest().unwrap());
    let got = plan.packages();
    assert_eq!(
        got.iter().map(|p| p.manifest_sha256()).collect::<Vec<_>>(),
        vec![&*c_sha, &*b_sha, &*a_sha]
    );
    assert_eq!(got[2].dependency_edges(), &a.build.dependency_edges);
    assert_eq!(plan.request(), &request);
}

#[test]
fn closure_accepts_transitive_import_and_exact_toolchain_parts_but_rejects_wrong_or_unrelated_parts()
 {
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let b_sha = b.digest().unwrap();
    let c = version(build("C", vec![root_edge(&b)]), digest('c'), vec![]);
    let c_sha = c.digest().unwrap();
    let a = version(
        build("A", vec![root_edge(&c)]),
        digest('d'),
        vec![
            imported_b(b_sha.clone(), digest('b')),
            tc_import(digest('a')),
        ],
    );
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    for (candidate, expected) in [
        (a.clone(), None),
        (
            {
                let mut v = a.clone();
                v.modules[0].imports[0].parts[0].sha256 = digest('8');
                v
            },
            Some(ClosureError::ImportMismatch),
        ),
        (
            {
                let mut v = a.clone();
                v.modules[0].imports[1].parts[0].sha256 = digest('8');
                v
            },
            Some(ClosureError::ImportMismatch),
        ),
        (
            {
                let mut v = a.clone();
                v.build.dependency_edges.clear();
                v.build_key = v.build.key().unwrap();
                v
            },
            Some(ClosureError::ImportMismatch),
        ),
        (
            {
                let mut v = a.clone();
                let duplicate = v.modules[0].imports[0].clone();
                v.modules[0].imports.push(duplicate);
                v
            },
            None,
        ),
    ] {
        // Every candidate is a new exact immutable selection, not a mutated manifest under an old digest.
        let a_sha = candidate.digest().unwrap();
        let request = closure_request(vec![root_edge(&candidate), root_edge(&c)], Scope::Public);
        // Separate direct siblings do not make one another's imports reachable.
        let tc = toolchain(&request, &roots, &parts);
        let result = resolve_closure(
            &request,
            &tc,
            &[
                selected(&candidate, &a_sha, request.scope),
                selected(&b, &b_sha, request.scope),
                selected(&c, &c_sha, request.scope),
            ],
        );
        if let Some(error) = expected {
            assert_eq!(result.unwrap_err(), error);
        } else {
            assert!(result.is_ok());
        }
    }
}

#[test]
fn closure_preserves_ordered_runtime_and_meta_imports_of_the_same_module() {
    // Lean 4.33.1 writes both an ordinary and a meta Init import in real module headers.
    // The mode tokens name the observed views; the admission adapter must establish them.
    let mut runtime = tc_import(digest('a'));
    runtime.mode = "public-runtime".into();
    let mut meta = runtime.clone();
    meta.mode = "public-meta".into();
    let a = version(build("A", vec![]), digest('d'), vec![runtime, meta]);
    let a_sha = a.digest().unwrap();
    let request = closure_request(vec![root_edge(&a)], Scope::Public);
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let tc = toolchain(&request, &roots, &parts);
    let plan = resolve_closure(&request, &tc, &[selected(&a, &a_sha, request.scope)]).unwrap();

    let mut reversed = a.clone();
    reversed.modules[0].imports.reverse();
    let reversed_sha = reversed.digest().unwrap();
    let request = closure_request(vec![root_edge(&reversed)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    let reversed_plan = resolve_closure(
        &request,
        &tc,
        &[selected(&reversed, &reversed_sha, request.scope)],
    )
    .unwrap();
    assert_ne!(a_sha, reversed_sha);
    assert_ne!(plan.digest().unwrap(), reversed_plan.digest().unwrap());
}

#[test]
fn closure_scopes_every_selection_and_does_not_disclose_private_or_revoked_hits() {
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let b_sha = b.digest().unwrap();
    let other = Scope::Owner {
        owner_id: Uuid::from_u128(2),
    };
    let owner = Scope::Owner {
        owner_id: Uuid::from_u128(1),
    };
    let request = closure_request(vec![root_edge(&b)], owner);
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let tc = toolchain(&request, &roots, &parts);
    assert!(resolve_closure(&request, &tc, &[selected(&b, &b_sha, owner)]).is_ok());
    let missing = resolve_closure(&request, &tc, &[]).unwrap_err();
    assert_eq!(missing, ClosureError::Unavailable);
    let mut wrong_owner = selected(&b, &b_sha, other);
    assert_eq!(
        resolve_closure(&request, &tc, &[wrong_owner.clone()]).unwrap_err(),
        missing
    );
    wrong_owner.authorized_for = owner;
    wrong_owner.scoped_build = b.build.scoped(owner).unwrap();
    assert_eq!(
        resolve_closure(&request, &tc, &[wrong_owner]).unwrap_err(),
        missing
    );
    let mut revoked = selected(&b, &b_sha, owner);
    revoked.admitted_and_redistributable = false;
    assert_eq!(
        resolve_closure(&request, &tc, &[revoked]).unwrap_err(),
        missing
    );
}

#[test]
fn closure_refuses_ambiguity_incompatible_pins_and_unselected_candidates() {
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let b_sha = b.digest().unwrap();
    let b_alt = version(b.build.clone(), digest('8'), vec![]);
    let b_alt_sha = b_alt.digest().unwrap();
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let request = closure_request(vec![root_edge(&b)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &[
                selected(&b, &b_sha, request.scope),
                selected(&b, &b_sha, request.scope)
            ]
        )
        .unwrap_err(),
        ClosureError::Conflict
    );
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &[
                selected(&b, &b_sha, request.scope),
                selected(&b_alt, &b_alt_sha, request.scope)
            ]
        )
        .unwrap_err(),
        ClosureError::Conflict
    );
    let request = closure_request(vec![root_edge(&b)], Scope::Public);
    let bad_hash = digest('f');
    let tc = toolchain(&request, &roots, &parts);
    let wrong = selected(&b, &bad_hash, request.scope);
    assert_eq!(
        resolve_closure(&request, &tc, &[wrong]).unwrap_err(),
        ClosureError::Unavailable
    );
    let mut conflicting = version(build("D", vec![]), digest('d'), vec![]);
    conflicting.mount_layout.module_roots = vec!["Init".into()];
    conflicting.modules[0].identity.module = "Init".into();
    conflicting.modules[0].key = conflicting.modules[0].identity.key().unwrap();
    conflicting.modules[0].parts[0].path = "Init.olean".into();
    conflicting.files[0].path = "Init.olean".into();
    let conflict_sha = conflicting.digest().unwrap();
    let request = closure_request(vec![root_edge(&conflicting)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &[selected(&conflicting, &conflict_sha, request.scope)]
        )
        .unwrap_err(),
        ClosureError::Conflict
    );
    for changed in [
        {
            let mut b = build("B", vec![]);
            b.build_profile_sha256 = digest('8');
            b
        },
        {
            let mut b = build("B", vec![]);
            b.toolchain_manifest_sha256 = digest('8');
            b
        },
        {
            let mut b = build("B", vec![]);
            b.platform.architecture = "arm64".into();
            b
        },
    ] {
        let b = version(changed, digest('b'), vec![]);
        let b_sha = b.digest().unwrap();
        let request = closure_request(vec![root_edge(&b)], Scope::Public);
        let tc = toolchain(&request, &roots, &parts);
        assert_eq!(
            resolve_closure(&request, &tc, &[selected(&b, &b_sha, request.scope)]).unwrap_err(),
            ClosureError::Incompatible
        );
    }
}

#[test]
fn closure_refuses_missing_transitive_pin_unsupported_inputs_and_budget_exhaustion() {
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let b_sha = b.digest().unwrap();
    let a = version(build("A", vec![root_edge(&b)]), digest('a'), vec![]);
    let a_sha = a.digest().unwrap();
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let request = closure_request(vec![root_edge(&a)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(&request, &tc, &[selected(&a, &a_sha, request.scope)]).unwrap_err(),
        ClosureError::Unavailable
    );
    let request = closure_request(vec![root_edge(&b)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &[
                selected(&b, &b_sha, request.scope),
                selected(&a, &a_sha, request.scope)
            ]
        )
        .unwrap_err(),
        ClosureError::Conflict
    );
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &vec![selected(&b, &b_sha, request.scope); 257]
        )
        .unwrap_err(),
        ClosureError::Budget("packages")
    );
    let mut wrong = closure_request(vec![root_edge(&b)], Scope::Public);
    wrong.dependencies[0].build_key = digest('f');
    let tc = toolchain(&wrong, &roots, &parts);
    assert_eq!(
        resolve_closure(&wrong, &tc, &[selected(&b, &b_sha, wrong.scope)]).unwrap_err(),
        ClosureError::Unavailable
    );
    let mut unsupported = closure_request(vec![root_edge(&b)], Scope::Public);
    unsupported.dependencies[0]
        .options
        .insert("recipe".into(), json!("custom"));
    let tc = toolchain(&unsupported, &roots, &parts);
    assert_eq!(
        resolve_closure(
            &unsupported,
            &tc,
            &[selected(&b, &b_sha, unsupported.scope)]
        )
        .unwrap_err(),
        ClosureError::Incompatible
    );
    let mut inputs = build("C", vec![]);
    inputs
        .declared_inputs
        .push(qed_core::package::DeclaredInput {
            role: "recipe".into(),
            destination: "input".into(),
            manifest_sha256: digest('b'),
        });
    let c = version(inputs, digest('c'), vec![]);
    let c_sha = c.digest().unwrap();
    let request = closure_request(vec![root_edge(&c)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(&request, &tc, &[selected(&c, &c_sha, request.scope)]).unwrap_err(),
        ClosureError::Incompatible
    );
}

#[test]
fn closure_matches_selected_parts_of_split_module() {
    let mut b = version(build("B", vec![]), digest('b'), vec![]);
    for (kind, suffix, d) in [
        (PartKind::OleanServer, ".olean.server", 'c'),
        (PartKind::OleanPrivate, ".olean.private", 'd'),
        (PartKind::IrSig, ".ir.sig", 'e'),
        (PartKind::Ir, ".ir", 'f'),
    ] {
        let path = format!(".lake/build/lib/lean/B{suffix}");
        b.files.push(Artifact {
            path: path.clone(),
            mode: 0o644,
            sha256: digest(d),
            size: 12,
            lake_hash: Some("0000000000000000".into()),
            role: ArtifactRole::Module,
        });
        b.modules[0].parts.push(ModulePart {
            kind,
            path,
            sha256: digest(d),
        });
    }
    b.files.sort_by(|a, b| a.path.cmp(&b.path));
    let b_sha = b.digest().unwrap();
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let mut import = imported_b(b_sha.clone(), digest('b'));
    import.mode = "measured-mode".into();
    import.parts.push(ImportPart {
        kind: PartKind::OleanPrivate,
        sha256: digest('d'),
    });
    for (part_sha, expected) in [(digest('d'), true), (digest('c'), false)] {
        import.parts[1].sha256 = part_sha;
        let a = version(
            build("A", vec![root_edge(&b)]),
            digest('a'),
            vec![import.clone()],
        );
        let a_sha = a.digest().unwrap();
        let request = closure_request(vec![root_edge(&a)], Scope::Public);
        let tc = toolchain(&request, &roots, &parts);
        let result = resolve_closure(
            &request,
            &tc,
            &[
                selected(&a, &a_sha, request.scope),
                selected(&b, &b_sha, request.scope),
            ],
        );
        if expected {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.unwrap_err(), ClosureError::ImportMismatch);
        }
    }
}

#[test]
fn closure_digest_binds_root_order_and_toolchain_inventory() {
    let a = version(build("A", vec![]), digest('a'), vec![]);
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let a_sha = a.digest().unwrap();
    let b_sha = b.digest().unwrap();
    let request = closure_request(vec![root_edge(&a), root_edge(&b)], Scope::Public);
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let tc = toolchain(&request, &roots, &parts);
    let selections = [
        selected(&a, &a_sha, request.scope),
        selected(&b, &b_sha, request.scope),
    ];
    let first = resolve_closure(&request, &tc, &selections).unwrap();
    assert_eq!(
        first.digest().unwrap(),
        qed_core::sha256_hex(&first.canonical_bytes().unwrap())
    );
    assert_eq!(first.toolchain_roots(), roots.as_slice());
    let mut reversed = request.clone();
    reversed.dependencies.reverse();
    let second = resolve_closure(&reversed, &tc, &selections).unwrap();
    assert_eq!(first.packages(), second.packages());
    assert_ne!(first.digest().unwrap(), second.digest().unwrap());
    let mut changed_parts = parts.clone();
    changed_parts[0].parts[0].sha256 = digest('9');
    // Even differing trusted adapter inventories for the same claimed toolchain digest cannot
    // silently produce one plan identity. The adapter must independently verify its full manifest.
    let changed = toolchain(&request, &roots, &changed_parts);
    let third = resolve_closure(&request, &changed, &selections).unwrap();
    assert_ne!(
        first.toolchain_inventory_sha256(),
        third.toolchain_inventory_sha256()
    );
    assert_ne!(first.digest().unwrap(), third.digest().unwrap());
    let mut unqualified = tc.clone();
    unqualified.qualified = false;
    assert_eq!(
        resolve_closure(&request, &unqualified, &selections).unwrap_err(),
        ClosureError::Unavailable
    );
}

#[test]
fn closure_refuses_overlapping_logical_dependencies_and_changed_selected_bytes() {
    let a = version(build("A", vec![]), digest('a'), vec![]);
    let b = version(build("B", vec![]), digest('b'), vec![]);
    let a_sha = a.digest().unwrap();
    let b_sha = b.digest().unwrap();
    let mut edges = vec![root_edge(&a), root_edge(&b)];
    edges[0].name = "dep".into();
    edges[1].name = "dep/child".into();
    let request = closure_request(edges, Scope::Public);
    let roots = vec!["Init".into()];
    let parts = toolchain_parts();
    let tc = toolchain(&request, &roots, &parts);
    assert_eq!(
        resolve_closure(
            &request,
            &tc,
            &[
                selected(&a, &a_sha, request.scope),
                selected(&b, &b_sha, request.scope)
            ]
        )
        .unwrap_err(),
        ClosureError::Conflict
    );
    let request = closure_request(vec![root_edge(&a)], Scope::Public);
    let tc = toolchain(&request, &roots, &parts);
    let changed = version(a.build.clone(), digest('d'), vec![]);
    assert_eq!(
        resolve_closure(&request, &tc, &[selected(&changed, &a_sha, request.scope)]).unwrap_err(),
        ClosureError::Unavailable
    );
}
