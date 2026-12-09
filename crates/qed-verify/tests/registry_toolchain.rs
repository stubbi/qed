use qed_core::package::{ImportPart, PartKind, Platform, ToolchainModuleParts};
use qed_verify::registry_toolchain::capture;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const RELEASE: &str = "leanprover/lean4:v4.33.1";

fn platform() -> Platform {
    Platform {
        os: "linux".into(),
        architecture: "amd64".into(),
        variant: String::new(),
    }
}

fn fixture(root: &Path) -> PathBuf {
    let root = root.join("release");
    fs::create_dir_all(root.join("bin")).unwrap();
    for bin in ["lean", "lake"] {
        let path = root.join("bin").join(bin);
        fs::write(&path, bin.as_bytes()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let lib = root.join("lib/lean");
    fs::create_dir_all(lib.join("Lean")).unwrap();
    fs::write(lib.join("Init.olean"), b"ordinary part").unwrap();
    for suffix in ["olean", "olean.server", "olean.private", "ir.sig", "ir"] {
        fs::write(lib.join(format!("Lean/Sub.{suffix}")), suffix.as_bytes()).unwrap();
    }
    fs::write(lib.join("Lean/Sub.ilean"), b"editor metadata").unwrap();
    fs::write(
        lib.join("libleanshared.so"),
        b"native library, not an import part",
    )
    .unwrap();
    root
}

fn capture_fixture(root: &Path) -> anyhow::Result<qed_core::package::ToolchainManifest> {
    capture(root, RELEASE, platform(), &"a".repeat(64))
}

#[test]
fn canonical_inventory_hashes_all_parts_and_both_tool_binaries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(&tmp.path().canonicalize().unwrap());
    let manifest = capture_fixture(&root).unwrap();
    assert_eq!(manifest.release(), RELEASE);
    assert_eq!(manifest.platform(), &platform());
    assert_eq!(manifest.distribution_sha256(), "a".repeat(64));
    assert_eq!(manifest.lean_sha256(), qed_core::sha256_hex(b"lean"));
    assert_eq!(manifest.lake_sha256(), qed_core::sha256_hex(b"lake"));
    let expected = [
        ToolchainModuleParts {
            module: "Init".into(),
            parts: vec![ImportPart {
                kind: PartKind::Olean,
                sha256: qed_core::sha256_hex(b"ordinary part"),
            }],
        },
        ToolchainModuleParts {
            module: "Lean.Sub".into(),
            parts: [
                (PartKind::Olean, "olean"),
                (PartKind::OleanServer, "olean.server"),
                (PartKind::OleanPrivate, "olean.private"),
                (PartKind::IrSig, "ir.sig"),
                (PartKind::Ir, "ir"),
            ]
            .into_iter()
            .map(|(kind, bytes)| ImportPart {
                kind,
                sha256: qed_core::sha256_hex(bytes.as_bytes()),
            })
            .collect(),
        },
    ];
    assert_eq!(manifest.modules(), &expected);
    assert_eq!(manifest.roots(), ["Init", "Lean"]);
    assert_eq!(
        qed_core::package::ToolchainManifest::from_canonical(&manifest.canonical_bytes().unwrap())
            .unwrap(),
        manifest
    );
    fs::write(root.join("lib/lean/Lean/Sub.ir.sig"), b"changed").unwrap();
    let second = capture_fixture(&root).unwrap();
    assert_ne!(second.digest().unwrap(), manifest.digest().unwrap());
    assert_ne!(
        second.modules()[1].parts[3].sha256,
        manifest.modules()[1].parts[3].sha256
    );
}

#[test]
fn incomplete_or_unassigned_import_parts_and_ambiguous_paths_are_refused() {
    let cases = [
        ("missing", None),
        ("orphan", Some("Orphan.ir")),
        ("unknown-part", Some("Init.olean.extra")),
        ("dot-alias", Some("Lean.Sub.olean")),
        ("unassigned-editor", Some("Orphan.ilean")),
        ("unknown-file", Some("unassigned.bin")),
    ];
    for (name, file) in cases {
        let temp = tempfile::tempdir().unwrap();
        let root = fixture(&temp.path().canonicalize().unwrap());
        if let Some(file) = file {
            fs::write(root.join("lib/lean").join(file), b"fixture").unwrap();
        } else {
            fs::remove_file(root.join("lib/lean/Lean/Sub.olean.private")).unwrap();
        }
        assert!(capture_fixture(&root).is_err(), "{name}");
    }
}

#[test]
fn only_canonical_unlinked_regular_files_and_executable_tools_are_measured() {
    for mode in [
        "part-symlink",
        "part-hardlink",
        "directory-link",
        "tool-symlink",
        "tool-not-executable",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = fixture(&temp.path().canonicalize().unwrap());
        match mode {
            "part-symlink" => {
                fs::remove_file(root.join("lib/lean/Init.olean")).unwrap();
                symlink(
                    root.join("lib/lean/Lean/Sub.olean"),
                    root.join("lib/lean/Init.olean"),
                )
                .unwrap();
            }
            "part-hardlink" => {
                fs::hard_link(
                    root.join("lib/lean/Init.olean"),
                    root.join("lib/lean/Copy.olean"),
                )
                .unwrap();
            }
            "directory-link" => {
                symlink(root.join("lib/lean/Lean"), root.join("lib/lean/Other")).unwrap();
            }
            "tool-symlink" => {
                fs::remove_file(root.join("bin/lake")).unwrap();
                symlink(root.join("bin/lean"), root.join("bin/lake")).unwrap();
            }
            "tool-not-executable" => {
                fs::set_permissions(root.join("bin/lake"), fs::Permissions::from_mode(0o644))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert!(capture_fixture(&root).is_err(), "{mode}");
    }
}

#[test]
fn oversized_or_empty_import_file_is_refused_before_hashing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(&tmp.path().canonicalize().unwrap());
    let file = fs::File::create(root.join("lib/lean/Init.olean")).unwrap();
    assert!(capture_fixture(&root).is_err());
    // A sparse fixture touches no real gigabyte-sized data. This must fail at stat,
    // before the bounded reader starts hashing the part.
    file.set_len((1 << 30) + 1).unwrap();
    assert!(capture_fixture(&root).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn native_release_archive_and_installed_import_inventory_are_measured() {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::time::Instant;
    let Some(root) = std::env::var_os("QED_NATIVE_LEAN") else {
        eprintln!("QED_NATIVE_LEAN not set; skipped stock toolchain capture");
        return;
    };
    let archive = PathBuf::from(
        std::env::var_os("QED_NATIVE_LEAN_ARCHIVE")
            .expect("set path to retained exact Lean 4.33.1 archive"),
    );
    let archival_sha = "88c45aad985b5d2a8d925fe10bd1296bd35f66f408480ab182d3facccd065a9d";
    let started = Instant::now();
    let mut archive = fs::File::open(archive).unwrap();
    let size = archive.metadata().unwrap().len();
    assert_eq!(size, 556491708);
    let mut hash = Sha256::new();
    let mut buf = [0u8; 1 << 16];
    let mut read = 0;
    loop {
        let n = archive.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        read += n as u64;
        assert!(read <= size);
        hash.update(&buf[..n]);
    }
    assert_eq!(read, size);
    assert_eq!(hex::encode(hash.finalize()), archival_sha);
    eprintln!(
        "retained distribution archive SHA-256 verified in {:.3}s",
        started.elapsed().as_secs_f64()
    );
    let started = Instant::now();
    let root = PathBuf::from(root).canonicalize().unwrap();
    let manifest = capture(
        &root,
        RELEASE,
        Platform {
            os: "darwin".into(),
            architecture: "aarch64".into(),
            variant: String::new(),
        },
        archival_sha,
    )
    .unwrap();
    assert_eq!(manifest.modules().len(), 2485);
    assert_eq!(
        manifest
            .modules()
            .iter()
            .map(|m| m.parts.len())
            .sum::<usize>(),
        12417
    );
    assert_eq!(
        manifest
            .modules()
            .iter()
            .filter(|m| m.parts.len() == 1)
            .map(|m| m.module.as_str())
            .collect::<Vec<_>>(),
        ["LeanChecker", "Leanc"]
    );
    assert_eq!(
        manifest.roots(),
        [
            "Init",
            "Lake",
            "LakeMain",
            "Lean",
            "LeanChecker",
            "LeanIR",
            "Leanc",
            "Std"
        ]
    );
    let bytes = manifest.canonical_bytes().unwrap();
    assert_eq!(
        qed_core::package::ToolchainManifest::from_canonical(&bytes).unwrap(),
        manifest
    );
    // Independent Python hashlib/canonical ASCII JSON measurement of this exact release.
    assert_eq!(bytes.len(), 1_314_047);
    assert_eq!(
        manifest.digest().unwrap(),
        "8a55754f8d5db29f07a0f2ecc5b468b7f601ef5a3e3ae424fa99837c218e3a9a"
    );
    assert_eq!(
        manifest.lean_sha256(),
        "1b370cfcbf44e80d1b004ab1b1ab9a4c73951f9f7c242140bcff9bc577576554"
    );
    assert_eq!(
        manifest.lake_sha256(),
        "58261a1a2fa1a362376c71e02ca854a093e71cc5e6ea64b287a931cb2565273d"
    );
    eprintln!(
        "native exact toolchain inventory: {} modules, {} parts, {} canonical bytes, manifest SHA-256 {}, lean {}, lake {}, {:.3}s",
        manifest.modules().len(),
        manifest
            .modules()
            .iter()
            .map(|m| m.parts.len())
            .sum::<usize>(),
        bytes.len(),
        manifest.digest().unwrap(),
        manifest.lean_sha256(),
        manifest.lake_sha256(),
        started.elapsed().as_secs_f64()
    );
}
