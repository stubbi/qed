use super::*;
use crate::env::{KernelInput as Input, ParserSpec};

fn pool() -> Pool {
    Pool {
        environment: "v4.33.1-fc-9097e2f9".into(),
        image_digest: "sha256:aa".into(),
        name_table_sha256: "bb".repeat(32),
    }
}

fn lines(ls: &[&str]) -> Vec<String> {
    ls.iter().map(|l| l.to_string()).collect()
}

fn entry(name: &str, ls: &[&str], copy: bool) -> Entry {
    let lines = lines(ls);
    Entry {
        name: name.into(),
        entry_sha256: "cc".repeat(32),
        form: CANONICAL_FORM.into(),
        lines_sha256: lines_sha256(&lines),
        copy,
        lines,
    }
}

fn module(name: &str, imports: Vec<Import>, entries: Vec<Entry>) -> RegistryModule {
    let mut m = RegistryModule {
        hash: String::new(),
        module: name.into(),
        environment: pool().environment,
        imports,
        entries,
    };
    m.hash = registry_module_sha256(&m).unwrap();
    m
}

fn lib(name: &str) -> Import {
    Import {
        module: name.into(),
        registry: None,
    }
}

fn reg(m: &RegistryModule) -> Import {
    Import {
        module: m.module.clone(),
        registry: Some(m.hash.clone()),
    }
}

/// A submission that imports `Mathlib.Data.Nat` and registry module `Lt.B`, which imports
/// registry module `Lt.A` and `Init`.
fn request() -> KernelRequest {
    let a = module(
        "Lt.A",
        vec![lib("Init")],
        vec![
            entry("A.x", &["{\"a\":1}"], false),
            entry("A.t", &["{\"meta\":1}", "{\"t\":1}"], true),
        ],
    );
    let b = module(
        "Lt.B",
        vec![reg(&a), lib("Init")],
        vec![entry("B.y", &["{\"b\":1}"], false)],
    );
    let export = lines(&["{\"s\":1}", "{\"s\":2}"]);
    KernelRequest {
        schema: REQUEST_SCHEMA.into(),
        environment: pool().environment,
        library: Library {
            image_digest: pool().image_digest,
            name_table_sha256: pool().name_table_sha256,
        },
        export: CanonicalExport {
            form: CANONICAL_FORM.into(),
            sha256: lines_sha256(&export),
            lines: export,
        },
        imports: vec![lib("Mathlib.Data.Nat"), reg(&b)],
        registry_modules: vec![b, a],
    }
}

#[test]
fn a_request_becomes_the_kernel_input_of_its_closure_in_import_order() {
    let input = request().kernel_input(&pool()).unwrap();
    let text = String::from_utf8(input.bytes.clone()).unwrap();
    assert_eq!(
        text,
        "{\"format\":\"qed.kernel-input/v1\",\"imports\":[[\"Mathlib\",\"Data\",\"Nat\"],[\"Init\"]],\"units\":4}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":1}\n{\"a\":1}\n\
         {\"copies\":[0],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":2}\n{\"meta\":1}\n{\"t\":1}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":1}\n{\"b\":1}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"submission\",\"lines\":2}\n{\"s\":1}\n{\"s\":2}\n"
    );
    assert_eq!(input.library_imports, vec!["Mathlib.Data.Nat", "Init"]);
    let r = request();
    assert_eq!(
        input.registry_modules,
        vec![
            r.registry_modules[1].hash.clone(),
            r.registry_modules[0].hash.clone()
        ]
    );
    assert_eq!(input.sha256, hex::encode(Sha256::digest(&input.bytes)));
}

#[test]
fn a_request_reads_and_writes_as_json() {
    let r = request();
    let text = serde_json::to_string(&r).unwrap();
    assert_eq!(serde_json::from_str::<KernelRequest>(&text).unwrap(), r);
    let unknown = text.replacen("\"schema\"", "\"extra\":1,\"schema\"", 1);
    assert!(serde_json::from_str::<KernelRequest>(&unknown).is_err());
}

fn refusal(f: impl FnOnce(&mut KernelRequest)) -> RequestError {
    let mut r = request();
    f(&mut r);
    r.kernel_input(&pool()).unwrap_err()
}

/// Re-hash a registry module after a change, as a forger who controls the request would.
fn rehash(m: &mut RegistryModule) {
    m.hash = registry_module_sha256(m).unwrap();
}

#[test]
fn a_slot_refuses_requests_for_another_pool() {
    assert!(matches!(
        refusal(|r| r.library.image_digest = "sha256:other".into()),
        RequestError::Image { .. }
    ));
    assert!(matches!(
        refusal(|r| r.library.name_table_sha256 = "dd".repeat(32)),
        RequestError::NameTable { .. }
    ));
    assert!(matches!(
        refusal(|r| r.environment = "v4.33.1-core".into()),
        RequestError::Environment { .. }
    ));
    assert!(matches!(
        refusal(|r| r.schema = "qed.kernel-request/v0".into()),
        RequestError::Schema(_)
    ));
}

#[test]
fn a_slot_refuses_lines_that_do_not_hash_to_what_the_request_names() {
    let e = refusal(|r| r.export.lines[1] = "{\"s\":3}".into());
    assert!(matches!(e, RequestError::LinesHash { .. }), "{e}");
    assert_eq!(e.code(), "request_hash");
    // An entry's lines changed, its hash left: the lines no longer hash to it.
    let e = refusal(|r| r.registry_modules[1].entries[0].lines[0] = "{\"a\":2}".into());
    assert!(matches!(e, RequestError::LinesHash { .. }), "{e}");
    // The lines and their hash changed, the module's hash left: the module no longer hashes.
    let e = refusal(|r| {
        let en = &mut r.registry_modules[1].entries[0];
        en.lines[0] = "{\"a\":2}".into();
        en.lines_sha256 = lines_sha256(&en.lines);
    });
    assert!(matches!(e, RequestError::ModuleHash { .. }), "{e}");
}

#[test]
fn a_copy_is_exactly_one_theorem_declaration_until_its_ordinal_is_authenticated() {
    let e = refusal(|r| {
        let m = &mut r.registry_modules[1];
        let copy = &mut m.entries[1];
        copy.lines.insert(1, "{\"dependency\":1}".into());
        copy.lines_sha256 = lines_sha256(&copy.lines);
        rehash(m);
    });
    assert!(matches!(e, RequestError::CopyShape { lines: 3, .. }), "{e}");
    let e = refusal(|r| {
        let m = &mut r.registry_modules[1];
        let copy = &mut m.entries[1];
        copy.lines.truncate(1);
        copy.lines_sha256 = lines_sha256(&copy.lines);
        rehash(m);
    });
    assert!(matches!(e, RequestError::CopyShape { lines: 1, .. }), "{e}");
}

#[test]
fn a_slot_refuses_a_registry_module_whose_imports_differ_from_its_hash() {
    let e = refusal(|r| {
        r.registry_modules[0].imports.pop();
    });
    assert!(matches!(e, RequestError::ModuleHash { .. }), "{e}");
}

#[test]
fn a_slot_refuses_an_import_under_another_name_than_its_module_records() {
    // The header imports Lt.B's hash as Lt.C.
    let e = refusal(|r| r.imports[1].module = "Lt.C".into());
    assert!(matches!(e, RequestError::ModuleName { .. }), "{e}");
    // A registry module recorded under another name, re-hashed: the importer's name differs.
    let e = refusal(|r| {
        r.registry_modules[1].module = "Lt.Other".into();
        rehash(&mut r.registry_modules[1]);
    });
    assert!(
        matches!(
            e,
            RequestError::MissingModule { .. } | RequestError::ModuleName { .. }
        ),
        "{e}"
    );
}

#[test]
fn a_slot_refuses_a_registry_module_of_another_environment() {
    let e = refusal(|r| {
        r.registry_modules[1].environment = "v4.33.1-core".into();
        rehash(&mut r.registry_modules[1]);
    });
    assert!(matches!(e, RequestError::ModuleEnvironment { .. }), "{e}");
}

#[test]
fn a_slot_refuses_a_request_that_leaves_out_a_module_of_the_closure() {
    let e = refusal(|r| {
        r.registry_modules.pop();
    });
    assert!(matches!(e, RequestError::MissingModule { .. }), "{e}");
    let e = refusal(|r| {
        r.registry_modules.remove(0);
    });
    assert!(matches!(e, RequestError::MissingModule { .. }), "{e}");
}

#[test]
fn a_slot_refuses_a_module_outside_the_closure_and_one_name_twice() {
    let e = refusal(|r| {
        let extra = module(
            "Lt.Z",
            vec![lib("Init")],
            vec![entry("Z.z", &["{\"z\":1}"], false)],
        );
        r.registry_modules.push(extra);
    });
    assert!(matches!(e, RequestError::ExtraModule(_)), "{e}");
    let e = refusal(|r| {
        let twin = module("Lt.A", vec![], vec![entry("Z.z", &["{\"z\":1}"], false)]);
        r.registry_modules.push(twin);
    });
    assert!(matches!(e, RequestError::SameName(..)), "{e}");
    let e = refusal(|r| {
        let again = r.registry_modules[0].clone();
        r.registry_modules.push(again);
    });
    assert!(matches!(e, RequestError::DuplicateModule(_)), "{e}");
}

#[test]
fn a_slot_refuses_lines_past_the_limits_and_other_forms() {
    let e = refusal(|r| {
        r.export.lines = vec!["x".repeat(MAX_LINE_BYTES + 1)];
        r.export.sha256 = lines_sha256(&r.export.lines);
    });
    assert!(matches!(e, RequestError::LineTooLong { .. }), "{e}");
    let e = refusal(|r| {
        r.export.lines = vec!["{}\n{}".into()];
        r.export.sha256 = lines_sha256(&r.export.lines);
    });
    assert!(matches!(e, RequestError::LineBreak { .. }), "{e}");
    let e = refusal(|r| {
        r.export.lines = vec!["y".repeat(MAX_LINE_BYTES - 1); 17];
        r.export.sha256 = lines_sha256(&r.export.lines);
    });
    assert!(matches!(e, RequestError::ExportTooLarge(_)), "{e}");
    let e = refusal(|r| {
        r.export.lines.clear();
        r.export.sha256 = lines_sha256(&r.export.lines);
    });
    assert_eq!(e, RequestError::EmptyExport);
    let e = refusal(|r| r.export.form = "qed.canonical-export/v2".into());
    assert!(matches!(e, RequestError::Form { .. }), "{e}");
    let e = refusal(|r| r.imports[0].module = "Mathlib..Nat".into());
    assert!(matches!(e, RequestError::ModuleNameSyntax(_)), "{e}");
    let e = refusal(|r| r.imports[0].module = "Mathlib.«Nat»".into());
    assert!(matches!(e, RequestError::ModuleNameSyntax(_)), "{e}");
}

#[test]
fn the_switch_names_environments() {
    assert!(!switched_on(None, "v4.33.1-fc-9097e2f9"));
    assert!(!switched_on(Some(""), "v4.33.1-fc-9097e2f9"));
    assert!(switched_on(
        Some("v4.33.1-fc-9097e2f9"),
        "v4.33.1-fc-9097e2f9"
    ));
    assert!(switched_on(
        Some("a, v4.33.1-fc-9097e2f9"),
        "v4.33.1-fc-9097e2f9"
    ));
    assert!(!switched_on(Some("v4.33.1-fc"), "v4.33.1-fc-9097e2f9"));
}

fn fake_kernel(dir: &std::path::Path, script: &str) -> KernelSpec {
    let path = dir.join("kernel.sh");
    std::fs::write(&path, script).unwrap();
    KernelSpec {
        name: "lean-4.33.1".into(),
        input: Input::Fresh,
        argv: vec![],
        shared_module_imports: false,
        from: String::new(),
        version: String::new(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some("lean".into()),
        own: true,
        reader: None,
        export_input: Some(ExportInputSpec {
            argv: vec!["/bin/sh".into(), path.display().to_string()],
            parser: ParserSpec {
                source: "stubbi/qed".into(),
                path: "deploy/lean/export-input/leanchecker/QedLeancheckerForm.lean".into(),
                sha256: "ee".repeat(32),
            },
        }),
    }
}

#[test]
fn a_kernel_that_does_not_get_ready_is_not_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let k = fake_kernel(dir.path(), "echo busy; exit 0\n");
    assert!(prepare(&k, &SlotMode::Cold, &[], 60).is_err());
    let mut no_input = k.clone();
    no_input.export_input = None;
    assert!(prepare(&no_input, &SlotMode::Cold, &[], 60).is_err());
}

#[test]
fn an_import_that_never_prints_ready_has_a_wall_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = fake_kernel(dir.path(), "exec sleep 30\n");
    let start = std::time::Instant::now();
    assert!(prepare(&kernel, &SlotMode::Cold, &[], 1).is_err());
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[cfg(target_os = "linux")]
mod process {
    use super::*;

    fn run(script: &str, mode: SlotMode, limits: Limits) -> (Outcome, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let k = fake_kernel(dir.path(), script);
        let envs = vec![("QED_TEST_DIR".to_string(), dir.path().display().to_string())];
        let input = request().kernel_input(&pool()).unwrap();
        let prepared = prepare(&k, &mode, &envs, 60).unwrap();
        (prepared.check(&input, limits), dir)
    }

    #[test]
    fn the_kernel_reads_the_input_and_its_exit_code_is_the_verdict() {
        let script = "echo \"$@\" > \"$QED_TEST_DIR/args\"; echo ready; cat > \"$QED_TEST_DIR/input\"; \
                      echo 'checked 3 declarations'; exit 0\n";
        let (o, dir) = run(
            script,
            SlotMode::Pool(vec!["Mathlib".into()]),
            Limits::default(),
        );
        assert_eq!(o.verdict, Verdict::Accepted, "{o:?}");
        assert_eq!(o.checked, Some(3));
        assert_eq!(o.exit_code, Some(0));
        assert_eq!(o.kernel, "lean-4.33.1");
        assert!(o.parser.ends_with(&format!("@sha256:{}", "ee".repeat(32))));
        let input = request().kernel_input(&pool()).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("input")).unwrap(),
            input.bytes
        );
        assert_eq!(o.input_sha256.as_deref(), Some(input.sha256.as_str()));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("args")).unwrap(),
            "--pool Mathlib\n"
        );
        for (code, verdict) in [
            (1, Verdict::Crashed),
            (10, Verdict::Rejected),
            (2, Verdict::Malformed),
            (3, Verdict::Crashed),
        ] {
            let (o, _d) = run(
                &format!("echo ready; cat > /dev/null; exit {code}\n"),
                SlotMode::Cold,
                Limits::default(),
            );
            assert_eq!(o.verdict, verdict, "{o:?}");
        }
    }

    #[test]
    fn an_unread_input_is_never_a_verdict() {
        for code in [0, 10] {
            let (o, _d) = run(
                &format!("exec 0<&-; echo ready; exit {code}\n"),
                SlotMode::Cold,
                Limits::default(),
            );
            assert_eq!(o.verdict, Verdict::Crashed, "{o:?}");
        }
    }

    #[test]
    fn a_kernel_past_its_cpu_limit_is_killed_with_kernel_time_limit() {
        let limits = Limits {
            cpu_seconds: 1,
            wall_seconds: 60,
        };
        let (o, _d) = run(
            "echo ready; cat > /dev/null; while :; do :; done\n",
            SlotMode::Cold,
            limits,
        );
        assert_eq!(o.verdict, Verdict::KernelTimeLimit, "{o:?}");
        assert_eq!(o.code.as_deref(), Some("kernel_time_limit"));
        assert!(o.cpu_ms >= 900 && o.cpu_ms < 5000, "{o:?}");
    }

    #[test]
    fn the_cpu_limit_counts_from_the_lease() {
        // The import before the lease takes 1.5 s of the shell's own CPU, more than the check's
        // limit of 1 s; the check after it takes almost none and passes.
        let limits = Limits {
            cpu_seconds: 1,
            wall_seconds: 60,
        };
        let (o, _d) = run(
            "t=$(( $(getconf CLK_TCK) * 3 / 2 )); \
             while :; do read -r l < /proc/$$/stat; set -- $l; [ $((${14} + ${15})) -ge $t ] && break; done; \
             echo ready; cat > /dev/null; exit 0\n",
            SlotMode::Cold,
            limits,
        );
        assert_eq!(o.verdict, Verdict::Accepted, "{o:?}");
        assert!(o.cpu_ms_total >= 1400, "{o:?}");
        assert!(o.cpu_ms < 1000, "{o:?}");
    }

    #[test]
    fn a_kernel_that_does_not_answer_is_killed_at_the_wall_limit() {
        let limits = Limits {
            cpu_seconds: 30,
            wall_seconds: 1,
        };
        let (o, _d) = run(
            "echo ready; cat > /dev/null; sleep 30\n",
            SlotMode::Cold,
            limits,
        );
        assert_eq!(o.verdict, Verdict::Crashed, "{o:?}");
        assert_eq!(o.code.as_deref(), Some("kernel_wall_limit"));
    }
}

#[test]
fn command_status_distinguishes_rejection_from_a_missing_verdict() {
    assert_eq!(Verdict::Accepted.command_exit(), 0);
    assert_eq!(Verdict::Rejected.command_exit(), 1);
    assert_eq!(Verdict::Refused.command_exit(), 2);
    assert_eq!(Verdict::Malformed.command_exit(), 4);
    assert_eq!(Verdict::Crashed.command_exit(), 5);
    assert_eq!(Verdict::KernelTimeLimit.command_exit(), 124);
}

#[test]
fn only_canonical_library_quotes_are_decoded_and_mounted_requests_refuse_registry_entries() {
    let command = CheckCommand {
        env: "env.json".into(),
        library_id: Some(pool().environment),
        kernel: "lean-4.33.1".into(),
        request: "/dev/stdin".into(),
        image_digest: pool().image_digest,
        name_table_sha256: pool().name_table_sha256,
        cpu_seconds: 30,
    };
    let mut r = request();
    assert!(command.check_imports(&r).is_err());
    r.registry_modules.clear();
    assert!(command.check_imports(&r).is_err());
    r.imports = vec![
        lib("FormalConjectures.ErdosProblems.«1»"),
        lib("FormalConjectures.Arxiv.«0805.3777».TensorRank"),
    ];
    command.check_imports(&r).unwrap();
    let input = r.kernel_input(&pool()).unwrap();
    let header: serde_json::Value =
        serde_json::from_slice(input.bytes.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(
        header["imports"],
        serde_json::json!([
            ["FormalConjectures", "ErdosProblems", "1"],
            ["FormalConjectures", "Arxiv", "0805.3777", "TensorRank"]
        ])
    );
    for name in ["Foo.«1", "Foo.«..»", "Foo.«/tmp»", "Foo.«Nat»", "Foo.1"] {
        r.imports = vec![lib(name)];
        assert!(
            matches!(
                r.kernel_input(&pool()),
                Err(RequestError::ModuleNameSyntax(_))
            ),
            "{name}"
        );
    }
}
