//! The bounded reader of `qed-index`'s output.

use super::*;

const GITHASH: &str = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6";

fn meta(modules: &[&str]) -> Line {
    Line::Meta(MetaLine {
        format: FORMAT.into(),
        lean: Lean {
            version: "4.33.1".into(),
            githash: GITHASH.into(),
        },
        modules: modules.iter().map(|m| m.to_string()).collect(),
    })
}

fn module(name: &str, imports: &[&str], constants: u64) -> Line {
    Line::Module(ModuleLine {
        name: name.into(),
        imports: imports.iter().map(|m| m.to_string()).collect(),
        constants,
        tokens: vec![],
    })
}

fn path(keys: &[&str]) -> PathLine {
    PathLine {
        head: None,
        keys: keys.iter().map(|k| k.to_string()).collect(),
        constants: vec![],
    }
}

fn decl(name: &str, kind: &str) -> DeclLine {
    DeclLine {
        name: name.into(),
        kind: kind.into(),
        type_text: Some("∀ {p : ℕ}, 2 ≤ p → 2 ≤ p".into()),
        signature: Some(format!("{name} {{p : ℕ}} (h : 2 ≤ p) : 2 ≤ p")),
        conclusion: Some(path(&["c2:LE.le", "n2", "*"])),
        relation: None,
        lhs: None,
        rhs: None,
        constants: vec!["LE.le".into(), "Nat".into()],
        explicit_binders: Some(1),
        explicit_hypotheses: Some(1),
        axioms: vec!["propext".into()],
        instance: None,
        simp: false,
        deprecated: None,
        cites: vec![],
        truncated: false,
        errors: vec![],
    }
}

fn end(name: &str, declarations: u64, left_out: LeftOut) -> Line {
    Line::End(EndLine {
        module: name.into(),
        declarations,
        syntax: 0,
        truncated: 0,
        errors: 0,
        left_out,
    })
}

fn text(lines: &[Line]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in lines {
        out.extend(serde_json::to_vec(l).unwrap());
        out.push(b'\n');
    }
    out
}

fn names(ms: &[&str]) -> Vec<String> {
    ms.iter().map(|m| m.to_string()).collect()
}

#[test]
fn reads_modules_in_order_with_their_rows() {
    let mut cited = decl("B.two", "theorem");
    cited.cites = vec!["A.one".into(), "A.one".into(), "A.zero".into()];
    let input = text(&[
        meta(&["A", "B"]),
        module("A", &["Init"], 3),
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        Line::Decl(Box::new(decl("A.zero", "theorem"))),
        end(
            "A",
            2,
            LeftOut {
                internal: 1,
                ..Default::default()
            },
        ),
        module("B", &["Init", "A"], 1),
        Line::Decl(Box::new(cited)),
        end("B", 1, LeftOut::default()),
    ]);
    let ms = read_all(input.as_slice(), &names(&["A", "B"]), Some(GITHASH)).unwrap();
    assert_eq!(ms.len(), 2);
    assert_eq!(ms[1].imports, ["Init", "A"]);
    let row = &ms[0].declarations[0];
    let concl = row.conclusion.as_ref().unwrap();
    // The head and constants come from the keys, whatever the line said.
    assert_eq!(concl.head.as_deref(), Some("LE.le"));
    assert_eq!(concl.constants, ["LE.le"]);
    assert_eq!(concl.encoded(), ["c2:LE.le", "n2", "*"]);
    assert!(!row.nonstandard_axioms);
    // A library proof's cited names give its use counts, once per citing proof.
    let uses = use_counts(&ms);
    assert_eq!(uses.get("A.one"), Some(&1));
    assert_eq!(uses.get("A.zero"), Some(&1));
    assert_eq!(uses.get("B.two"), None);
}

#[test]
fn a_line_over_one_mebibyte_is_refused() {
    let mut big = decl("A.big", "theorem");
    big.type_text = Some("x".repeat(MAX_LINE_BYTES));
    let input = text(&[
        meta(&["A"]),
        module("A", &[], 1),
        Line::Decl(Box::new(big)),
        end("A", 1, LeftOut::default()),
    ]);
    let err = read_all(input.as_slice(), &names(&["A"]), None).unwrap_err();
    assert!(matches!(err, ReadError::LineTooLong { line: 3 }), "{err}");

    // A line of exactly the bound, its newline included, reads.
    let mut fits = decl("A.fits", "theorem");
    fits.type_text = Some(String::new());
    let short = serde_json::to_vec(&Line::Decl(Box::new(fits.clone()))).unwrap();
    fits.type_text = Some("x".repeat(MAX_LINE_BYTES - 1 - short.len()));
    let input = text(&[
        meta(&["A"]),
        module("A", &[], 1),
        Line::Decl(Box::new(fits)),
        end("A", 1, LeftOut::default()),
    ]);
    let ms = read_all(input.as_slice(), &names(&["A"]), None).unwrap();
    assert_eq!(ms[0].longest_line, MAX_LINE_BYTES as u64);
}

#[test]
fn a_module_over_sixty_four_mebibytes_is_refused() {
    let lines_needed = (MAX_MODULE_BYTES / 1_000_000) as usize + 2;
    let mut lines = vec![meta(&["A"]), module("A", &[], lines_needed as u64)];
    for i in 0..lines_needed {
        let mut d = decl(&format!("A.t{i}"), "theorem");
        d.type_text = Some("x".repeat(1_000_000));
        lines.push(Line::Decl(Box::new(d)));
    }
    lines.push(end("A", lines_needed as u64, LeftOut::default()));
    let input = text(&lines);
    let err = read_all(input.as_slice(), &names(&["A"]), None).unwrap_err();
    assert!(
        matches!(&err, ReadError::ModuleTooLarge { module } if module == "A"),
        "{err}"
    );
}

#[test]
fn sorry_and_auxiliary_names_are_left_out_and_counted() {
    let mut sorry = decl("A.open", "theorem");
    sorry.axioms = vec!["sorryAx".into()];
    let mut nonstandard = decl("A.native", "theorem");
    nonstandard.axioms = vec!["Lean.ofReduceBool".into(), "propext".into()];
    let input = text(&[
        meta(&["A"]),
        module("A", &[], 6),
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        Line::Decl(Box::new(sorry)),
        Line::Decl(Box::new(decl("A.Box.rec", "recursor"))),
        Line::Decl(Box::new(decl("A.f.match_1", "definition"))),
        Line::Decl(Box::new(nonstandard)),
        end(
            "A",
            5,
            LeftOut {
                sorry: 1,
                ..Default::default()
            },
        ),
    ]);
    let ms = read_all(input.as_slice(), &names(&["A"]), None).unwrap();
    let kept: Vec<&str> = ms[0].declarations.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(kept, ["A.one", "A.native"]);
    assert_eq!(ms[0].dropped.sorry, 1);
    assert_eq!(ms[0].dropped.auxiliary, 2);
    // Marked, not dropped.
    assert!(ms[0].declarations[1].nonstandard_axioms);
}

#[test]
fn counts_that_do_not_add_up_are_refused() {
    let input = text(&[
        meta(&["A"]),
        module("A", &[], 5),
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        end("A", 1, LeftOut::default()),
    ]);
    let err = read_all(input.as_slice(), &names(&["A"]), None).unwrap_err();
    assert!(err.to_string().contains("declares 5 constants"), "{err}");

    let input = text(&[
        meta(&["A"]),
        module("A", &[], 2),
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        end(
            "A",
            2,
            LeftOut {
                internal: 0,
                ..Default::default()
            },
        ),
    ]);
    assert!(read_all(input.as_slice(), &names(&["A"]), None).is_err());
}

#[test]
fn modules_out_of_order_missing_or_extra_are_refused() {
    let a = [module("A", &[], 0), end("A", 0, LeftOut::default())];
    let b = [module("B", &[], 0), end("B", 0, LeftOut::default())];
    let both = names(&["A", "B"]);
    let mut swapped = vec![meta(&["A", "B"])];
    swapped.extend(b.iter().cloned());
    swapped.extend(a.iter().cloned());
    assert!(read_all(text(&swapped).as_slice(), &both, None).is_err());

    let mut short = vec![meta(&["A", "B"])];
    short.extend(a.iter().cloned());
    let err = read_all(text(&short).as_slice(), &both, None).unwrap_err();
    assert!(matches!(err, ReadError::Truncated(_)), "{err}");

    let mut extra = vec![meta(&["A"])];
    extra.extend(a.iter().cloned());
    extra.extend(b.iter().cloned());
    assert!(read_all(text(&extra).as_slice(), &names(&["A"]), None).is_err());

    // Cut inside a module.
    let cut = text(&[meta(&["A"]), module("A", &[], 1)]);
    assert!(matches!(
        read_all(cut.as_slice(), &names(&["A"]), None),
        Err(ReadError::Truncated(_))
    ));
}

#[test]
fn the_meta_line_must_match() {
    let ok = [module("A", &[], 0), end("A", 0, LeftOut::default())];
    let mut other_lean = vec![meta(&["A"])];
    other_lean.extend(ok.iter().cloned());
    assert!(
        read_all(
            text(&other_lean).as_slice(),
            &names(&["A"]),
            Some("0".repeat(40).as_str())
        )
        .is_err()
    );
    assert!(read_all(text(&other_lean).as_slice(), &names(&["B"]), None).is_err());
    let mut wrong_format = text(&other_lean);
    let s = String::from_utf8(wrong_format.clone())
        .unwrap()
        .replace(FORMAT, "qed.library-index/v0");
    wrong_format = s.into_bytes();
    assert!(read_all(wrong_format.as_slice(), &names(&["A"]), None).is_err());
}

#[test]
fn keys_that_do_not_read_are_refused() {
    let mut bad = decl("A.bad", "theorem");
    bad.conclusion = Some(path(&["c2:LE.le", "n2"]));
    let input = text(&[
        meta(&["A"]),
        module("A", &[], 1),
        Line::Decl(Box::new(bad)),
        end("A", 1, LeftOut::default()),
    ]);
    let err = read_all(input.as_slice(), &names(&["A"]), None).unwrap_err();
    assert!(err.to_string().contains("A.bad (conclusion)"), "{err}");

    let mut twice = text(&[meta(&["A"]), module("A", &[], 2)]);
    twice.extend(text(&[
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        Line::Decl(Box::new(decl("A.one", "theorem"))),
        end("A", 2, LeftOut::default()),
    ]));
    assert!(read_all(twice.as_slice(), &names(&["A"]), None).is_err());

    let unknown = b"{\"meta\":{}}\n".to_vec();
    assert!(matches!(
        read_all(unknown.as_slice(), &names(&["A"]), None),
        Err(ReadError::Malformed { .. })
    ));
}
