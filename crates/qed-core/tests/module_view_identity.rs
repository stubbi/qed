use qed_core::{
    log::{Entry, LogSigner},
    package::{
        CheckEvidenceLocator, CheckIdentity, CheckProfile, CheckRole, EffectiveArg, ImportOrigin,
        ImportPart, MODULE_KEY_SCHEMA, ModuleIdentity, ModuleImport, ModulePart, ModuleRecord,
        ModuleViewIdentity, PartKind,
    },
};

fn sha(c: char) -> String {
    c.to_string().repeat(64)
}

fn imported(module: &str, c: char) -> ModuleImport {
    ModuleImport {
        module: module.into(),
        origin: ImportOrigin::Toolchain,
        mode: "plain".into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: sha(c),
        }],
    }
}

fn record() -> ModuleRecord {
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: "A".into(),
        source_sha256: sha('1'),
        toolchain_manifest_sha256: sha('2'),
        closure_sha256: sha('3'),
    };
    ModuleRecord {
        key: identity.key().unwrap(),
        identity,
        parts: vec![ModulePart {
            kind: PartKind::Olean,
            path: ".lake/build/lib/lean/A.olean".into(),
            sha256: sha('4'),
        }],
        imports: vec![imported("Init", '5'), imported("Lean", '6')],
    }
}

fn view(record: &ModuleRecord) -> ModuleViewIdentity {
    ModuleViewIdentity::from_record(record, &[PartKind::Olean]).unwrap()
}

fn profile() -> CheckProfile {
    CheckProfile {
        role: CheckRole::CountedKernel {
            name: "lean4lean".into(),
        },
        checker_binary_sha256: sha('7'),
        replay_mode: "module".into(),
        qualification_sha256: sha('8'),
        coverage_sha256: sha('9'),
        effective_argv: vec![
            EffectiveArg::ManifestPath {
                manifest_sha256: sha('2'),
                path: "bin/checker".into(),
            },
            EffectiveArg::Literal { value: "A".into() },
        ],
    }
}

fn check() -> CheckIdentity {
    CheckIdentity::new(view(&record()), profile()).unwrap()
}

#[test]
fn same_compiled_view_identity_does_not_depend_on_source_key() {
    let first = record();
    let mut rebuilt = first.clone();
    rebuilt.identity.source_sha256 = sha('a');
    rebuilt.key = rebuilt.identity.key().unwrap();
    assert_ne!(first.key, rebuilt.key);
    assert_eq!(
        view(&first).digest().unwrap(),
        view(&rebuilt).digest().unwrap()
    );
}

#[test]
fn view_identity_changes_with_bytes_order_modes_and_complete_measured_view() {
    let baseline = view(&record()).digest().unwrap();
    let changes: [fn(&mut ModuleRecord); 7] = [
        |r| r.parts[0].sha256 = sha('a'),
        |r| r.imports.swap(0, 1),
        |r| r.imports[0].mode = "private".into(),
        |r| r.imports[0].parts[0].sha256 = sha('a'),
        |r| {
            r.imports[0].origin = ImportOrigin::Package {
                manifest_sha256: sha('b'),
            }
        },
        |r| r.identity.closure_sha256 = sha('a'),
        |r| r.identity.toolchain_manifest_sha256 = sha('a'),
    ];
    for change in changes {
        let mut changed = record();
        change(&mut changed);
        changed.key = changed.identity.key().unwrap();
        assert_ne!(view(&changed).digest().unwrap(), baseline);
        assert_ne!(
            CheckIdentity::new(view(&changed), profile())
                .unwrap()
                .digest()
                .unwrap(),
            check().digest().unwrap(),
        );
    }
}

#[test]
fn selected_part_identity_requires_exact_available_distinct_parts() {
    let mut r = record();
    assert!(ModuleViewIdentity::from_record(&r, &[]).is_err());
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::Olean, PartKind::Olean]).is_err());
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::OleanPrivate]).is_err());
    r.parts.extend(
        [
            (PartKind::OleanServer, ".olean.server"),
            (PartKind::OleanPrivate, ".olean.private"),
            (PartKind::IrSig, ".ir.sig"),
            (PartKind::Ir, ".ir"),
        ]
        .map(|(kind, suffix)| ModulePart {
            kind,
            path: format!(".lake/build/lib/lean/A{suffix}"),
            sha256: sha('a'),
        }),
    );
    let all = [
        PartKind::Olean,
        PartKind::OleanServer,
        PartKind::OleanPrivate,
        PartKind::IrSig,
        PartKind::Ir,
    ];
    let ordinary = view(&r).digest().unwrap();
    let private = ModuleViewIdentity::from_record(&r, &[PartKind::Olean, PartKind::OleanPrivate])
        .unwrap()
        .digest()
        .unwrap();
    let complete = ModuleViewIdentity::from_record(&r, &all)
        .unwrap()
        .digest()
        .unwrap();
    assert_ne!(ordinary, private);
    assert_ne!(private, complete);
    assert!(
        ModuleViewIdentity::from_record(&r, &[PartKind::OleanPrivate, PartKind::Olean]).is_err()
    );
    r.parts[1].sha256 = "not-a-digest".into();
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::Olean]).is_err());
}

#[test]
fn checker_identity_binds_role_binary_mode_qualification_coverage_and_argument_order() {
    let key = check().digest().unwrap();
    let changes: [fn(&mut CheckProfile); 9] = [
        |p| p.role = CheckRole::ModuleCheck,
        |p| {
            p.role = CheckRole::CountedKernel {
                name: "lean".into(),
            }
        },
        |p| p.checker_binary_sha256 = sha('a'),
        |p| p.replay_mode = "fresh".into(),
        |p| p.qualification_sha256 = sha('a'),
        |p| p.coverage_sha256 = sha('a'),
        |p| p.effective_argv.reverse(),
        |p| {
            p.effective_argv[1] = EffectiveArg::Literal {
                value: "--fresh".into(),
            }
        },
        |p| {
            p.effective_argv[0] = EffectiveArg::ManifestPath {
                manifest_sha256: sha('a'),
                path: "bin/checker".into(),
            }
        },
    ];
    for change in changes {
        let mut p = profile();
        change(&mut p);
        assert_ne!(
            CheckIdentity::new(view(&record()), p)
                .unwrap()
                .digest()
                .unwrap(),
            key
        );
    }
}

#[test]
fn malformed_profile_view_and_arguments_are_refused() {
    let mut p = profile();
    p.effective_argv[0] = EffectiveArg::ManifestPath {
        manifest_sha256: sha('2'),
        path: "../checker".into(),
    };
    assert!(CheckIdentity::new(view(&record()), p).is_err());
    let mut p = profile();
    p.coverage_sha256 = sha('A');
    assert!(CheckIdentity::new(view(&record()), p).is_err());
    let mut p = profile();
    p.effective_argv.clear();
    assert!(CheckIdentity::new(view(&record()), p).is_err());
    let mut r = record();
    r.key = sha('a');
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::Olean]).is_err());
    let mut r = record();
    let duplicate = r.imports[0].parts[0].clone();
    r.imports[0].parts.push(duplicate);
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::Olean]).is_err());
}

#[test]
fn evidence_locator_binds_step_package_check_entry_and_exact_head_identity() {
    // A local synthetic log is sufficient to exercise only the reference identity. It does not
    // authorize a real dependency, authenticate QED or prove per-view coverage.
    let signer = LogSigner::generate();
    let previous = Entry::next(None, &sha('b'));
    let entry = Entry::next(Some(&previous), &sha('c'));
    let head = signer.sign_head(entry.seq, &entry.entry_sha256);
    let locator = |check: &CheckIdentity, package: &str, step, entry: &Entry, head| {
        CheckEvidenceLocator::new(check, package, &entry.attestation_sha256, step, entry, head)
            .unwrap()
            .digest()
            .unwrap()
    };
    let c = check();
    let original = locator(&c, &sha('d'), 4, &entry, &head);
    assert_ne!(original, locator(&c, &sha('e'), 4, &entry, &head));
    assert_ne!(original, locator(&c, &sha('d'), 5, &entry, &head));
    let mut p = profile();
    p.replay_mode = "fresh".into();
    let changed = CheckIdentity::new(view(&record()), p).unwrap();
    assert_ne!(original, locator(&changed, &sha('d'), 4, &entry, &head));
    let other = Entry::next(Some(&previous), &sha('e'));
    let other_head = signer.sign_head(other.seq, &other.entry_sha256);
    assert_ne!(original, locator(&c, &sha('d'), 4, &other, &other_head));
    let later = Entry::next(Some(&entry), &sha('f'));
    let later_head = signer.sign_head(later.seq, &later.entry_sha256);
    let other_signer = LogSigner::generate();
    let same_unsigned_head = other_signer.sign_head(entry.seq, &entry.entry_sha256);
    assert_ne!(
        original,
        locator(&c, &sha('d'), 4, &entry, &same_unsigned_head)
    );
    assert_ne!(original, locator(&c, &sha('d'), 4, &entry, &later_head));
}

#[test]
fn evidence_locator_rejects_inconsistent_entry_and_head_references() {
    let signer = LogSigner::generate();
    let entry = Entry::next(None, &sha('a'));
    let head = signer.sign_head(entry.seq, &entry.entry_sha256);
    let c = check();
    assert!(CheckEvidenceLocator::new(&c, &sha('b'), &sha('c'), 0, &entry, &head).is_err());
    let mut tampered_entry = entry.clone();
    tampered_entry.entry_sha256 = sha('e');
    assert!(
        CheckEvidenceLocator::new(&c, &sha('b'), &sha('a'), 0, &tampered_entry, &head).is_err()
    );
    let wrong_head = signer.sign_head(entry.seq, &sha('e'));
    assert!(CheckEvidenceLocator::new(&c, &sha('b'), &sha('a'), 0, &entry, &wrong_head).is_err());
    let earlier = signer.sign_head(0, &sha('e'));
    assert!(CheckEvidenceLocator::new(&c, &sha('b'), &sha('a'), 0, &entry, &earlier).is_err());
    let mut invalid_head = head;
    invalid_head.signature = "not-base64".into();
    assert!(CheckEvidenceLocator::new(&c, &sha('b'), &sha('a'), 0, &entry, &invalid_head).is_err());
}

#[test]
fn view_and_effective_arguments_have_explicit_metadata_limits() {
    let mut p = profile();
    p.effective_argv = vec![EffectiveArg::Literal { value: "a".into() }; 513];
    assert!(CheckIdentity::new(view(&record()), p).is_err());
    let mut p = profile();
    p.effective_argv = vec![
        EffectiveArg::Literal {
            value: "a".repeat(4096)
        };
        17
    ];
    assert!(CheckIdentity::new(view(&record()), p).is_err());
    let mut r = record();
    r.imports = (0..16_385)
        .map(|i| imported(&format!("M{i}"), 'a'))
        .collect();
    assert!(ModuleViewIdentity::from_record(&r, &[PartKind::Olean]).is_err());
}

#[test]
fn ordered_runtime_and_meta_edges_for_the_same_module_are_not_deduplicated() {
    // Native Lean 4.33.1 ordinary and split headers both report two ordered Init imports:
    // public runtime (is_meta=false), then public meta (is_meta=true). These illustrative
    // mode labels preserve that distinction; the qualified recorder defines their encoding.
    let mut r = record();
    let mut runtime = imported("Init", '5');
    runtime.mode = "public-runtime".into();
    let mut meta = runtime.clone();
    meta.mode = "public-meta".into();
    r.imports = vec![runtime.clone(), meta.clone()];
    let both = view(&r).digest().unwrap();
    r.imports.swap(0, 1);
    assert_ne!(view(&r).digest().unwrap(), both);
    r.imports = vec![runtime.clone()];
    let single = view(&r).digest().unwrap();
    assert_ne!(single, both);
    r.imports.push(runtime);
    assert_ne!(view(&r).digest().unwrap(), single);
}
