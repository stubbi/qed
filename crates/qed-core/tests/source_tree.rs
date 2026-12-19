use qed_core::package::{SourceTree, SourceTreeBudget, SourceTreeEntry as Entry};

fn dir(path: &str) -> Entry {
    Entry::Directory {
        path: path.into(),
        mode: 0o755,
    }
}
fn file(path: &str, data: &[u8]) -> Entry {
    Entry::File {
        path: path.into(),
        mode: 0o644,
        bytes: data.len() as u64,
        sha256: qed_core::sha256_hex(data),
    }
}

#[test]
fn source_tree_identity_binds_empty_directories_modes_and_exact_file_bytes() {
    let entries = vec![
        dir("empty"),
        file("lean-toolchain", b"Lean\n"),
        dir("src"),
        file("src/Main.lean", b"def n := 1\n"),
        file("src/zero", b""),
    ];
    let tree = SourceTree::new(entries.clone()).unwrap();
    let canonical = tree.canonical_bytes().unwrap();
    assert_eq!(SourceTree::from_canonical(&canonical).unwrap(), tree);
    let digest = tree.digest().unwrap();
    assert_eq!(
        digest,
        "840db60e3934210ec7d75cea24620d0c5fa42c3358895bafddac873eabaa4b58"
    );
    let mut noncanonical = canonical;
    noncanonical.push(b'\n');
    assert!(SourceTree::from_canonical(&noncanonical).is_err());
    let mut changed = entries.clone();
    changed.remove(0);
    assert_ne!(SourceTree::new(changed).unwrap().digest().unwrap(), digest);
    let mut changed = entries.clone();
    changed[3] = file("src/Main.lean", b"def n := 2\n");
    assert_ne!(SourceTree::new(changed).unwrap().digest().unwrap(), digest);
    let mut changed = entries;
    if let Entry::File { mode, .. } = &mut changed[3] {
        *mode = 0o755;
    }
    assert_ne!(SourceTree::new(changed).unwrap().digest().unwrap(), digest);
    assert!(SourceTree::new(vec![]).is_ok());
}

#[test]
fn source_tree_refuses_nonportable_paths_and_inconsistent_ancestors() {
    for name in [
        "",
        "/absolute",
        ".",
        "a/../b",
        "a//b",
        "a/",
        "a\\b",
        "a\n",
        ".git",
        ".lake",
        "a/.git/config",
        "a/.LAKE/build",
        ".wh.file",
    ] {
        assert!(SourceTree::new(vec![file(name, b"x")]).is_err(), "{name:?}");
    }
    assert!(SourceTree::new(vec![dir("a"), dir("a")]).is_err());
    assert!(SourceTree::new(vec![dir("z"), dir("a")]).is_err());
    assert!(SourceTree::new(vec![file("a/b", b"x")]).is_err());
    assert!(SourceTree::new(vec![file("a", b"x"), file("a/b", b"y")]).is_err());
    // Portable UTF-8 paths keep their exact names and every directory is explicitly present.
    assert!(SourceTree::new(vec![dir("docs"), file("docs/é.lean", b"x")]).is_ok());
}

#[test]
fn source_tree_refuses_unsupported_modes_or_file_digests() {
    let mut wrong = file("run", b"x");
    if let Entry::File { mode, .. } = &mut wrong {
        *mode = 0o600;
    }
    assert!(SourceTree::new(vec![wrong]).is_err());
    assert!(
        SourceTree::new(vec![Entry::Directory {
            path: "dir".into(),
            mode: 0o700
        }])
        .is_err()
    );
    let mut wrong = file("run", b"x");
    if let Entry::File { sha256, .. } = &mut wrong {
        *sha256 = "not a sha256".into();
    }
    assert!(SourceTree::new(vec![wrong]).is_err());
    let mut wrong = file("zero", b"");
    if let Entry::File { sha256, .. } = &mut wrong {
        *sha256 = "1".repeat(64);
    }
    assert!(SourceTree::new(vec![wrong]).is_err());
}

#[test]
fn source_budget_bounds_per_file_total_count_and_metadata() {
    let mut budget = SourceTreeBudget::default();
    assert!(budget.reserve("large", (64 << 20) + 1).is_err());
    for _ in 0..8 {
        budget.reserve("f", 64 << 20).unwrap();
    }
    assert!(budget.reserve("extra", 1).is_err());
    let mut count = SourceTreeBudget::default();
    for _ in 0..65_536 {
        count.reserve("f", 0).unwrap();
    }
    assert!(count.reserve("extra", 0).is_err());
    let mut metadata = SourceTreeBudget::default();
    let long = std::iter::repeat_n("x".repeat(255), 16)
        .collect::<Vec<_>>()
        .join("/");
    assert_eq!(long.len(), 4095);
    let mut accepted = 0;
    while metadata.reserve(&long, 0).is_ok() {
        accepted += 1;
    }
    assert!(
        accepted > 0 && accepted < 65_536,
        "metadata must limit before entry count"
    );
}
