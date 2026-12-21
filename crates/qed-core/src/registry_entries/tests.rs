use super::*;

const ENV: &str = "v4.33.1-fc-9097e2f9";

fn h(c: char) -> String {
    c.to_string().repeat(64)
}

fn theorem(name: &str) -> Entry {
    Entry {
        environment: ENV.into(),
        kind: EntryKind::Theorem,
        levels: vec![],
        constants: vec![Constant {
            name: name.into(),
            kind: ConstantKind::Theorem,
            type_sha256: h('1'),
            value_sha256: Some(h('2')),
            statement_sha256: Some(h('3')),
        }],
        form: "qed.canonical-export/v1".into(),
        lines: format!("#THM {name}\n"),
        library: vec![
            LibraryRef {
                module: "Mathlib.Data.Nat.Prime.Defs".into(),
                name: "Nat.Prime".into(),
                closure_sha256: h('a'),
            },
            LibraryRef {
                module: "Init.Prelude".into(),
                name: "Nat".into(),
                closure_sha256: h('b'),
            },
        ],
        entries: vec![h('c'), h('d')],
        closure_sha256: h('4'),
        axioms: vec!["propext".into()],
        statement: false,
        copy: false,
    }
}

/// The key is pinned: a change to `qed.entry/v1` is a new schema, never a silent change of every
/// stored key.
#[test]
fn the_entry_key_is_stable() {
    let e = theorem("OMA.solution");
    assert_eq!(
        crate::canonical::to_vec(&e.key_json()).map(String::from_utf8),
        Ok(Ok(format!(
            r#"{{"axioms":["propext"],"closure_sha256":"{four}","constants":[{{"kind":"theorem","name":"OMA.solution","statement_sha256":"{three}","type_sha256":"{one}","value_sha256":"{two}"}}],"copy":false,"entries":["{c}","{d}"],"environment":"{ENV}","form":"qed.canonical-export/v1","kind":"theorem","levels":[],"library":[{{"closure_sha256":"{b}","module":"Init.Prelude","name":"Nat"}},{{"closure_sha256":"{a}","module":"Mathlib.Data.Nat.Prime.Defs","name":"Nat.Prime"}}],"lines_sha256":"{l}","schema":"qed.entry/v1","statement":false}}"#,
            c = h('c'),
            d = h('d'),
            a = h('a'),
            b = h('b'),
            one = h('1'),
            two = h('2'),
            three = h('3'),
            four = h('4'),
            l = crate::sha256_hex(b"#THM OMA.solution\n"),
        )))
    );
}

/// Every input of the key changes it; the order in which references are listed does not, and
/// neither do the fields an entry records beside its key.
type Change = Box<dyn Fn(&mut Entry)>;

#[test]
fn the_entry_key_covers_its_inputs() {
    let base = theorem("OMA.solution");
    let key = base.key();
    let changes: Vec<(&str, Change)> = vec![
        (
            "environment",
            Box::new(|e| e.environment = "v4.36.0-core".into()),
        ),
        (
            "kind",
            Box::new(|e| {
                e.kind = EntryKind::Definition;
                e.constants[0].kind = ConstantKind::Definition;
            }),
        ),
        ("levels", Box::new(|e| e.levels = vec!["u".into()])),
        (
            "name",
            Box::new(|e| e.constants[0].name = "OMA.disproof".into()),
        ),
        (
            "form",
            Box::new(|e| e.form = "qed.canonical-export/v2".into()),
        ),
        ("lines", Box::new(|e| e.lines.push('\n'))),
        (
            "library closure",
            Box::new(|e| e.library[0].closure_sha256 = h('e')),
        ),
        (
            "library module",
            Box::new(|e| e.library[0].module = "Other".into()),
        ),
        (
            "library name",
            Box::new(|e| {
                e.library.pop();
            }),
        ),
        ("entries", Box::new(|e| e.entries.push(h('f')))),
        // Boundary review, round 1, L4: everything stored beside the key is under it.
        ("closure", Box::new(|e| e.closure_sha256 = h('9'))),
        ("axioms", Box::new(|e| e.axioms.clear())),
        (
            "statement",
            Box::new(|e| {
                e.statement = true;
                e.axioms.push(SORRY_AXIOM.into());
            }),
        ),
        ("copy", Box::new(|e| e.copy = true)),
        ("type", Box::new(|e| e.constants[0].type_sha256 = h('8'))),
        ("value", Box::new(|e| e.constants[0].value_sha256 = None)),
        (
            "statement hash",
            Box::new(|e| e.constants[0].statement_sha256 = Some(h('7'))),
        ),
    ];
    for (what, change) in changes {
        let mut e = base.clone();
        change(&mut e);
        assert_ne!(e.key(), key, "{what}");
    }
    let mut e = base.clone();
    e.library.reverse();
    e.entries.reverse();
    e.entries.push(h('c'));
    e.axioms.push("propext".into());
    assert_eq!(e.key(), key);
}

#[test]
fn the_module_hash_covers_its_header_and_entries() {
    let imports = [
        Import::Library("Mathlib.Data.Nat.Prime.Defs".into()),
        Import::Registry(h('c')),
    ];
    let key = ModuleKey {
        environment: ENV,
        image_digest: "ghcr.io/stubbi/qed-env@sha256:e",
        lean_module: "Challenge.C42",
        imports: &imports,
        entries: vec![(h('1'), h('2'))],
    };
    assert_eq!(
        crate::canonical::to_vec(&key.json()).map(String::from_utf8),
        Ok(Ok(format!(
            r#"{{"entries":[{{"entry_sha256":"{one}","lines_sha256":"{two}"}}],"environment":"{ENV}","image":"ghcr.io/stubbi/qed-env@sha256:e","imports":[{{"library":"Mathlib.Data.Nat.Prime.Defs"}},{{"registry":"{c}"}}],"module":"Challenge.C42","schema":"qed.registry-module/v1"}}"#,
            one = h('1'),
            two = h('2'),
            c = h('c'),
        )))
    );
    let sha = key.sha256();
    let reordered = [imports[1].clone(), imports[0].clone()];
    for other in [
        ModuleKey {
            lean_module: "Challenge.C43",
            ..key.clone()
        },
        ModuleKey {
            imports: &reordered,
            ..key.clone()
        },
        ModuleKey {
            entries: vec![(h('1'), h('3'))],
            ..key.clone()
        },
        ModuleKey {
            environment: "v4.36.0-core",
            ..key.clone()
        },
        ModuleKey {
            image_digest: "ghcr.io/stubbi/qed-env@sha256:s",
            ..key.clone()
        },
    ] {
        assert_ne!(other.sha256(), sha);
    }
}

#[test]
fn an_entry_rests_only_on_the_standard_axioms() {
    let limits = Limits::INITIAL;
    assert_eq!(theorem("A").problem(&limits), None);
    let mut e = theorem("A");
    e.axioms.push("Lean.ofReduceBool".into());
    assert!(e.problem(&limits).unwrap().contains("Lean.ofReduceBool"));
    let mut e = theorem("A");
    e.axioms.push(SORRY_AXIOM.into());
    assert!(e.problem(&limits).unwrap().contains("sorryAx"));
    // A statement entry's value is sorry, and only a statement entry's.
    e.statement = true;
    assert_eq!(e.problem(&limits), None);
    let mut e = theorem("A");
    e.statement = true;
    assert!(e.problem(&limits).unwrap().contains("sorryAx"));
    let mut e = theorem("A");
    e.kind = EntryKind::Definition;
    e.constants[0].kind = ConstantKind::Definition;
    e.constants[0].statement_sha256 = None;
    e.statement = true;
    e.axioms.push(SORRY_AXIOM.into());
    assert!(e.problem(&limits).unwrap().contains("statement entry"));
}

#[test]
fn an_entry_names_constants_of_its_kind() {
    let limits = Limits::INITIAL;
    let mut e = theorem("A");
    e.constants[0].kind = ConstantKind::Recursor;
    assert!(e.problem(&limits).is_some());
    let mut e = theorem("A");
    e.constants[0].value_sha256 = None;
    assert!(e.problem(&limits).is_some());
    let mut e = theorem("A");
    e.library.push(e.library[0].clone());
    assert!(e.problem(&limits).unwrap().contains("named twice"));
    let mut e = theorem("A");
    e.entries.push("not a key".into());
    assert!(e.problem(&limits).is_some());
    let ind = Entry {
        kind: EntryKind::Inductive,
        constants: ["Foo", "Foo.mk", "Foo.rec"]
            .iter()
            .zip([
                ConstantKind::Inductive,
                ConstantKind::Constructor,
                ConstantKind::Recursor,
            ])
            .map(|(n, k)| Constant {
                name: (*n).into(),
                kind: k,
                type_sha256: h('1'),
                value_sha256: None,
                statement_sha256: None,
            })
            .collect(),
        ..theorem("Foo")
    };
    assert_eq!(ind.problem(&limits), None);
    let mut out_of_order = ind.clone();
    out_of_order.constants.swap(0, 1);
    assert!(out_of_order.problem(&limits).is_some());
}

/// Decision 1: the export and its closure together, each limit on its own.
#[test]
fn the_limits_hold_for_the_export_and_its_closure_together() {
    let l = Limits::INITIAL;
    let at = Sizes {
        bytes: 16 << 20,
        lines: 1_000_000,
        declarations: 20_000,
        modules: 256,
    };
    assert_eq!(l.check(at), Ok(()));
    for (over, limit) in [
        (
            Sizes {
                bytes: at.bytes + 1,
                ..at
            },
            Limit::Bytes,
        ),
        (
            Sizes {
                declarations: 20_001,
                ..at
            },
            Limit::Declarations,
        ),
        (Sizes { modules: 257, ..at }, Limit::Modules),
    ] {
        let e = l.check(over).unwrap_err();
        assert_eq!(e.limit, limit);
        assert_eq!(e.sizes, over);
    }
    let e = l
        .check(Sizes {
            bytes: 17_000_000,
            ..at
        })
        .unwrap_err();
    assert!(e.to_string().contains("17000000 bytes"), "{e}");
    assert_eq!(OverLimit::CODE, "closure_too_large");
    // Sums never wrap.
    assert_eq!(
        Sizes {
            bytes: u64::MAX,
            ..at
        }
        .plus(at)
        .bytes,
        u64::MAX
    );
}

#[test]
fn the_path_is_off_until_the_setting_names_an_environment() {
    assert!(!ExportChecks::off().names(ENV));
    assert!(!ExportChecks::parse("").unwrap().names(ENV));
    let on = ExportChecks::parse(" v4.33.1-fc-9097e2f9 , v4.36.0-core").unwrap();
    assert!(on.names(ENV) && on.names("v4.36.0-core"));
    assert!(!on.names("v4.33.1-core"));
    assert!(ExportChecks::parse("v4.33.1;rm -rf").is_err());
}

#[test]
fn a_namespace_belongs_to_the_account_it_starts_with() {
    assert_eq!(namespace_account("lefttosolve/pr-5812"), Ok("lefttosolve"));
    assert_eq!(namespace_account("alice/a/b.c_d"), Ok("alice"));
    for bad in [
        "lefttosolve",
        "lefttosolve/",
        "/pr",
        "Left/pr",
        "a/pr",
        "alice//x",
        "alice/../x",
        "alice/x y",
        "-alice/x",
    ] {
        assert!(namespace_account(bad).is_err(), "{bad}");
    }
    assert!(namespace_account(&format!("alice/{}", "x".repeat(250))).is_err());
}

#[test]
fn a_public_request_sees_only_public_records() {
    let o = Uuid::new_v4();
    assert_eq!(Scope::of("public", o), Scope::Public);
    assert_eq!(Scope::of("private", o), Scope::Owner(o));
    assert_eq!(Scope::Public.owner(), None);
}

/// Boundary review, round 1, L5. A private name's module part is the submission's module, and
/// the display name drops the private prefix as the printer does.
#[test]
fn a_private_name_belongs_to_its_own_module() {
    assert_eq!(private_name_problem("Nat.foo", "Sol"), None);
    assert_eq!(private_name_problem("_private.Sol.0.Nat.foo", "Sol"), None);
    assert_eq!(private_name_problem("_private.A.B.0.foo", "A.B"), None);
    let other = private_name_problem("_private.Mathlib.X.0.Nat.Prime", "Sol").unwrap();
    assert!(other.contains("Mathlib.X"), "{other}");
    for malformed in [
        "_private.Sol",
        "_private.Sol.0",
        "_private.0.foo",
        "_private.Sol.foo",
    ] {
        assert!(
            private_name_problem(malformed, "Sol").is_some(),
            "{malformed}"
        );
    }
    assert_eq!(display_name("_private.Sol.0.Nat.foo"), "Nat.foo");
    assert_eq!(display_name("_private.A.B.0.foo"), "foo");
    assert_eq!(display_name("Nat.foo"), "Nat.foo");
}

/// Boundary review, round 1, M3: what the registry records of a run comes from its sealed
/// attestation, and a run whose counted kernels do not all name one module gives none.
#[test]
fn run_facts_come_from_the_sealed_attestation() {
    use crate::run::{StepKind, StepVerdict};
    let mut a = crate::attestation::tests::sample();
    a.environment
        .images
        .insert("environment".into(), "img@sha256:e".into());
    a.environment.verifier_sha256 = h('9');
    let template = a.steps[0].clone();
    let kernel = |name: &str, module: &str, verdict| {
        let mut s = template.clone();
        s.name = format!("kernel:{name}");
        s.kind = StepKind::Kernel;
        s.verdict = verdict;
        for (k, v) in [
            ("registry_module_sha256", module.to_string()),
            ("binary_sha256", crate::sha256_hex(name.as_bytes())),
            (
                "kernel_build_sha256",
                crate::sha256_hex(format!("b{name}").as_bytes()),
            ),
            ("parser", format!("{name}@1:src/export.rs")),
        ] {
            s.outputs.insert(k.into(), v.into());
        }
        s
    };
    a.steps = vec![
        kernel("lc", &h('f'), StepVerdict::Ok),
        kernel("l4l", &h('f'), StepVerdict::Rejected),
    ];
    let f = RunFacts::of(&a).unwrap();
    assert_eq!(f.module_sha256, h('f'));
    assert_eq!(f.image_digest, "img@sha256:e");
    assert_eq!(
        f.kernels
            .iter()
            .map(|k| (k.kernel.as_str(), k.accepted))
            .collect::<Vec<_>>(),
        [("lc", true), ("l4l", false)]
    );
    let mut other = a.clone();
    other.steps[1] = kernel("l4l", &h('e'), StepVerdict::Ok);
    assert!(RunFacts::of(&other).unwrap_err().contains("another"));
    let mut fault = a.clone();
    fault.steps[1].verdict = StepVerdict::Fault;
    assert!(RunFacts::of(&fault).is_err());
    let mut none = a.clone();
    none.steps.clear();
    assert!(RunFacts::of(&none).is_err());
    // Boundary review, round 2: two counted steps of one kernel are no result.
    let mut twice = a.clone();
    twice.steps[1] = kernel("lc", &h('f'), StepVerdict::Ok);
    assert!(RunFacts::of(&twice).is_err());
    let mut no_build = a.clone();
    no_build.steps[0].outputs.remove("kernel_build_sha256");
    assert!(RunFacts::of(&no_build).is_err());
    // A kernel recorded for the reader only is no counted kernel.
    let mut advisory = a.clone();
    advisory.steps[1].counts = false;
    assert_eq!(RunFacts::of(&advisory).unwrap().kernels.len(), 1);
}

#[test]
fn only_library_names_allow_canonical_quoted_components() {
    for name in [
        "FormalConjectures.ErdosProblems.«1»",
        "FormalConjectures.Arxiv.«0805.3777».TensorRank",
        "FC.«a-b»",
    ] {
        assert!(is_library_module(name));
        assert!(!is_lean_module(name));
    }
    for name in [
        "X.«..»",
        "X.«quoted»",
        "X.«a/b»",
        "X.«3",
        "X.«4».",
        "X.«1».««2»»",
    ] {
        assert!(!is_library_module(name));
    }
}
