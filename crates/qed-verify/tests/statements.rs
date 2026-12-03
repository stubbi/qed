//! The statement text QED prints from an export (`qed_verify::pretty`), against what Lean's own
//! `#check` prints for the same theorems, and read back by Lean: every printed statement must
//! elaborate to the very term the export holds. Needs a toolchain: set `QED_TEST_ENV` to an
//! environment file, as for the attack corpus. Without it the test is skipped.
//!
//! Where the text differs from Lean's on purpose, the expectation says why.

use std::path::Path;

use qed_verify::analysis::{Described, list, read_described};
use qed_verify::env::Environment;
use qed_verify::export::{Export, Limits};

fn exported(env: &Environment, module: &str, source: &Path) -> (Export, Vec<Described>) {
    let dir = tempfile::tempdir().unwrap();
    let olean = dir.path().join(format!("{module}.olean"));
    let path = format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display());
    let lean_path = format!(
        "{}:{}",
        dir.path().display(),
        env.toolchain_dir.join("lib/lean").display()
    );
    let st = std::process::Command::new(env.lean())
        .arg("-o")
        .arg(&olean)
        .arg(source)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "{}",
        String::from_utf8_lossy(&st.stdout)
    );
    let described = dir.path().join("describe.jsonl");
    let out = std::process::Command::new(&env.exporter)
        .arg("--describe-out")
        .arg(&described)
        .arg(module)
        .env("PATH", &path)
        .env("LEAN_PATH", &lean_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        Export::parse(out.stdout.as_slice(), Limits::default()).unwrap(),
        read_described(&described).unwrap(),
    )
}

#[test]
fn statements_read_as_lean_prints_them() {
    let Some(env) = std::env::var("QED_TEST_ENV")
        .ok()
        .and_then(|p| Environment::load(Path::new(&p)).ok())
    else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/statements/Stmt.lean");
    let (x, described) = exported(&env, "Stmt", &src);
    let listed = list(&x, &described, &["Stmt".to_string()], &[]).unwrap();
    assert!(list(&x, &described, &["Other".to_string()], &[]).is_err());
    let expected = [
        ("Stmt.add_comm'", "∀ (a b : Nat), a + b = b + a"),
        ("Stmt.uses_exists", "∃ n, n > 5"),
        ("Stmt.not_all_zero", "¬∀ (n : Nat), n = 0"),
        ("Stmt.mem", "∀ (l : List Nat) (x : Nat), x ∈ l → x ∈ l"),
        ("Stmt.notmem", "∀ (x : Nat), ¬x ∈ []"),
        ("Stmt.arith", "∀ (a b c : Nat), a * (b + c) = a * b + a * c"),
        (
            "Stmt.sub_paren",
            "∀ (a b c : Nat), a - (b - c) = a - (b - c)",
        ),
        ("Stmt.pow", "∀ (a : Nat), a ^ 2 = a * a"),
        ("Stmt.and_imp", "∀ (p q : Prop), p → q → p ∧ q"),
        ("Stmt.iff", "∀ (p : Prop), p ↔ p"),
        ("Stmt.or", "∀ (p q : Prop), p → p ∨ q"),
        // Lean writes `l.length`; QED does not infer types, so it keeps the constant's name.
        (
            "Stmt.implicit",
            "∀ {α : Type} (l : List α), List.length l = List.length l",
        ),
        (
            "Stmt.inst",
            "∀ {α : Type} [inst : Add α] (a b : α), a + b = a + b",
        ),
        ("Stmt.neg", "∀ (a : Int), -a = -a"),
        ("Stmt.le", "∀ (a : Nat), a ≤ a + 1"),
        ("Stmt.lam", "(fun x => x + 1) 0 = 1"),
        // Lean writes `∀ (x x : Nat), x = x`; QED names the inner variable apart, as Lean does
        // where both are used.
        ("Stmt.shadow", "∀ (x x_1 : Nat), x_1 = x_1"),
        (
            "Stmt.«théorème de l'addition»",
            "∀ (a b : Nat), a + b = b + a",
        ),
        ("Stmt.univ", "∀ (α : Sort u) (a : α), a = a"),
        ("Stmt.types", "∀ (α : Type 2) (β : Type) (p : Prop), True"),
        ("Stmt.str", "\"a\" ++ \"b\" = \"ab\""),
        (
            "Stmt.and_or",
            "∀ (p q r : Prop), p ∧ (q ∨ r) → p ∧ q ∨ p ∧ r",
        ),
        (
            "Stmt.forall_imp",
            "∀ (p : Nat → Prop), (∀ (n : Nat), p n) → ∀ (n : Nat), p n → p n",
        ),
        ("Stmt.exists2", "∃ a b, a + b = 2"),
        ("Stmt.cons", "∀ (a : Nat) (l : List Nat), a :: l ≠ []"),
        ("Stmt.dvd", "∀ (a b : Nat), a ∣ b → a ∣ b * 2"),
        (
            "Stmt.prec",
            "∀ (a b c : Nat), (a + b) * c = a + b * c ∨ ¬(a = b ∧ b = c)",
        ),
        // COR2-01: an arrow keeps its parentheses inside an operand.
        ("Stmt.not_arrow", "∀ (p q : Prop), ¬(p → q) → ¬(p → q)"),
        (
            "Stmt.arrow_arg",
            "∀ (P : Prop → Prop), P (True → False) → P (True → False)",
        ),
        (
            "Stmt.and_arrow",
            "∀ (p q r : Prop), p ∧ (q → r) → p ∧ (q → r)",
        ),
        (
            "Stmt.or_arrow",
            "∀ (p q : Prop), ¬(p → q) ∨ (¬p → q) → ¬(p → q) ∨ (¬p → q)",
        ),
        (
            "Stmt.fun_arrow",
            "∀ (f : Prop → Prop) (q : Prop), (f q → f (q → q)) → f q → f (q → q)",
        ),
        (
            "Stmt.arrow_left",
            "∀ (p q r : Prop), ((p → q) → r) → (p → q) → r",
        ),
        (
            "Stmt.iff_arrow",
            "∀ (p q r : Prop), (p → q ↔ r) → (p → q ↔ r)",
        ),
        ("Stmt.pow_right", "∀ (a b c : Nat), a ^ b ^ c = a ^ b ^ c"),
        (
            "Stmt.pow_left",
            "∀ (a b c : Nat), (a ^ b) ^ c = (a ^ b) ^ c",
        ),
        (
            "Stmt.exists_and",
            "∀ (p : Nat → Prop), (∃ n, p n) ∧ True → (∃ n, p n) ∧ True",
        ),
        (
            "Stmt.forall_arg",
            "∀ (P : Prop → Prop), P (∀ (n : Nat), n = n) → P (∀ (n : Nat), n = n)",
        ),
        (
            "Stmt.forall_iff",
            "∀ (p : Nat → Prop) (q : Prop), ((∀ (n : Nat), p n) ↔ q) → ((∀ (n : Nat), p n) ↔ q)",
        ),
        (
            "Stmt.fun_arg",
            "∀ (P : (Nat → Nat) → Prop), (P fun n => n + 1) → P fun n => n + 1",
        ),
        // UX2-6: core notation.
        (
            "Stmt.ite_fun",
            "∀ (n : Nat), (fun k => if k = 0 then 1 else k) (n + 1) = n + 1",
        ),
        (
            "Stmt.dite",
            "∀ (n : Nat), (if h : n = 0 then 0 else n - 1 + 1) = n",
        ),
        // Lean writes `(x, f x).fst`: QED does not use field notation.
        (
            "Stmt.comp_pair",
            "∀ (f g : Nat → Nat) (x : Nat), (f ∘ g) x = f (g x) ∧ Prod.fst (x, f x) = x",
        ),
        (
            "Stmt.length_lit",
            "List.length [1, 2, 3] = 3 ∧ String.length \"abc\" = 3",
        ),
        ("Stmt.triple", "(1, 2, 3) = (1, 2, 3)"),
        // Lean writes `-↑n + ↑n = 0`, which it cannot read back: QED names the coercion's target.
        ("Stmt.int_neg", "∀ (n : Nat), -(↑n : Int) + (↑n : Int) = 0"),
        (
            "Stmt.fin_lt",
            "∀ (n : Nat) (i : Fin (n + 1)), (↑i : Nat) < n + 1",
        ),
        // SEC2-04: an instance on the project's own type keeps its notation; a project's instance
        // on a library type is shown. Lean writes `1 = 2`.
        ("Stmt.v_add", "∀ (a b : Stmt.V), a + b = b + a"),
        (
            "Stmt.v_ite",
            "∀ (a b : Stmt.V), (if a = b then 1 else 0) ≤ 1",
        ),
        (
            "Stmt.one_eq_two",
            "1 = @OfNat.ofNat Nat (nat_lit 2) Stmt.two",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, want) in expected {
        let Some(got) = listed.iter().find(|l| l.hashes.name == name) else {
            wrong.push(format!("{name} is not listed"));
            continue;
        };
        if got.type_text != want {
            wrong.push(format!("{name}\n  want {want}\n  got  {}", got.type_text));
        }
        // The export's own binder names can be another declaration's; the text stays the same
        // proposition, only its names may differ.
        let i = x.index_of(name).unwrap();
        let bare = qed_verify::pretty::type_text(&x, i, None, &Default::default());
        assert!(!bare.is_empty(), "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    reads_back(&env, &listed);
    assert_eq!(
        listed.iter().filter(|l| l.hashes.kind == "theorem").count(),
        expected.len(),
        "every theorem of the file is listed: {:?}",
        listed.iter().map(|l| &l.hashes.name).collect::<Vec<_>>()
    );
}

/// Lean reads every printed statement back as the term the export holds (`Expr.eqv`: up to binder
/// names and kinds). The check runs in Lean, against the compiled fixture.
fn reads_back(env: &Environment, listed: &[qed_verify::analysis::Listed]) {
    let dir = tempfile::tempdir().unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/statements/Stmt.lean");
    let path = format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display());
    let o = std::process::Command::new(env.lean())
        .arg("-R")
        .arg(src.parent().unwrap())
        .arg("-o")
        .arg(dir.path().join("Stmt.olean"))
        .arg(&src)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let mut check = String::from(
        "import Stmt\nimport Lean\nopen Lean Elab Command Term Meta\nuniverse u\n\
         set_option linter.unusedVariables false\n\
         elab \"#same \" n:ident \" : \" t:term : command => do\n\
         \x20 let some ci := (← getEnv).find? n.getId | throwError \"unknown {n.getId}\"\n\
         \x20 liftTermElabM do\n\
         \x20   let e ← elabTerm t none\n\
         \x20   synthesizeSyntheticMVarsNoPostponing\n\
         \x20   let e ← instantiateMVars e\n\
         \x20   unless e.eqv ci.type do\n\
         \x20     throwError \"{n.getId} reads back as{indentExpr e}\\nnot{indentExpr ci.type}\"\n",
    );
    let mut n = 0;
    for l in listed.iter().filter(|l| l.hashes.kind == "theorem") {
        check.push_str(&format!("#same {} : {}\n", l.hashes.name, l.type_text));
        n += 1;
    }
    let file = dir.path().join("ReadBack.lean");
    std::fs::write(&file, check).unwrap();
    let o = std::process::Command::new(env.lean())
        .arg(&file)
        .env("PATH", &path)
        .env(
            "LEAN_PATH",
            format!(
                "{}:{}",
                dir.path().display(),
                env.toolchain_dir.join("lib/lean").display()
            ),
        )
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "Lean reads a printed statement back as another term:\n{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    eprintln!("{n} statements read back as the same term");
}

/// A `deprecated` attribute is read from the compiled module, with and without a replacement and a
/// `since` date, and reaches the listed declarations as data that no hash covers.
#[test]
fn deprecations_are_read_from_the_compiled_module() {
    let Some(env) = std::env::var("QED_TEST_ENV")
        .ok()
        .and_then(|p| Environment::load(Path::new(&p)).ok())
    else {
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/statements/Dep.lean");
    let (x, described) = exported(&env, "Dep", &src);
    let listed = list(&x, &described, &["Dep".to_string()], &[]).unwrap();
    let got: Vec<(&str, Option<&str>, Option<&str>)> = listed
        .iter()
        .map(|l| {
            let d = l.deprecated.as_ref();
            (
                l.hashes.name.as_str(),
                d.and_then(|d| d.replacement.as_deref()),
                d.and_then(|d| d.since.as_deref()),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("Dep.new_name", None, None),
            ("Dep.no_replacement", None, Some("2025-02-01")),
            ("Dep.no_since", Some("Dep.new_name"), None),
            ("Dep.old_name", Some("Dep.new_name"), Some("2025-01-15")),
            ("Dep.plain", None, None),
            ("Dep.text_only", None, Some("2025-04-01")),
        ]
    );
    let deprecated: Vec<&str> = listed
        .iter()
        .filter(|l| l.deprecated.is_some())
        .map(|l| l.hashes.name.as_str())
        .collect();
    assert_eq!(
        deprecated,
        [
            "Dep.no_replacement",
            "Dep.no_since",
            "Dep.old_name",
            "Dep.text_only"
        ]
    );
    let by = |n: &str| listed.iter().find(|l| l.hashes.name == n).unwrap();
    assert_eq!(
        by("Dep.old_name").hashes.type_sha256,
        by("Dep.new_name").hashes.type_sha256,
        "a renamed lemma keeps its type hash"
    );
}
