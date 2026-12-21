use super::super::tests::{environment, request_in};
use super::*;
use qed_core::export_check::{Import, Stored};
use qed_core::library_basis::GIVEN;
use qed_verify::delta::InMemoryRegistry;
use qed_verify::{export::Limits, name_table};
use std::fs;

const GIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn mounted() -> EnvironmentRecord {
    let mut env = environment();
    env.lean_githash = GIT.into();
    env.images.insert(
        LIBRARY_ROLE.into(),
        format!("ghcr.io/stubbi/qed-env@sha256:{}", GIVEN[0].image_sha256),
    );
    env
}

#[test]
fn the_operator_pins_one_table_to_one_approved_mounted_image() {
    let mut env = mounted();
    let id = env.id.clone();
    let image = env.images[LIBRARY_ROLE].clone();
    assert!(Approved.given(&id, &image));
    assert!(!Approved.given("other", &image));
    assert!(!Approved.given(&id, &format!("{image}0")));
    let envs = BTreeMap::from([(id.clone(), env.clone())]);
    let digest = GIVEN[0].image_sha256;
    let sha = "ab".repeat(32);
    let pin = format!("{id}:{digest}:{sha}");
    let pins = tables(&pin, &envs).unwrap();
    assert_eq!(pins[&id].path, Path::new(TABLES).join(format!("{id}.bin")));
    assert_eq!(pins[&id].image, image);
    assert_eq!(pins[&id].sha256, sha);
    for bad in [
        String::new(),
        format!("{pin},{pin}"),
        format!("{pin},"),
        format!("{pin}:extra"),
        format!("../{pin}"),
        format!("{id}:{sha}:{sha}"),
        format!("{id}:{digest}:AA"),
        format!("{id}:{digest}:{}", sha.to_uppercase()),
        format!("{id}:{digest}:{}", "g".repeat(64)),
    ] {
        assert!(tables(&bad, &envs).is_err(), "{bad}");
    }
    env.images
        .insert(LIBRARY_ROLE.into(), format!("other@sha256:{sha}"));
    assert!(tables(&pin, &BTreeMap::from([(id, env)])).is_err());
}

#[test]
fn check_every_served_table_before_claiming_any_job() {
    use qed_core::export_check::Serving;
    let dir = tempfile::tempdir().unwrap();
    let env = mounted();
    let id = env.id.clone();
    let serving = Serving::only([id.clone()]);
    let mut pins = BTreeMap::new();
    assert!(check_mounts(&pins, &Serving::default()).is_ok());
    assert!(check_mounts(&pins, &serving).is_err());
    let path = dir.path().join("mounted.bin");
    pins.insert(
        id.clone(),
        Table {
            path: path.clone(),
            sha256: qed_core::sha256_hex(b"expected"),
            image: env.images[LIBRARY_ROLE].clone(),
            version: "4.33.1".into(),
            githash: GIT.into(),
        },
    );
    assert!(check_mounts(&pins, &serving).is_err());
    fs::write(&path, b"wrong").unwrap();
    assert!(check_mounts(&pins, &serving).is_err());
    fs::write(&path, b"expected").unwrap();
    assert!(check_mounts(&pins, &serving).is_ok());
    assert!(check_mounts(&pins, &Serving::only([id, "v4.36.0-core".into()])).is_err());
}

/// A tiny real name table and delta. The reader compares the statement. Only the counted
/// kernels would decide whether the proof term type-checks.
fn sample(dir: &Path) -> (Table, Request, PathBuf) {
    let env = mounted();
    let image = env.images[LIBRARY_ROLE].clone();
    let module = |name: &str, imports: &str, theorems: &str| {
        format!(
            r#"{{"meta":{{"exporter":{{"name":"qed-export","version":"qed.delta-export/v1"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"{GIT}","version":"4.33.1"}},"qed":{{"delta":"qed.delta-export/v1","imports":{imports},"module":["{name}"]}}}}}}
{{"ie":0,"sort":0}}
{{"in":1,"str":{{"pre":0,"str":"{theorems}"}}}}
{{"thm":{{"all":[1],"levelParams":[],"name":1,"type":0,"value":0}}}}
"#
        )
    };
    let path = dir.join("table.bin");
    let built = name_table::build(
        module("Lib", "[]", "conjecture").as_bytes(),
        &image,
        &env.id,
        Limits::default(),
        fs::File::create(&path).unwrap(),
    )
    .unwrap();
    let table = Table {
        path,
        sha256: built.sha256,
        image,
        version: "4.33.1".into(),
        githash: GIT.into(),
    };
    let export = dir.join("submitted.export");
    let text = module("Submission", r#"[["Lib"]]"#, "solution");
    fs::write(&export, &text).unwrap();
    let mut req = request_in(&env.id);
    req.export = Stored {
        sha256: qed_core::sha256_hex(text.as_bytes()),
        bytes: text.len() as u64,
    };
    req.subject = Subject::Pair {
        target: Target::Library {
            name: "conjecture".into(),
        },
        expected: vec!["solution".into()],
        style: "statement".into(),
    };
    (table, req, export)
}

fn read(ask: &DeltaRequest) -> Reading {
    name_table::check_sha256(&ask.table, &ask.name_table_sha256).unwrap();
    match delta::read(ask, &InMemoryRegistry::default()) {
        Outcome::Read(r) => *r,
        other => panic!("unexpected outcome {other:?}"),
    }
}

#[test]
fn a_direct_pair_and_a_module_cover_only_the_canonical_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let (table, mut req, export) = sample(dir.path());
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    assert!(
        ask.registry_imports.is_empty() && ask.registry.is_empty() && ask.statements.is_empty()
    );
    assert!(ask.target.as_ref().unwrap().allow_disproof);
    let r = read(&ask);
    let hash = r.entries[0].entry_sha256.clone();
    let answer = checked(
        &req,
        ask,
        r,
        steps::now(),
        Usage {
            cpu_ms: 12,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(answer.step.verdict, StepVerdict::Ok);
    assert_eq!(answer.step.cpu_ms, 12);
    assert!(answer.step.counts);
    assert_eq!(answer.name_table_sha256, table.sha256);
    assert_eq!(answer.image, table.image);
    assert_eq!(answer.library_modules, ["Lib"]);
    assert_eq!(answer.claim.theorem.as_deref(), Some("solution"));
    assert_eq!(answer.claim.polarity.as_deref(), Some("proof"));
    assert_eq!(answer.declarations[0].entry_sha256, hash);
    assert_eq!(answer.digest.count, 1);
    assert!(is_sha256(&answer.digest.sha256));

    if let Subject::Pair { expected, .. } = &mut req.subject {
        *expected = vec!["other".into()];
    }
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let r = read(&ask);
    let rejection = checked(&req, ask, r, steps::now(), Usage::default()).unwrap();
    assert_eq!(rejection.step.verdict, StepVerdict::Rejected);
    assert!(!rejection.step.reason.is_empty());
    assert!(rejection.claim.polarity.is_none());

    req.subject = Subject::Module;
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let r = read(&ask);
    let module = checked(&req, ask, r, steps::now(), Usage::default()).unwrap();
    assert_eq!(module.claim, ReadClaim::default());
    assert_eq!(module.digest, answer.digest);
}

#[test]
fn no_registry_or_statement_entry_inputs_reach_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let (table, mut req, export) = sample(dir.path());
    let refused = |r: &Request| {
        assert!(matches!(
            request(r, &table, &export, dir.path()),
            Err(ReadError::Refused { .. })
        ))
    };
    req.imports.push(Import {
        module: "M".into(),
        hash: "00".repeat(32),
    });
    refused(&req);
    req.imports.clear();
    if let Subject::Pair { style, .. } = &mut req.subject {
        *style = "same_name".into();
    }
    refused(&req);
    req.subject = Subject::Pair {
        target: Target::Statement {
            entry_sha256: "11".repeat(32),
        },
        expected: vec!["solution".into()],
        style: "statement".into(),
    };
    refused(&req);
    req.subject = Subject::Challenge {
        statements: vec!["solution".into()],
    };
    refused(&req);
}

#[test]
fn an_unresolved_library_target_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (table, mut req, export) = sample(dir.path());
    if let Subject::Pair {
        target: Target::Library { name },
        ..
    } = &mut req.subject
    {
        *name = "absent".into();
    }
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let reading = read(&ask);
    assert!(
        matches!(checked(&req,ask,reading,steps::now(),Usage::default()),
        Err(ReadError::Refused { code,.. }) if code == "target_unknown")
    );
}

#[test]
fn diagnostics_fit_postgres_text_even_with_hostile_export_fields() {
    let msg = diagnostic(&format!("a\0b\n{}", "∎".repeat(8192)));
    assert!(msg.starts_with("a b ") && msg.len() <= 8192);
}

#[test]
fn changed_reply_links_or_canonical_bytes_cannot_be_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let (table, req, export) = sample(dir.path());
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let reading = read(&ask);
    let fails = |change: fn(&mut Reading)| {
        let mut r = reading.clone();
        change(&mut r);
        assert!(matches!(
            checked(&req, ask.clone(), r, steps::now(), Usage::default()),
            Err(ReadError::Fault(_))
        ));
    };
    fails(|r| r.module = "Other".into());
    fails(|r| r.export_sha256 = "11".repeat(32));
    fails(|r| r.export_bytes += 1);
    fails(|r| r.name_table_sha256 = "22".repeat(32));
    fails(|r| r.registry_modules.push("M".into()));
    fails(|r| r.target_sha256 = None);
    fails(|r| r.pin.as_mut().unwrap().declaration = Some("other".into()));
    fails(|r| r.pin = None);
    fails(|r| r.declarations[0].entry = Some(1));
    fails(|r| r.declarations[0].statement_entry = true);
    fails(|r| r.entries[0].names.clear());
    fails(|r| r.canonical.declarations += 1);
    fs::write(
        ask.canonical_out.as_ref().unwrap(),
        vec![b'x'; reading.canonical.bytes as usize],
    )
    .unwrap();
    fails(|_| {});
}

#[tokio::test]
async fn no_child_or_missing_or_changed_table_gives_no_reading() {
    let dir = tempfile::tempdir().unwrap();
    let (table, req, export) = sample(dir.path());
    let path = table.path.clone();
    let mut reader = Mounted {
        resolver: None,
        analyzer: Arc::new(Analyzer::in_process()),
        tables: BTreeMap::new(),
    };
    assert!(matches!(
        reader.read(&req, &export, dir.path()).await,
        Err(ReadError::Fault(_))
    ));
    reader.tables.insert(req.environment.clone(), table);
    let fault = |r: Result<Read, ReadError>| match r {
        Err(ReadError::Fault(message)) => message,
        other => panic!("{other:?}"),
    };
    assert!(
        fault(reader.read(&req, &export, dir.path()).await).contains("only in an analysis child")
    );
    reader.analyzer = Arc::new(Analyzer::child("/nonexistent".into(), 1 << 30, 1));
    fs::write(&path, b"wrong").unwrap();
    assert!(fault(reader.read(&req, &export, dir.path()).await).contains("SHA-256"));
    fs::remove_file(&path).unwrap();
    assert!(fault(reader.read(&req, &export, dir.path()).await).contains("table.bin"));
}

#[test]
fn private_entries_match_the_reading_and_reject_substitutions() {
    let dir = tempfile::tempdir().unwrap();
    let (table, req, export) = sample(dir.path());
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let r = read(&ask);
    let path = ask.entries_out.as_ref().unwrap();
    let rows = fs::read_to_string(path).unwrap();
    let verified = super::super::entries::verified(&ask, &r).unwrap();
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].key(), r.entries[0].entry_sha256);
    for changed in [
        String::new(),
        rows.repeat(2),
        rows.replace("solution", "elsewhere"),
    ] {
        fs::write(path, changed).unwrap();
        assert!(super::super::entries::verified(&ask, &r).is_err());
    }
}

#[test]
fn challenge_requires_fresh_unique_named_statements_and_matching_entry_flags() {
    let dir = tempfile::tempdir().unwrap();
    let (table, mut req, export) = sample(dir.path());
    req.subject = Subject::Challenge {
        statements: vec!["solution".into()],
    };
    req.fresh = true;
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    assert_eq!(ask.statements, ["solution"]);
    for names in [vec![], vec![""], vec!["solution", "solution"]] {
        req.subject = Subject::Challenge {
            statements: names.into_iter().map(String::from).collect(),
        };
        assert!(request(&req, &table, &export, dir.path()).is_err());
    }
    req.subject = Subject::Module;
    let ask = request(&req, &table, &export, dir.path()).unwrap();
    let mut r = read(&ask);
    assert!(listed(&r, &["solution".into()]).is_err());
    r.declarations[0].statement_entry = true;
    assert!(super::super::entries::verified(&ask, &r).is_err());
}
