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
        image_digest: pool().image_digest,
        imports,
        entries,
    };
    m.hash = registry_module_sha256(&m);
    m
}

fn lib(name: &str) -> Import {
    Import::Library(name.into())
}

fn reg(m: &RegistryModule) -> Import {
    Import::Registry(m.hash.clone())
}

/// A submission that imports `Mathlib.Data.Nat` and registry module `Lt.B`, which imports
/// registry module `Lt.A` and `Init`.
fn request() -> KernelRequest {
    let a = module(
        "Lt.A",
        vec![lib("Init")],
        vec![
            entry("A.x", &["{\"a\":1}"], false),
            entry("A.t", &["{\"t\":1}"], true),
        ],
    );
    let b = module(
        "Lt.B",
        vec![reg(&a), lib("Init")],
        vec![entry("B.y", &["{\"b\":1}"], false)],
    );
    KernelRequest {
        schema: REQUEST_SCHEMA.into(),
        environment: pool().environment,
        library: Library {
            image_digest: pool().image_digest,
            name_table_sha256: pool().name_table_sha256,
        },
        submission: Submission {
            module: "Lt.S".into(),
            entries: vec![
                entry("S.d", &["{\"s\":1}", "{\"s\":2}"], false),
                entry("S.t", &["{\"s\":3}"], false),
            ],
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
        "{\"format\":\"qed.kernel-input/v1\",\"imports\":[[\"Mathlib\",\"Data\",\"Nat\"],[\"Init\"]],\"units\":5}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":1}\n{\"a\":1}\n\
         {\"copies\":[0],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":1}\n{\"t\":1}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"entries\",\"lines\":1}\n{\"b\":1}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"submission\",\"lines\":2}\n{\"s\":1}\n{\"s\":2}\n\
         {\"copies\":[],\"form\":\"qed.canonical-export/v1\",\"kind\":\"submission\",\"lines\":1}\n{\"s\":3}\n"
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
fn the_outcome_names_the_registry_module_the_checked_units_make() {
    let r = request();
    let input = r.kernel_input(&pool()).unwrap();
    // Each entry's lines hash as the registry's stored string does.
    assert_eq!(
        input.entry_lines_sha256,
        vec![
            qed_core::sha256_hex(b"{\"s\":1}\n{\"s\":2}\n"),
            qed_core::sha256_hex(b"{\"s\":3}\n"),
        ]
    );
    assert_eq!(
        input.export_sha256,
        qed_core::sha256_hex(b"{\"s\":1}\n{\"s\":2}\n{\"s\":3}\n")
    );
    // The module the run gives the registry, imported later, hashes as the one checked.
    let given = module(
        &r.submission.module,
        r.imports.clone(),
        r.submission.entries.clone(),
    );
    assert_eq!(input.registry_module_sha256, given.hash);
    // Other lines for one entry, or another order, make another module.
    let mut other = request();
    other.submission.entries[1] = entry("S.t", &["{\"s\":4}"], false);
    assert_ne!(
        other.kernel_input(&pool()).unwrap().registry_module_sha256,
        input.registry_module_sha256
    );
    let mut swapped = request();
    swapped.submission.entries.reverse();
    assert_ne!(
        swapped
            .kernel_input(&pool())
            .unwrap()
            .registry_module_sha256,
        input.registry_module_sha256
    );
}

#[test]
fn a_long_chain_of_registry_modules_is_walked_without_recursion() {
    // Each module imports the one before it. A recursive walk of 30,000 takes more stack than a
    // test thread has.
    let mut modules: Vec<RegistryModule> = Vec::new();
    for i in 0..30_000 {
        let imports = match modules.last() {
            Some(m) => vec![reg(m)],
            None => vec![lib("Init")],
        };
        modules.push(module(&format!("Lt.M{i}"), imports, vec![]));
    }
    let mut r = request();
    r.imports = vec![reg(modules.last().unwrap())];
    r.registry_modules = modules;
    let input = r.kernel_input(&pool()).unwrap();
    assert_eq!(input.registry_modules.len(), 30_000);
    assert_eq!(input.library_imports, vec!["Init"]);
}

#[test]
fn the_exit_codes_of_export_check_are_one_for_each_verdict_and_none_a_process_ends_with_otherwise()
{
    let verdicts = [
        Verdict::Accepted,
        Verdict::Rejected,
        Verdict::Malformed,
        Verdict::KernelTimeLimit,
        Verdict::Crashed,
        Verdict::Refused,
    ];
    let mut codes: Vec<i32> = verdicts.iter().map(|v| v.exit_code()).collect();
    codes.extend([exit::OFF, exit::ERROR]);
    let mut distinct = codes.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), codes.len(), "{codes:?}");
    assert_eq!(Verdict::Accepted.exit_code(), 0);
    assert_eq!(Verdict::Rejected.exit_code(), EXIT_REJECTED);
    // 1: an anyhow error or an uncaught Lean exception; 2: clap; 64: the old error code; 101: a
    // Rust panic; 128 and over: a signal.
    for c in &codes[1..] {
        assert!(![1, 2, 64, 101].contains(c) && *c < 128, "{c}");
    }
    assert_eq!(EXIT_REJECTED, 40);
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
    m.hash = registry_module_sha256(m);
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
    let e = refusal(|r| r.submission.entries[0].lines[1] = "{\"s\":3}".into());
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
    // A module checked with another library image is under another hash.
    let e = refusal(|r| r.registry_modules[1].image_digest = "sha256:other".into());
    assert!(matches!(e, RequestError::ModuleHash { .. }), "{e}");
}

#[test]
fn a_slot_refuses_a_registry_module_whose_imports_differ_from_its_hash() {
    let e = refusal(|r| {
        r.registry_modules[0].imports.pop();
    });
    assert!(matches!(e, RequestError::ModuleHash { .. }), "{e}");
}

#[test]
fn a_slot_refuses_a_registry_module_of_another_environment() {
    let e = refusal(|r| {
        r.registry_modules[1].environment = "v4.33.1-core".into();
        rehash(&mut r.registry_modules[1]);
    });
    assert!(matches!(e, RequestError::ModuleEnvironment { .. }), "{e}");
    // Re-hashed under another name, the header's import of the old hash finds nothing.
    let e = refusal(|r| {
        r.registry_modules[1].module = "Lt.Other".into();
        rehash(&mut r.registry_modules[1]);
    });
    assert!(matches!(e, RequestError::MissingModule { .. }), "{e}");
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
    fn set(r: &mut KernelRequest, ls: Vec<String>) {
        let e = &mut r.submission.entries[0];
        e.lines = ls;
        e.lines_sha256 = lines_sha256(&e.lines);
    }
    let e = refusal(|r| set(r, vec!["x".repeat(MAX_LINE_BYTES + 1)]));
    assert!(matches!(e, RequestError::LineTooLong { .. }), "{e}");
    let e = refusal(|r| set(r, vec!["{}\n{}".into()]));
    assert!(matches!(e, RequestError::LineBreak { .. }), "{e}");
    let e = refusal(|r| set(r, vec!["y".repeat(MAX_LINE_BYTES - 1); 17]));
    assert!(matches!(e, RequestError::ExportTooLarge(_)), "{e}");
    let e = refusal(|r| set(r, vec![]));
    assert!(matches!(e, RequestError::EmptyEntry(_)), "{e}");
    let e = refusal(|r| r.submission.entries.clear());
    assert_eq!(e, RequestError::EmptySubmission);
    let e = refusal(|r| r.submission.entries[1].form = "qed.canonical-export/v2".into());
    assert!(matches!(e, RequestError::Form { .. }), "{e}");
    let e = refusal(|r| r.imports[0] = lib("Mathlib..Nat"));
    assert!(matches!(e, RequestError::ModuleNameSyntax(_)), "{e}");
    let e = refusal(|r| r.imports[0] = lib("Mathlib.«Nat»"));
    assert!(matches!(e, RequestError::ModuleNameSyntax(_)), "{e}");
    let e = refusal(|r| r.submission.module = "Lt..S".into());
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

#[cfg(target_os = "linux")]
mod process {
    use super::*;

    fn envs(dir: &std::path::Path) -> Vec<(String, String)> {
        vec![
            ("QED_TEST_DIR".to_string(), dir.display().to_string()),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ]
    }

    fn run(script: &str, mode: SlotMode, limits: Limits) -> (Outcome, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let k = fake_kernel(dir.path(), script);
        let input = request().kernel_input(&pool()).unwrap();
        let prepared = prepare(&k, &mode, &envs(dir.path()), 60).unwrap();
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
            o.export_sha256.as_deref(),
            Some(input.export_sha256.as_str())
        );
        assert_eq!(o.entry_lines_sha256, input.entry_lines_sha256);
        assert_eq!(
            o.registry_module_sha256.as_deref(),
            Some(input.registry_module_sha256.as_str())
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("args")).unwrap(),
            "--pool Mathlib\n"
        );
        let report = "echo 'qed-fake-export found a problem in unit 2:' >&2;";
        for (code, reports, verdict) in [
            (40, true, Verdict::Rejected),
            // Exit 40 without the kernel's report, and Lean's exit 1 for an exception nothing
            // caught even after a report, are faults.
            (40, false, Verdict::Crashed),
            (1, true, Verdict::Crashed),
            (1, false, Verdict::Crashed),
            (41, false, Verdict::Malformed),
            (43, false, Verdict::Crashed),
            (2, false, Verdict::Crashed),
        ] {
            let (o, _d) = run(
                &format!(
                    "echo ready; cat > /dev/null; {} exit {code}\n",
                    if reports { report } else { "" }
                ),
                SlotMode::Cold,
                Limits::default(),
            );
            assert_eq!(o.verdict, verdict, "exit {code}, report {reports}: {o:?}");
        }
    }

    #[test]
    fn exit_0_after_the_input_could_not_be_written_is_no_acceptance() {
        // The kernel closes its standard input before `ready`, so the input cannot be written.
        let (o, _d) = run(
            "exec 0<&-; echo ready; sleep 1; echo 'checked 3 declarations'; exit 0\n",
            SlotMode::Cold,
            Limits::default(),
        );
        assert_eq!(o.verdict, Verdict::Crashed, "{o:?}");
        assert!(o.message.contains("could not write the input"), "{o:?}");
    }

    #[test]
    fn a_kernel_killed_below_its_cpu_limit_crashed() {
        let (o, _d) = run(
            "echo ready; cat > /dev/null; kill -9 $$\n",
            SlotMode::Cold,
            Limits::default(),
        );
        assert_eq!(o.verdict, Verdict::Crashed, "{o:?}");
        assert_eq!(o.signal, Some(libc::SIGKILL));
        assert!(o.code.is_none(), "{o:?}");
    }

    #[test]
    fn the_kernel_gets_only_its_own_environment() {
        let (o, dir) = run(
            "echo ready; cat > /dev/null; env > \"$QED_TEST_DIR/env\"; exit 0\n",
            SlotMode::Cold,
            Limits::default(),
        );
        assert_eq!(o.verdict, Verdict::Accepted, "{o:?}");
        let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
        let lines: Vec<&str> = env.lines().collect();
        assert!(lines.contains(&"LEAN_ABORT_ON_PANIC=1"), "{env}");
        // cargo gives the test process HOME and CARGO_*; the kernel gets none of them.
        assert!(
            !lines
                .iter()
                .any(|l| l.starts_with("HOME=") || l.starts_with("CARGO")),
            "{env}"
        );
    }

    #[test]
    fn the_wall_limit_kills_what_the_kernel_started() {
        // A process the kernel started holds its output open; only a kill of the whole group
        // ends the check before that process does.
        let limits = Limits {
            cpu_seconds: 30,
            wall_seconds: 1,
        };
        let started = Instant::now();
        let (o, _d) = run(
            "echo ready; cat > /dev/null; sleep 30 & sleep 30\n",
            SlotMode::Cold,
            limits,
        );
        assert_eq!(o.code.as_deref(), Some("kernel_wall_limit"), "{o:?}");
        assert!(started.elapsed() < Duration::from_secs(15), "{o:?}");
    }

    #[test]
    fn a_kernel_that_is_not_ready_in_time_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let k = fake_kernel(dir.path(), "sleep 30 & sleep 30; echo ready\n");
        let started = Instant::now();
        let e = prepare(&k, &SlotMode::Cold, &envs(dir.path()), 1)
            .err()
            .expect("not ready in time");
        assert!(e.to_string().contains("no ready within 4 s"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(15));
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
