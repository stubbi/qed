use qed_core::package::SourceTreeEntry as Entry;
use qed_verify::source_inventory::{capture_source_tree, verify_source_tree};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}
fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("source");
        fs::create_dir(&root).unwrap();
        mode(&root, 0o755);
        for name in ["src", "empty"] {
            let d = root.join(name);
            fs::create_dir(&d).unwrap();
            mode(&d, 0o755);
        }
        for (name, raw, bits) in [
            ("src/Main.lean", b"def n := 1\n".as_slice(), 0o644),
            ("lean-toolchain", b"Lean\n".as_slice(), 0o644),
            ("src/zero", b"".as_slice(), 0o755),
        ] {
            let p = root.join(name);
            fs::write(&p, raw).unwrap();
            mode(&p, bits);
        }
        Self { _tmp: tmp, root }
    }
}

#[test]
fn captures_all_frozen_source_paths_bytes_and_modes() {
    let f = Fixture::new();
    let tree = capture_source_tree(&f.root).unwrap();
    assert_eq!(
        tree.entries,
        vec![
            Entry::Directory {
                path: "empty".into(),
                mode: 0o755
            },
            Entry::File {
                path: "lean-toolchain".into(),
                mode: 0o644,
                bytes: 5,
                sha256: qed_core::sha256_hex(b"Lean\n")
            },
            Entry::Directory {
                path: "src".into(),
                mode: 0o755
            },
            Entry::File {
                path: "src/Main.lean".into(),
                mode: 0o644,
                bytes: 11,
                sha256: qed_core::sha256_hex(b"def n := 1\n")
            },
            Entry::File {
                path: "src/zero".into(),
                mode: 0o755,
                bytes: 0,
                sha256: qed_core::sha256_hex(b"")
            },
        ]
    );
    verify_source_tree(&f.root, &tree).unwrap();
    let additional = f.root.join("additional");
    fs::create_dir(&additional).unwrap();
    mode(&additional, 0o755);
    assert!(verify_source_tree(&f.root, &tree).is_err());
    fs::remove_dir(&additional).unwrap();
    verify_source_tree(&f.root, &tree).unwrap();
    fs::write(f.root.join("src/Main.lean"), b"def n := 2\n").unwrap();
    assert!(verify_source_tree(&f.root, &tree).is_err());
}

#[test]
fn refuses_wrong_modes_links_and_unstaged_directory_components() {
    let f = Fixture::new();
    mode(&f.root.join("src/Main.lean"), 0o600);
    assert!(capture_source_tree(&f.root).is_err());
    let f = Fixture::new();
    mode(&f.root.join("empty"), 0o700);
    assert!(capture_source_tree(&f.root).is_err());
    let f = Fixture::new();
    symlink("Main.lean", f.root.join("src/alias.lean")).unwrap();
    assert!(capture_source_tree(&f.root).is_err());
    let f = Fixture::new();
    fs::hard_link(f.root.join("src/Main.lean"), f.root.join("src/linked.lean")).unwrap();
    assert!(capture_source_tree(&f.root).is_err());
    for name in [".git", "src/.lake"] {
        let f = Fixture::new();
        fs::create_dir(f.root.join(name)).unwrap();
        assert!(
            capture_source_tree(&f.root).is_err(),
            "must reject, never skip {name}"
        );
    }
}

#[test]
fn refuses_a_source_file_above_the_cap_before_reading_it() {
    let f = Fixture::new();
    fs::OpenOptions::new()
        .write(true)
        .open(f.root.join("src/Main.lean"))
        .unwrap()
        .set_len((64 << 20) + 1)
        .unwrap();
    let err = capture_source_tree(&f.root).unwrap_err();
    assert!(format!("{err:#}").contains("file exceeds the byte limit"));
}

#[test]
fn native_git_source_fixture_has_the_independent_source_tree_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    mode(&root, 0o755);
    let base = root.join("Base");
    fs::create_dir(&base).unwrap();
    mode(&base, 0o755);
    for (name, bytes) in [
        (
            "Base/Core.lean",
            include_bytes!("fixtures/source-tree/base/Base/Core.lean").as_slice(),
        ),
        (
            "Base/Unused.lean",
            include_bytes!("fixtures/source-tree/base/Base/Unused.lean").as_slice(),
        ),
        (
            "lakefile.toml",
            include_bytes!("fixtures/source-tree/base/lakefile.toml").as_slice(),
        ),
        (
            "lean-toolchain",
            include_bytes!("fixtures/source-tree/base/lean-toolchain").as_slice(),
        ),
    ] {
        let path = root.join(name);
        fs::write(&path, bytes).unwrap();
        mode(&path, 0o644);
    }
    let tree = capture_source_tree(&root).unwrap();
    assert_eq!(tree.entries.len(), 5);
    assert_eq!(
        tree.digest().unwrap(),
        "d7d2e0450e7672545dc38a40b586be6378b664b8b701f83beefa0d43f4e7709c"
    );
    verify_source_tree(&root, &tree).unwrap();
}
