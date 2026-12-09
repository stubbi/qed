use qed_core::package::{
    ArtifactRole, BuildInputs, ImportPart, Layout, PACKAGE_BUILD_SCHEMA, PartKind, Platform,
    SourceTree, SourceTreeEntry, ToolchainModuleParts,
};
use qed_verify::{
    import_observation::{
        self as obs, EffectiveModule, Import, Mode, Observation, Region, Root, RootRole,
    },
    lake_capture::measure,
    package_producer::{StockHashPlan, assemble, bind_stock_hashes, stock_hash_request},
    package_view::{
        OrdinaryModuleProjection, OrdinaryPackageViewBindings, project_ordinary_module,
    },
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn sha(b: &[u8]) -> String {
    qed_core::sha256_hex(b)
}
fn write(root: &Path, path: &str, bytes: &[u8]) {
    let p = root.join(path);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, bytes).unwrap();
}
const LIB: &str = ".lake/build/lib/lean/Base/Core";
const IR: &str = ".lake/build/ir/Base/Core";
// The fixture uses the actual binder and projection constructor rather than an arbitrary
// ModuleRecord paired with invented normalized view bytes. Native qualification is separate.
fn fixture_projection(
    root: &Path,
    project: &Path,
    build: &BuildInputs,
    source_sha256: &str,
) -> OrdinaryModuleProjection {
    let tc = root.join("observer-toolchain");
    write(&tc, "Init.olean", b"fixture init");
    let lib = project.join(".lake/build/lib/lean");
    let roots = [
        Root {
            path: tc,
            role: RootRole::Toolchain,
        },
        Root {
            path: lib,
            role: RootRole::Solution,
        },
    ];
    let init = Region {
        root_index: 0,
        path: "Init.olean".into(),
        part: "olean".into(),
        bytes: 12,
    };
    let target = Region {
        root_index: 1,
        path: "Base/Core.olean".into(),
        part: "olean".into(),
        bytes: fs::metadata(project.join(format!("{LIB}.olean")))
            .unwrap()
            .len(),
    };
    let report = Observation {
        schema: obs::SCHEMA.into(),
        lean_githash: obs::LEAN_PIN.into(),
        lean4lean_commit: None,
        finalized_main_module: None,
        mode: Mode::Module,
        target: "Base.Core".into(),
        roots: roots.iter().map(|r| r.path.clone()).collect(),
        toolchain_root_index: 0,
        effective_search_order: vec![0, 1, 0],
        global_level: "private".into(),
        import_state: "isolated-core".into(),
        finalizer: "Lean.Environment.finalizeImport".into(),
        load_ir_sig: false,
        finalized_is_module: true,
        trust_level: 0,
        direct_imports: [false, true]
            .map(|is_meta| Import {
                module: "Init".into(),
                import_all: false,
                is_exported: true,
                is_meta,
            })
            .to_vec(),
        target_loaded_oleans: vec![target],
        target_replay_part_index: Some(0),
        target_run_declared_names: Some(vec!["Base.t".into()]),
        modules: vec![EffectiveModule {
            module: "Init".into(),
            import_all: true,
            is_exported: false,
            is_meta: false,
            has_data: true,
            ir_phases: "all".into(),
            needs_ir_trans: false,
            data_is_module: false,
            declared_imports: vec![],
            oleans: vec![init.clone()],
            ir_parts: vec![],
            main_data_candidates: vec![0],
            ir_data_candidates: Some(vec![0]),
            server_data_candidates: Some(vec![0]),
            run_declared_names: None,
        }],
        finalized_regions: vec![init],
        ambiguous_loaded_data_choices: false,
        ordinary_names_disjoint: true,
        ordinary_selected_constants_match: true,
    };
    let bound = obs::bind(report, &roots, Mode::Module, "Base.Core").unwrap();
    let inventory = [ToolchainModuleParts {
        module: "Init".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: sha(b"fixture init"),
        }],
    }];
    project_ordinary_module(
        &bound,
        "Base.Core",
        source_sha256,
        &OrdinaryPackageViewBindings {
            toolchain_manifest_sha256: &build.toolchain_manifest_sha256,
            toolchain_modules: &inventory,
            local_root_index: 1,
            dependency: None,
        },
    )
    .unwrap()
}

struct Fixture {
    _temp: tempfile::TempDir,
    project: PathBuf,
    cache: PathBuf,
    map: PathBuf,
    source: SourceTree,
    build: BuildInputs,
    projection: OrdinaryModuleProjection,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("source");
        let cache = root.join("cache");
        let map = root.join("map.jsonl");
        write(
            &project,
            "Base/Core.lean",
            b"theorem t : True := True.intro\n",
        );
        for (p, b) in [
            (format!("{LIB}.olean"), b"olean".as_slice()),
            (format!("{LIB}.ilean"), b"ilean"),
            (format!("{LIB}.trace"), b"trace"),
            (format!("{IR}.c"), b"generated C"),
            (format!("{IR}.ltar"), b"archive"),
        ] {
            write(&project, &p, b);
        }
        write(&cache, "artifacts/f3895c3972c02ecd.ltar", b"archive");
        fs::write(
            &map,
            b"\"2026-03-17\"\n[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n",
        )
        .unwrap();
        let source_bytes = fs::read(project.join("Base/Core.lean")).unwrap();
        let source = SourceTree::new(vec![
            SourceTreeEntry::Directory {
                path: "Base".into(),
                mode: 0o755,
            },
            SourceTreeEntry::File {
                path: "Base/Core.lean".into(),
                mode: 0o644,
                bytes: source_bytes.len() as u64,
                sha256: sha(&source_bytes),
            },
        ])
        .unwrap();
        let build = BuildInputs {
            schema: PACKAGE_BUILD_SCHEMA.into(),
            package: "base".into(),
            repository: "github.com/example/base".into(),
            commit: "1".repeat(40),
            subdirectory: String::new(),
            source_tree_sha256: source.digest().unwrap(),
            toolchain_manifest_sha256: "2".repeat(64),
            platform: Platform {
                os: "linux".into(),
                architecture: "amd64".into(),
                variant: String::new(),
            },
            build_profile_sha256: "3".repeat(64),
            dependency_edges: vec![],
            declared_inputs: vec![],
        };
        let projection = fixture_projection(&root, &project, &build, &sha(&source_bytes));
        Self {
            _temp: temp,
            project,
            cache,
            map,
            source,
            build,
            projection,
        }
    }
    fn layout(&self) -> Layout {
        Layout {
            version: "registry-v1".into(),
            module_roots: vec!["Base".into()],
        }
    }
    fn report(&self) -> serde_json::Value {
        let mut parts = vec![];
        for (p, h) in [
            (format!("{IR}.c"), "0000000000000001"),
            (format!("{LIB}.ilean"), "0000000000000002"),
            (format!("{LIB}.olean"), "0000000000000003"),
            (format!("{LIB}.trace"), "0000000000000004"),
        ] {
            parts.push(serde_json::json!({"path":p,"bytes":fs::metadata(self.project.join(&p)).unwrap().len(),"lake_hash":h}));
        }
        serde_json::json!({"schema":"qed.lake-binary-file-hash/v1","lean_githash":qed_verify::import_observation::LEAN_PIN,"files":parts})
    }
}
#[test]
fn measures_before_manifest_and_binds_exact_artifacts_and_transport() {
    let f = Fixture::new();
    let measured = measure(&f.project, &f.cache, &f.map, &["Base.Core".into()]).unwrap();
    let request = stock_hash_request(&measured).unwrap();
    let requested: Vec<String> = serde_json::from_slice(&request).unwrap();
    assert_eq!(requested.len(), 4);
    let hashes = bind_stock_hashes(
        &f.project,
        &measured,
        &serde_json::to_vec(&f.report()).unwrap(),
    )
    .unwrap();
    let result = assemble(
        f.build.clone(),
        &f.source,
        f.layout(),
        vec![f.projection.clone()],
        measured,
        hashes,
    )
    .unwrap();
    assert_eq!(result.manifest.files.len(), 5);
    let o = result
        .manifest
        .files
        .iter()
        .find(|f| f.role == ArtifactRole::Module)
        .unwrap();
    assert_eq!(o.sha256, sha(b"olean"));
    assert_eq!(o.lake_hash.as_deref(), Some("0000000000000003"));
    assert_eq!(result.manifest.modules, [f.projection.record().clone()]);
    assert_eq!(result.manifest.modules[0].imports.len(), 2);
    assert_eq!(
        result.manifest.modules[0].imports[0].mode,
        "lean4331-a0-e1-m0"
    );
    assert_eq!(
        result.manifest.modules[0].imports[1].mode,
        "lean4331-a0-e1-m1"
    );
    assert_eq!(result.manifest_sha256, result.manifest.digest().unwrap());
    result
        .capture
        .transport
        .validate(&result.manifest_sha256, &result.capture.mapping)
        .unwrap();
    assert_eq!(result.capture.transport.archives[0].sha256, sha(b"archive"));
    assert_eq!(
        result.normalized_views["Base.Core"],
        f.projection.normalized_view()
    );
    assert!(
        !result
            .manifest
            .files
            .iter()
            .any(|f| f.path.ends_with(".ltar"))
    );
}
#[test]
fn refuses_missing_extra_or_mismatched_native_hashes() {
    for case in 0..5 {
        let f = Fixture::new();
        let measured = measure(&f.project, &f.cache, &f.map, &["Base.Core".into()]).unwrap();
        let mut report = f.report();
        match case {
            0 => {
                report["files"].as_array_mut().unwrap().pop();
            }
            1 => {
                report["files"][0]["path"] = serde_json::json!("unknown");
            }
            2 => {
                report["files"][0]["bytes"] = serde_json::json!(123);
            }
            3 => {
                report["lean_githash"] = serde_json::json!("wrong");
            }
            4 => {
                write(&f.project, &format!("{LIB}.olean"), b"other");
            }
            _ => unreachable!(),
        }
        assert!(
            bind_stock_hashes(&f.project, &measured, &serde_json::to_vec(&report).unwrap())
                .is_err(),
            "case {case}"
        );
    }
}
#[test]
fn refuses_different_source_part_view_or_module_sets() {
    for case in 0..6 {
        let mut f = Fixture::new();
        if case == 1 {
            // A separately measured producer target differs from the earlier projected bytes.
            write(
                &f.project,
                &format!("{LIB}.olean"),
                b"different ordinary olean",
            );
        }
        let measured = measure(&f.project, &f.cache, &f.map, &["Base.Core".into()]).unwrap();
        let hashes = bind_stock_hashes(
            &f.project,
            &measured,
            &serde_json::to_vec(&f.report()).unwrap(),
        )
        .unwrap();
        let mut projections = vec![f.projection.clone()];
        match case {
            0 => f.build.source_tree_sha256 = "4".repeat(64),
            1 => {}
            2 => {
                projections[0] = fixture_projection(
                    f.project.parent().unwrap(),
                    &f.project,
                    &f.build,
                    &"4".repeat(64),
                )
            }
            3 => projections.clear(),
            4 => projections.push(f.projection.clone()),
            5 => f.build.toolchain_manifest_sha256 = "4".repeat(64),
            _ => unreachable!(),
        }
        assert!(
            assemble(
                f.build.clone(),
                &f.source,
                f.layout(),
                projections,
                measured,
                hashes
            )
            .is_err(),
            "case {case}"
        );
    }
}

#[test]
fn stock_hash_plan_is_separate_and_requires_successful_exact_report() {
    use qed_verify::local::{Outcome, Stage};
    let f = Fixture::new();
    let root = f.project.parent().unwrap();
    let tc = root.join("toolchain");
    let work = root.join("hash-step");
    write(&tc, "bin/lean", b"fixture tool only");
    fs::create_dir_all(tc.join("lib/lean")).unwrap();
    fs::create_dir(&work).unwrap();
    let measured = measure(&f.project, &f.cache, &f.map, &["Base.Core".into()]).unwrap();
    let plan = StockHashPlan::prepare(&work, &f.project, &tc, &measured).unwrap();
    let cmd = plan.command();
    assert_eq!(cmd.stage, Stage::Replay);
    assert!(!cmd.network);
    assert!(cmd.strict_dependency_readback);
    assert!(cmd.ro.contains(&f.project));
    assert!(cmd.ro.contains(&tc));
    assert!(!cmd.rw.contains(&f.project));
    fs::write(
        cmd.stdout_to.as_ref().unwrap(),
        serde_json::to_vec(&f.report()).unwrap(),
    )
    .unwrap();
    assert!(
        plan.finish(
            &Outcome {
                exit_code: Some(1),
                ..Outcome::default()
            },
            &measured
        )
        .is_err()
    );

    let work = root.join("second-hash-step");
    fs::create_dir(&work).unwrap();
    let plan = StockHashPlan::prepare(&work, &f.project, &tc, &measured).unwrap();
    fs::write(
        plan.command().stdout_to.as_ref().unwrap(),
        serde_json::to_vec(&f.report()).unwrap(),
    )
    .unwrap();
    assert!(
        plan.finish(
            &Outcome {
                exit_code: Some(0),
                ..Outcome::default()
            },
            &measured
        )
        .is_ok()
    );
}
