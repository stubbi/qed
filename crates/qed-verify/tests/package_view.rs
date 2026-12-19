use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, ImportOrigin, ImportPart, Layout, ModuleViewIdentity,
    PACKAGE_BUILD_SCHEMA, PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Platform,
    ToolchainModuleParts,
};
use qed_verify::{
    import_observation::{
        self as obs, BoundObservation, EffectiveModule, Import, Mode, Observation, Region, Root,
        RootRole,
    },
    package_view::{DependencyViewRoot, OrdinaryPackageViewBindings, project_ordinary_module},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

const TC: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SRC: &str = "2222222222222222222222222222222222222222222222222222222222222222";
fn h(b: &[u8]) -> String {
    qed_core::sha256_hex(b)
}
fn import(name: &str, meta: bool) -> Import {
    Import {
        module: name.into(),
        import_all: false,
        is_exported: true,
        is_meta: meta,
    }
}
fn region(root_index: usize, module: &str, part: &str, root: &Path) -> Region {
    let path = format!("{}.{part}", module.replace('.', "/"));
    Region {
        root_index,
        bytes: fs::metadata(root.join(&path)).unwrap().len(),
        path,
        part: part.into(),
    }
}
fn module(
    name: &str,
    oleans: Vec<Region>,
    ir_parts: Vec<Region>,
    declared_imports: Vec<Import>,
    toolchain: bool,
) -> EffectiveModule {
    EffectiveModule {
        module: name.into(),
        import_all: true,
        is_exported: false,
        is_meta: false,
        has_data: true,
        ir_phases: "all".into(),
        needs_ir_trans: false,
        data_is_module: toolchain,
        declared_imports,
        oleans,
        ir_parts,
        main_data_candidates: if toolchain { vec![0, 1, 2] } else { vec![0] },
        ir_data_candidates: Some(if toolchain { vec![4] } else { vec![0] }),
        server_data_candidates: Some(if toolchain { vec![0, 1, 2] } else { vec![0] }),
        run_declared_names: (!toolchain).then(|| vec![format!("{name}.example")]),
    }
}
fn report(
    roots: &[Root],
    target: &str,
    target_root: usize,
    modules: Vec<EffectiveModule>,
    imports: Vec<Import>,
) -> Observation {
    let final_regions = modules
        .iter()
        .flat_map(|m| m.oleans.iter())
        .chain(modules.iter().flat_map(|m| m.ir_parts.iter()))
        .cloned()
        .collect();
    Observation {
        schema: obs::SCHEMA.into(),
        lean_githash: obs::LEAN_PIN.into(),
        lean4lean_commit: None,
        finalized_main_module: None,
        mode: Mode::Module,
        target: target.into(),
        roots: roots.iter().map(|r| r.path.clone()).collect(),
        toolchain_root_index: 0,
        effective_search_order: (0..roots.len()).chain([0]).collect(),
        global_level: "private".into(),
        import_state: "isolated-core".into(),
        finalizer: "Lean.Environment.finalizeImport".into(),
        load_ir_sig: false,
        finalized_is_module: true,
        trust_level: 0,
        direct_imports: imports,
        target_loaded_oleans: vec![region(
            target_root,
            target,
            "olean",
            &roots[target_root].path,
        )],
        target_replay_part_index: Some(0),
        target_run_declared_names: Some(vec![format!("{target}.example")]),
        modules,
        finalized_regions: final_regions,
        ambiguous_loaded_data_choices: true,
        ordinary_names_disjoint: true,
        ordinary_selected_constants_match: true,
    }
}
struct Fixture {
    _tmp: tempfile::TempDir,
    tc: PathBuf,
    base: PathBuf,
    mid: PathBuf,
    inventory: Vec<ToolchainModuleParts>,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let tc = root.join("tc");
        let base = root.join("base");
        let mid = root.join("mid");
        for p in [&tc, &base.join("Base"), &mid.join("Mid")] {
            fs::create_dir_all(p).unwrap();
        }
        let kinds = [
            ("olean", PartKind::Olean),
            ("olean.server", PartKind::OleanServer),
            ("olean.private", PartKind::OleanPrivate),
            ("ir.sig", PartKind::IrSig),
            ("ir", PartKind::Ir),
        ];
        let mut parts = vec![];
        for (part, kind) in kinds {
            fs::write(tc.join(format!("Init.{part}")), part.as_bytes()).unwrap();
            parts.push(ImportPart {
                kind,
                sha256: h(part.as_bytes()),
            });
        }
        for (p, b) in [
            (base.join("Base/Core.olean"), b"base".as_slice()),
            (mid.join("Mid/Core.olean"), b"mid".as_slice()),
            (mid.join("Mid/Helper.olean"), b"helper".as_slice()),
        ] {
            fs::write(p, b).unwrap();
        }
        Self {
            _tmp: tmp,
            tc,
            base,
            mid,
            inventory: vec![ToolchainModuleParts {
                module: "Init".into(),
                parts,
            }],
        }
    }
    fn tc_module(&self) -> EffectiveModule {
        module(
            "Init",
            ["olean", "olean.server", "olean.private"]
                .map(|part| region(0, "Init", part, &self.tc))
                .to_vec(),
            ["ir.sig", "ir"]
                .map(|part| region(0, "Init", part, &self.tc))
                .to_vec(),
            vec![],
            true,
        )
    }
    fn base_bound(&self) -> BoundObservation {
        let roots = [
            Root {
                path: self.tc.clone(),
                role: RootRole::Toolchain,
            },
            Root {
                path: self.base.clone(),
                role: RootRole::Solution,
            },
        ];
        obs::bind(
            report(
                &roots,
                "Base.Core",
                1,
                vec![self.tc_module()],
                vec![import("Init", false), import("Init", true)],
            ),
            &roots,
            Mode::Module,
            "Base.Core",
        )
        .unwrap()
    }
    fn mid_bound(&self) -> BoundObservation {
        let roots = [
            Root {
                path: self.tc.clone(),
                role: RootRole::Toolchain,
            },
            Root {
                path: self.base.clone(),
                role: RootRole::Dependency,
            },
            Root {
                path: self.mid.clone(),
                role: RootRole::Solution,
            },
        ];
        let base = module(
            "Base.Core",
            vec![region(1, "Base.Core", "olean", &self.base)],
            vec![],
            vec![import("Init", false), import("Init", true)],
            false,
        );
        let helper = module(
            "Mid.Helper",
            vec![region(2, "Mid.Helper", "olean", &self.mid)],
            vec![],
            vec![import("Init", false), import("Init", true)],
            false,
        );
        obs::bind(
            report(
                &roots,
                "Mid.Core",
                2,
                vec![self.tc_module(), base, helper],
                vec![
                    import("Init", false),
                    import("Init", true),
                    import("Base.Core", false),
                    import("Mid.Helper", false),
                ],
            ),
            &roots,
            Mode::Module,
            "Mid.Core",
        )
        .unwrap()
    }
    fn base_manifest(&self) -> PackageVersion {
        let base = self.base_bound();
        let projected = project_ordinary_module(
            &base,
            "Base.Core",
            SRC,
            &OrdinaryPackageViewBindings {
                toolchain_manifest_sha256: TC,
                toolchain_modules: &self.inventory,
                local_root_index: 1,
                dependency: None,
            },
        )
        .unwrap();
        let record = projected.record().clone();
        let build = BuildInputs {
            schema: PACKAGE_BUILD_SCHEMA.into(),
            package: "base".into(),
            repository: "github.com/example/base".into(),
            commit: "1".repeat(40),
            subdirectory: String::new(),
            source_tree_sha256: SRC.into(),
            toolchain_manifest_sha256: TC.into(),
            platform: Platform {
                os: "linux".into(),
                architecture: "amd64".into(),
                variant: String::new(),
            },
            build_profile_sha256: "3".repeat(64),
            dependency_edges: vec![],
            declared_inputs: vec![],
        };
        PackageVersion {
            schema: PACKAGE_VERSION_SCHEMA.into(),
            build_key: build.key().unwrap(),
            build,
            mount_layout: Layout {
                version: "registry-v1".into(),
                module_roots: vec!["Base".into()],
            },
            files: vec![Artifact {
                path: record.parts[0].path.clone(),
                mode: 0o644,
                sha256: record.parts[0].sha256.clone(),
                size: 4,
                lake_hash: Some("0000000000000000".into()),
                role: ArtifactRole::Module,
            }],
            modules: vec![record],
        }
    }
}
#[test]
fn projects_ordered_flags_origins_and_exact_loaded_part_identities() {
    let f = Fixture::new();
    let base = f.base_manifest();
    let digest = base.digest().unwrap();
    let bound = f.mid_bound();
    let bindings = OrdinaryPackageViewBindings {
        toolchain_manifest_sha256: TC,
        toolchain_modules: &f.inventory,
        local_root_index: 2,
        dependency: Some(DependencyViewRoot {
            root_index: 1,
            manifest_sha256: &digest,
            manifest: &base,
        }),
    };
    let projected = project_ordinary_module(&bound, "Mid.Core", SRC, &bindings).unwrap();
    let r = projected.record();
    assert_eq!(r.identity.source_sha256, SRC);
    assert_eq!(r.identity.toolchain_manifest_sha256, TC);
    assert_eq!(r.identity.closure_sha256, h(projected.normalized_view()));
    assert_eq!(r.parts[0].kind, PartKind::Olean);
    assert_eq!(r.parts[0].path, ".lake/build/lib/lean/Mid/Core.olean");
    assert_eq!(r.parts[0].sha256, h(b"mid"));
    assert_eq!(
        r.imports
            .iter()
            .map(|i| i.module.as_str())
            .collect::<Vec<_>>(),
        ["Init", "Init", "Base.Core", "Mid.Helper"]
    );
    assert_eq!(r.imports[0].mode, "lean4331-a0-e1-m0");
    assert_eq!(r.imports[1].mode, "lean4331-a0-e1-m1");
    assert_eq!(r.imports[0].origin, ImportOrigin::Toolchain);
    assert_eq!(r.imports[0].parts, f.inventory[0].parts);
    assert_eq!(
        r.imports[2].origin,
        ImportOrigin::Package {
            manifest_sha256: digest.clone()
        }
    );
    assert_eq!(r.imports[2].parts[0].sha256, h(b"base"));
    assert_eq!(r.imports[3].origin, ImportOrigin::Local);
    assert_eq!(r.imports[3].parts[0].sha256, h(b"helper"));
    ModuleViewIdentity::from_record(r, &[PartKind::Olean]).unwrap();
    let json: serde_json::Value = serde_json::from_slice(projected.normalized_view()).unwrap();
    assert_eq!(json["roots"][0]["kind"], "toolchain");
    assert_eq!(json["roots"][1]["manifest_sha256"], digest);
    assert_eq!(
        json["modules"][0]["main_data_candidates"],
        serde_json::json!([0, 1, 2])
    );
    for root in &bound.observation.roots {
        assert!(
            !String::from_utf8_lossy(projected.normalized_view()).contains(root.to_str().unwrap())
        );
    }
}
#[test]
fn relocation_does_not_change_view_but_measured_flags_or_candidate_sets_do() {
    let first = Fixture::new();
    let second = Fixture::new();
    let project = |f: &Fixture, bound: &BoundObservation| {
        let base = f.base_manifest();
        let hash = base.digest().unwrap();
        project_ordinary_module(
            bound,
            "Mid.Core",
            SRC,
            &OrdinaryPackageViewBindings {
                toolchain_manifest_sha256: TC,
                toolchain_modules: &f.inventory,
                local_root_index: 2,
                dependency: Some(DependencyViewRoot {
                    root_index: 1,
                    manifest_sha256: &hash,
                    manifest: &base,
                }),
            },
        )
        .unwrap()
    };
    let bound = first.mid_bound();
    let original = project(&first, &bound);
    assert_eq!(original, project(&second, &second.mid_bound()));
    let mut changed = bound.clone();
    changed.observation.direct_imports[1].is_meta = false;
    assert_ne!(
        original.record().identity.closure_sha256,
        project(&first, &changed).record().identity.closure_sha256
    );
    let mut changed = bound;
    changed.observation.modules[0].main_data_candidates = vec![0, 1];
    assert_ne!(
        original.record().identity.closure_sha256,
        project(&first, &changed).record().identity.closure_sha256
    );
}
#[test]
fn refuses_mismatched_exact_inventory_dependency_or_ordinary_data_view() {
    let f = Fixture::new();
    let base = f.base_manifest();
    let digest = base.digest().unwrap();
    let bound = f.mid_bound();
    let bindings = OrdinaryPackageViewBindings {
        toolchain_manifest_sha256: TC,
        toolchain_modules: &f.inventory,
        local_root_index: 2,
        dependency: Some(DependencyViewRoot {
            root_index: 1,
            manifest_sha256: &digest,
            manifest: &base,
        }),
    };
    let mut changed = bound.clone();
    changed.observation.modules[1].main_data_candidates = vec![0, 1];
    assert!(project_ordinary_module(&changed, "Mid.Core", SRC, &bindings).is_err());
    let mut changed = bound.clone();
    changed.parts[0].sha256 = "a".repeat(64);
    assert!(project_ordinary_module(&changed, "Mid.Core", SRC, &bindings).is_err());
    let mut changed = bound.clone();
    changed.observation.modules[1].declared_imports[1].is_meta = false;
    assert!(project_ordinary_module(&changed, "Mid.Core", SRC, &bindings).is_err());
    let wrong = OrdinaryPackageViewBindings {
        dependency: Some(DependencyViewRoot {
            root_index: 1,
            manifest_sha256: TC,
            manifest: &base,
        }),
        ..bindings
    };
    assert!(project_ordinary_module(&bound, "Mid.Core", SRC, &wrong).is_err());
}
