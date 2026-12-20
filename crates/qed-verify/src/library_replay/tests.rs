use super::*;
use crate::env::KernelSpec;

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// What QED's kernels replay for `target` among `modules` (ADR 0022, `QedModules.under`): the
/// target and every module whose name it is a prefix of, component by component.
fn under<'a>(modules: &'a [String], target: &str) -> Vec<&'a String> {
    modules
        .iter()
        .filter(|m| *m == target || m.starts_with(&format!("{target}.")))
        .collect()
}

/// Every module is in exactly one root; each root's targets replay exactly its modules; no root
/// holds more than `max` modules; a `=M` root holds `M` alone and gives the kernels nothing.
fn check(modules: &[String], max: usize) -> Vec<Root> {
    let roots = split(modules, max);
    let mut seen: Vec<&String> = roots.iter().flat_map(|r| &r.modules).collect();
    seen.sort();
    let mut all: Vec<&String> = modules.iter().collect();
    all.sort();
    all.dedup();
    assert_eq!(seen, all, "every module once");
    for r in &roots {
        assert!(r.modules.windows(2).all(|w| w[0] < w[1]), "{r:?} sorted");
        match &r.declares_nothing {
            Some(m) => {
                assert_eq!(r.root, format!("={m}"));
                assert!(r.targets.is_empty());
                assert_eq!(r.modules, std::slice::from_ref(m));
                assert!(
                    under(modules, m).len() > max,
                    "{m} could have been a target"
                );
            }
            None => {
                assert!(r.modules.len() <= max, "{r:?}");
                let mut replayed: Vec<&String> =
                    r.targets.iter().flat_map(|t| under(modules, t)).collect();
                replayed.sort();
                let covered: Vec<&String> = r.modules.iter().collect();
                assert_eq!(
                    replayed, covered,
                    "{}: the targets replay its modules",
                    r.root
                );
                match r.targets.as_slice() {
                    [one] => assert_eq!(&r.root, one),
                    [first, .., last] => assert_eq!(r.root, format!("{first}..{last}")),
                    [] => panic!("a root without a target"),
                }
            }
        }
    }
    let mut labels: Vec<(&String, String)> = roots
        .iter()
        .map(|r| (&r.root, r.modules_sha256()))
        .collect();
    labels.sort();
    labels.dedup_by(|a, b| a.0 == b.0);
    assert_eq!(labels.len(), roots.len(), "root names are unique");
    roots
}

#[test]
fn an_umbrella_module_declares_nothing_and_its_subtree_is_split() {
    let mut modules = names(&[
        "Mathlib",
        "Mathlib.Tactic",
        "Qq",
        "Qq.Macro",
        "Aesop",
        "Batteries",
    ]);
    for i in 0..7 {
        modules.push(format!("Mathlib.Algebra.M{i}"));
        modules.push(format!("Mathlib.Tactic.T{i}"));
    }
    modules.push("Mathlib.Logic".into());
    modules.push("Mathlib.Logic.Basic".into());
    let roots = check(&modules, 5);
    let umbrellas: Vec<&str> = roots
        .iter()
        .filter_map(|r| r.declares_nothing.as_deref())
        .collect();
    assert_eq!(umbrellas, ["Mathlib", "Mathlib.Tactic"]);
    // A module with modules under it that fits a root is a target that covers them.
    let logic = roots
        .iter()
        .find(|r| r.modules.contains(&"Mathlib.Logic.Basic".to_string()))
        .unwrap();
    assert!(logic.targets.contains(&"Mathlib.Logic".to_string()));
    // Small packages next to each other share a root.
    let small = roots
        .iter()
        .find(|r| r.targets.contains(&"Aesop".into()))
        .unwrap();
    assert_eq!(small.root, "Aesop..Batteries");
    assert_eq!(roots, split(&modules, 5), "deterministic");
}

#[test]
fn a_large_bound_gives_one_root_per_package() {
    let modules = names(&["A", "A.X", "B.Y", "B.Z", "C"]);
    let roots = check(&modules, 100);
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].root, "A..C");
    assert_eq!(roots[0].targets, names(&["A", "B", "C"]));
    // A bound of one gives one root per module, except where a module has modules under it.
    let roots = check(&modules, 1);
    assert_eq!(
        roots.iter().map(|r| r.root.as_str()).collect::<Vec<_>>(),
        ["=A", "A.X", "B.Y", "B.Z", "C"]
    );
}

#[test]
fn names_compare_by_component() {
    // `Foo'` sorts before `Foo.Bar` as text, after `Foo` as a component.
    let modules = names(&["Foo", "Foo.Bar", "Foo'", "Foo'.Baz", "Foo_1"]);
    check(&modules, 2);
    check(&modules, 1);
}

#[test]
fn names_that_need_escapes_split_by_their_components() {
    let modules = names(&[
        "FC",
        "FC.«1»",
        "FC.«10»",
        "FC.«2»",
        "FC.Arxiv.«0805.3777».Tensor",
        "FC.Arxiv.«0805.3777».Other",
        "FC.Arxiv.«0805.4».Tensor",
    ]);
    for max in 1..8 {
        check(&modules, max);
    }
    let roots = split(&modules, 2);
    let targets: Vec<&str> = roots
        .iter()
        .flat_map(|r| r.targets.iter().map(String::as_str))
        .collect();
    assert!(targets.contains(&"FC.Arxiv.«0805.3777»"), "{targets:?}");
    assert_eq!(
        components("FC.Arxiv.«0805.3777».Tensor"),
        ["FC", "Arxiv", "0805.3777", "Tensor"]
    );
    assert_eq!(
        escaped(&components("FC.Arxiv.«0805.3777».Tensor")).unwrap(),
        "FC.Arxiv.«0805.3777».Tensor"
    );
    assert_eq!(escaped(&names(&["FC", "1"])).unwrap(), "FC.«1»");
    assert_eq!(escaped(&names(&["A", "b'", "_c"])).unwrap(), "A.b'._c");
    for bad in [
        vec![],
        names(&["A", ""]),
        names(&["A", "a b"]),
        names(&["A", "x»"]),
        names(&["A", ".."]),
    ] {
        assert!(escaped(&bad).is_err(), "{bad:?}");
    }
}

/// Many generated trees and bounds keep every property of [`check`].
#[test]
fn generated_libraries_split_correctly() {
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for _ in 0..200 {
        let mut modules = Vec::new();
        for _ in 0..(1 + next(60)) {
            let depth = 1 + next(4);
            let name: Vec<String> = (0..depth).map(|_| format!("P{}", next(4))).collect();
            modules.push(name.join("."));
        }
        modules.sort();
        modules.dedup();
        let max = 1 + next(12) as usize;
        check(&modules, max);
    }
}

/// A root's halves keep every property of a root [`check`] asks for: they cover its modules
/// exactly, each half's targets replay exactly its modules, and each is named as `split` names a
/// root. The cut leaves the two sides as near to half of the modules as the targets allow.
fn check_halves(all: &[String], root: &Root) -> Option<[Root; 2]> {
    let got = halves(root)?;
    let mut seen: Vec<&String> = got.iter().flat_map(|h| &h.modules).collect();
    seen.sort();
    assert_eq!(seen, root.modules.iter().collect::<Vec<_>>(), "{root:?}");
    let mut targets: Vec<&String> = got.iter().flat_map(|h| &h.targets).collect();
    assert_eq!(targets.len(), root.targets.len());
    targets.dedup();
    assert_eq!(targets, root.targets.iter().collect::<Vec<_>>(), "in order");
    for h in &got {
        assert!(h.declares_nothing.is_none() && !h.targets.is_empty());
        assert!(h.modules.windows(2).all(|w| w[0] < w[1]), "{h:?} sorted");
        let mut replayed: Vec<&String> = h.targets.iter().flat_map(|t| under(all, t)).collect();
        replayed.sort();
        assert_eq!(replayed, h.modules.iter().collect::<Vec<_>>(), "{}", h.root);
        match h.targets.as_slice() {
            [one] => assert_eq!(&h.root, one),
            [first, .., last] => assert_eq!(h.root, format!("{first}..{last}")),
            [] => unreachable!(),
        }
    }
    // No other cut between targets is nearer to half.
    let sizes: Vec<usize> = root.targets.iter().map(|t| under(all, t).len()).collect();
    let off = |cut: usize| (2 * sizes[..cut].iter().sum::<usize>()).abs_diff(root.modules.len());
    let chosen = got[0].targets.len();
    assert!(
        (1..sizes.len()).all(|cut| off(chosen) <= off(cut)),
        "{sizes:?}: cut at {chosen}"
    );
    Some(got)
}

/// The Formal Conjectures shape of the root that ran out of memory on 15 Dec 2026: a root of
/// consecutive leaf modules in a directory too large for one root, one of them with a module
/// under it. It splits in two near-equal halves, and those in turn, down to roots of one target.
#[test]
fn a_root_of_several_targets_splits_into_halves() {
    let mut modules = names(&["FC.Erdos.«231».Variants"]);
    modules.extend((100..300).map(|n| format!("FC.Erdos.«{n}»")));
    modules.sort();
    let roots = check(&modules, 64);
    let root = roots
        .iter()
        .find(|r| r.modules.contains(&"FC.Erdos.«231»".to_string()))
        .unwrap();
    assert!(root.targets.len() > 32, "{root:?}");
    let [a, b] = check_halves(&modules, root).expect("halves");
    assert!(
        a.modules.len().abs_diff(b.modules.len()) <= 2,
        "{a:?} {b:?}"
    );
    // Each half splits again, until a root has one target.
    let mut left = vec![a, b];
    let mut singles = 0;
    while let Some(r) = left.pop() {
        match check_halves(&modules, &r) {
            Some([x, y]) => left.extend([x, y]),
            None => {
                assert_eq!(r.targets.len(), 1, "{r:?}");
                singles += 1;
            }
        }
    }
    assert_eq!(singles, root.targets.len());
    // `«231»` with the module under it is one target: a kernel target is a prefix, so no name
    // replays one of its two modules alone.
    let t231 = split(&modules, 2)
        .into_iter()
        .find(|r| r.targets == ["FC.Erdos.«231»"])
        .expect("its own root");
    assert_eq!(t231.modules.len(), 2);
    assert!(halves(&t231).is_none());
}

#[test]
fn a_root_of_one_target_or_an_umbrella_has_no_halves() {
    let modules = names(&["A", "A.X", "A.Y", "B"]);
    let roots = check(&modules, 1);
    let umbrella = roots.iter().find(|r| r.root == "=A").unwrap();
    assert!(halves(umbrella).is_none());
    let one = roots.iter().find(|r| r.root == "A.X").unwrap();
    assert!(halves(one).is_none());
    let whole = &check(&modules, 3)[0];
    assert_eq!(whole.targets, names(&["A"]));
    assert!(halves(whole).is_none(), "{whole:?}");
    // A root whose targets do not cover its modules exactly is none `split` made.
    let mut odd = check(&modules, 100).remove(0);
    odd.modules.push("C".into());
    assert!(halves(&odd).is_none());
}

/// Generated trees: every root of several targets has halves that keep the plan's properties.
#[test]
fn generated_roots_split_into_halves_correctly() {
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut split_some = 0;
    for _ in 0..200 {
        let mut modules = Vec::new();
        for _ in 0..(1 + next(80)) {
            let depth = 1 + next(3);
            let name: Vec<String> = (0..depth).map(|_| format!("P{}", next(6))).collect();
            modules.push(name.join("."));
        }
        modules.sort();
        modules.dedup();
        let max = 1 + next(30) as usize;
        for root in check(&modules, max) {
            match check_halves(&modules, &root) {
                Some(_) => split_some += 1,
                None => assert!(root.targets.len() < 2, "{root:?}"),
            }
        }
    }
    assert!(split_some > 50, "{split_some}");
}

/// A plan with split roots: each is replaced by its halves where it stood, a split half by its
/// own, and every module stays in exactly one root.
#[test]
fn a_plan_expands_its_split_roots_in_place() {
    let modules: Vec<String> = (0..12).map(|n| format!("M.N{n:02}")).collect();
    let plan = check(&modules, 4);
    assert_eq!(plan.len(), 3);
    let key = |r: &Root| (r.root.clone(), r.modules_sha256());
    assert_eq!(expand(&plan, &BTreeSet::new()), plan, "nothing split");
    let [a, b] = halves(&plan[1]).unwrap();
    let [aa, ab] = halves(&a).unwrap();
    let splits = BTreeSet::from([key(&plan[1]), key(&a)]);
    let got = expand(&plan, &splits);
    assert_eq!(
        got,
        vec![plan[0].clone(), aa, ab, b, plan[2].clone()],
        "in the plan's order"
    );
    let mut seen: Vec<&String> = got.iter().flat_map(|r| &r.modules).collect();
    seen.sort();
    assert_eq!(seen, modules.iter().collect::<Vec<_>>());
    // A split recorded for a root of one target, or for modules that are not the root's, changes
    // nothing.
    let single = check(&modules, 1);
    let odd = BTreeSet::from([key(&single[0]), (plan[0].root.clone(), "0".repeat(64))]);
    assert_eq!(expand(&single, &odd), single);
    assert_eq!(expand(&plan, &odd), plan);
}

fn touch(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

fn library(dirs: Vec<PathBuf>) -> Environment {
    Environment {
        id: "lib".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: PathBuf::from("/nonexistent"),
        lean_path: dirs,
        read_only: vec![],
        packages: BTreeMap::from([("mathlib".to_string(), "0".repeat(40))]),
        packages_dir: None,
        roots: vec![],
        exporter: PathBuf::from("/nonexistent/qed-export"),
        module_check: None,
        module_check_parts: false,
        reference: PathBuf::from("/nonexistent/reference.json"),
        kernel_profile: "v4.33-module-replay+v4.36-advisory".into(),
        kernels: vec![],
        comparator: None,
        images: BTreeMap::new(),
        step_timeout_secs: 1800,
    }
}

#[test]
fn the_library_lists_its_modules_and_refuses_what_it_cannot_name() {
    let t = tempfile::tempdir().unwrap();
    let lib = t.path().join("lib/lean");
    for f in [
        "Qq.olean",
        "Qq/Macro.olean",
        "Qq/Macro.ilean",
        "Qq/Macro.olean.hash",
    ] {
        touch(&lib.join(f));
    }
    for p in PARTS {
        touch(&lib.join(format!("Qq/Macro{p}")));
    }
    let env = library(vec![lib.clone()]);
    assert_eq!(library_modules(&env).unwrap(), names(&["Qq", "Qq.Macro"]));

    touch(&lib.join("Qq/Orphan.olean.private"));
    assert!(
        library_modules(&env)
            .unwrap_err()
            .contains("without its .olean")
    );
    std::fs::remove_file(lib.join("Qq/Orphan.olean.private")).unwrap();

    std::os::unix::fs::symlink(lib.join("Qq.olean"), lib.join("Qq/Link.olean")).unwrap();
    assert!(library_modules(&env).unwrap_err().contains("link"));
    std::fs::remove_file(lib.join("Qq/Link.olean")).unwrap();

    touch(&lib.join("Qq/Bad name.olean"));
    assert!(library_modules(&env).unwrap_err().contains("cannot name"));
    std::fs::remove_file(lib.join("Qq/Bad name.olean")).unwrap();

    // Names Lean reads back only with `«»`, as Formal Conjectures has them.
    touch(&lib.join("Qq/1.olean"));
    touch(&lib.join("Qq/0805.3777/Tensor.olean"));
    assert_eq!(
        library_modules(&env).unwrap(),
        names(&["Qq", "Qq.Macro", "Qq.«0805.3777».Tensor", "Qq.«1»"])
    );
    assert_eq!(module_parts(&env, "Qq.«0805.3777».Tensor"), Ok(false));
    assert_eq!(module_parts(&env, "Qq.«1»"), Ok(false));
    assert!(module_parts(&env, "Qq.«..».Macro").is_err());

    let other = t.path().join("other");
    touch(&other.join("Qq.olean"));
    let twice = library(vec![lib, other]);
    assert!(library_modules(&twice).unwrap_err().contains("two library"));
    assert!(
        library_modules(&library(vec![])).is_err(),
        "no module at all"
    );
}

#[test]
fn a_module_has_one_part_or_all_five() {
    let t = tempfile::tempdir().unwrap();
    let lib = t.path().join("lib");
    touch(&lib.join("A/Plain.olean"));
    touch(&lib.join("A/Split.olean"));
    for p in PARTS {
        touch(&lib.join(format!("A/Split{p}")));
    }
    touch(&lib.join("A/Half.olean"));
    touch(&lib.join("A/Half.olean.private"));
    touch(&lib.join("A/Linked.olean"));
    std::os::unix::fs::symlink(lib.join("A/Split.ir"), lib.join("A/Linked.ir")).unwrap();
    // A last component with a dot in it, as `A.«0805.3777»`: its file is `0805.3777.olean`.
    touch(&lib.join("A/0805.3777.olean"));
    touch(&lib.join("A/1.2.olean"));
    for p in PARTS {
        touch(&lib.join(format!("A/1.2{p}")));
    }
    let env = library(vec![lib]);
    assert_eq!(module_parts(&env, "A.«0805.3777»"), Ok(false));
    assert_eq!(module_parts(&env, "A.«1.2»"), Ok(true));
    assert_eq!(module_parts(&env, "A.Plain"), Ok(false));
    assert_eq!(module_parts(&env, "A.Split"), Ok(true));
    assert!(
        module_parts(&env, "A.Half")
            .unwrap_err()
            .contains(".olean.private")
    );
    assert!(
        module_parts(&env, "A.Linked")
            .unwrap_err()
            .contains("not a regular file")
    );
    assert!(module_parts(&env, "A.Missing").is_err());
    assert!(module_parts(&env, "B.Missing").is_err());
}

fn kernel(name: &str, input: KernelInput, binary: &Path, counts: bool) -> KernelSpec {
    KernelSpec {
        name: name.into(),
        input,
        argv: vec![binary.display().to_string(), "{modules}".into()],
        shared_module_imports: true,
        from: "t".into(),
        version: "t".into(),
        counts,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some(name.into()),
        own: name == "lean",
        reader: None,
        export_input: None,
    }
}

#[test]
fn a_replay_is_bound_to_its_binaries_and_module_check() {
    let t = tempfile::tempdir().unwrap();
    let bin = |n: &str, body: &[u8]| {
        let p = t.path().join(n);
        std::fs::write(&p, body).unwrap();
        p
    };
    let mut env = library(vec![]);
    env.module_check = Some(bin("qed-modcheck", b"check"));
    env.module_check_parts = true;
    env.kernels = vec![
        kernel(
            "lean",
            KernelInput::Module,
            &bin("qed-leanchecker", b"lean"),
            true,
        ),
        kernel(
            "lean4lean",
            KernelInput::Module,
            &bin("qed-lean4lean", b"l4l"),
            true,
        ),
        kernel("nanoda", KernelInput::Export, &bin("nanoda", b"n"), false),
    ];
    let k = ReplayKernels::of(&env, "819816b").unwrap();
    assert_eq!(
        k.kernels.len(),
        2,
        "advisory kernels do not bind the replay"
    );
    assert_eq!(
        k.binaries()["lean"],
        qed_core::sha256_hex(b"lean"),
        "the binary's own hash"
    );
    let base = k.sha256();
    let mut renamed = env.clone();
    renamed.kernel_profile = "other".into();
    assert_ne!(
        ReplayKernels::of(&renamed, "819816b").unwrap().sha256(),
        base
    );
    assert_ne!(ReplayKernels::of(&env, "other").unwrap().sha256(), base);
    // QED's own rules that judge a root are part of the key: raising them replays the image again.
    assert_eq!(k.rules, RULES);
    let newer_rules = ReplayKernels {
        rules: RULES + 1,
        ..k.clone()
    };
    assert_ne!(newer_rules.sha256(), base);
    let mut other_binary = env.clone();
    other_binary.kernels[1] = kernel(
        "lean4lean",
        KernelInput::Module,
        &bin("qed-lean4lean-2", b"l4l-2"),
        true,
    );
    assert_ne!(
        ReplayKernels::of(&other_binary, "819816b")
            .unwrap()
            .sha256(),
        base
    );

    let mut old_check = env.clone();
    old_check.module_check_parts = false;
    assert!(
        ReplayKernels::of(&old_check, "819816b")
            .unwrap_err()
            .contains("module_check_parts")
    );
    let mut counted_export = env.clone();
    counted_export.kernels[2].counts = true;
    assert!(ReplayKernels::of(&counted_export, "819816b").is_err());
    let mut missing = env.clone();
    missing.kernels[0] = kernel("lean", KernelInput::Module, &t.path().join("absent"), true);
    assert!(
        ReplayKernels::of(&missing, "819816b")
            .unwrap_err()
            .contains("cannot be read")
    );
}
