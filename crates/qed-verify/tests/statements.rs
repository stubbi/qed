//! The statement text QED prints from an export (`qed_verify::pretty`), against what Lean's own
//! `#check` prints for the same theorems. Needs a toolchain: set `QED_TEST_ENV` to an environment
//! file, as for the attack corpus. Without it the test is skipped.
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
    let listed = list(&x, &described, &["Stmt".to_string()]).unwrap();
    assert!(list(&x, &described, &["Other".to_string()]).is_err());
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
        let bare = qed_verify::pretty::type_text(&x, i, None);
        assert!(!bare.is_empty(), "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(
        listed.iter().filter(|l| l.hashes.kind == "theorem").count(),
        expected.len(),
        "every theorem of the file is listed: {:?}",
        listed.iter().map(|l| &l.hashes.name).collect::<Vec<_>>()
    );
}
