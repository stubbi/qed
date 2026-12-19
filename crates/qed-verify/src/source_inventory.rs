//! Held inventory of a trusted-side, frozen source mount. The caller must stage the complete
//! source and stop every writer before capture, and retain the exact frozen tree for the build.
//! This helper refuses unsupported entries instead of hiding or normalizing them. It cannot
//! establish that the source belongs to a repository or that its distribution is authorized.

use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context as _, ensure};
use qed_core::package::{SourceTree, SourceTreeBudget, SourceTreeEntry};
use sha2::{Digest, Sha256};

fn mode(m: &Metadata) -> u32 {
    m.mode() & 0o7777
}

fn identity(m: &Metadata) -> (u64, u64, u64, u64, u32, i64, i64, i64, i64) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.nlink(),
        m.mode(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}

fn canonical_path(path: &Path) -> anyhow::Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize()? == path,
        "source entry is not a canonical path: {}",
        path.display()
    );
    Ok(())
}

/// Compare both the opened descriptor and the path to the expected regular file or directory.
/// A link anywhere in its path is refused. The frozen-copy contract remains required: these
/// checks do not freeze a filesystem or establish a snapshot across unrelated file reads.
fn unchanged(path: &Path, expected: &Metadata, file: &File) -> anyhow::Result<()> {
    let opened = file.metadata()?;
    let current = path.symlink_metadata()?;
    ensure!(
        identity(&opened) == identity(expected) && identity(&current) == identity(expected),
        "source entry changed during capture: {}",
        path.display()
    );
    canonical_path(path)
}

fn directory(path: &Path, expected: &Metadata) -> anyhow::Result<File> {
    ensure!(
        expected.is_dir() && mode(expected) == 0o755,
        "source directory must have normalized mode 0755: {}",
        path.display()
    );
    canonical_path(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open source directory {}", path.display()))?;
    unchanged(path, expected, &file)?;
    Ok(file)
}

fn file_sha256(path: &Path, expected: &Metadata) -> anyhow::Result<String> {
    ensure!(
        expected.is_file() && expected.nlink() == 1 && matches!(mode(expected), 0o644 | 0o755),
        "source file must be regular, unlinked and mode 0644 or 0755: {}",
        path.display()
    );
    canonical_path(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open source file {}", path.display()))?;
    unchanged(path, expected, &file)?;
    // Reserve the expected size before opening (by the shared descriptor budget). Empty files
    // are valid and hash to the SHA-256 of no bytes. Never read beyond the reserved length.
    let mut reader = (&file).take(expected.len());
    let mut hash = Sha256::new();
    let mut actual = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        actual += n as u64;
        hash.update(&buf[..n]);
    }
    ensure!(
        actual == expected.len(),
        "source file length changed during capture: {}",
        path.display()
    );
    unchanged(path, expected, &file)?;
    Ok(hex::encode(hash.finalize()))
}

/// Inventory every file and directory below the canonical, frozen source root. The root and all
/// child directories must already have mode 0755; regular source files must already have mode
/// 0644 or 0755. Symbolic links, hard-linked files, special files, nonportable paths, `.git` and
/// `.lake` components are refused. The shared descriptor limits bound directory entries, paths,
/// file bytes and retained metadata before each file read. This synchronous operation belongs on
/// a blocking task when integrated. It reads no version-control metadata and stages nothing.
pub fn capture_source_tree(root: &Path) -> anyhow::Result<SourceTree> {
    capture_source(root, false)
}

/// A Git checkout has one code-owned Git metadata directory at its root. For a
/// registry producer inventory the checked-out source without that directory;
/// every other entry is still measured or refused by the normal inventory.
pub(crate) fn capture_checkout_source(
    root: &Path,
    repository_root: bool,
) -> anyhow::Result<SourceTree> {
    capture_source(root, repository_root)
}

fn capture_source(root: &Path, omit_git: bool) -> anyhow::Result<SourceTree> {
    canonical_path(root)?;
    let initial = root.symlink_metadata()?;
    let mut pending = vec![(root.to_path_buf(), initial)];
    let mut entries = Vec::new();
    let mut budget = SourceTreeBudget::default();
    while let Some((dir, expected)) = pending.pop() {
        let opened = directory(&dir, &expected)?;
        // Iterate lazily. Even a directory with many entries never gets an unbounded listing.
        for item in std::fs::read_dir(&dir)? {
            let path = item?.path();
            let relative = path
                .strip_prefix(root)
                .context("source entry is outside the root")?;
            let name = relative.to_str().context("source path is not UTF-8")?;
            let metadata = path.symlink_metadata()?;
            if omit_git && name == ".git" {
                ensure!(
                    metadata.is_dir(),
                    "checkout Git metadata is not a plain directory"
                );
                canonical_path(&path)?;
                continue;
            }
            if metadata.is_dir() {
                budget.reserve(name, 0)?;
                ensure!(
                    mode(&metadata) == 0o755,
                    "source directory must have normalized mode 0755: {}",
                    path.display()
                );
                canonical_path(&path)?;
                entries.push(SourceTreeEntry::Directory {
                    path: name.into(),
                    mode: 0o755,
                });
                pending.push((path, metadata));
            } else {
                ensure!(
                    metadata.is_file(),
                    "source entry is not a regular file or directory: {}",
                    path.display()
                );
                budget.reserve(name, metadata.len())?;
                let sha256 = file_sha256(&path, &metadata)?;
                entries.push(SourceTreeEntry::File {
                    path: name.into(),
                    mode: mode(&metadata),
                    bytes: metadata.len(),
                    sha256,
                });
            }
        }
        unchanged(&dir, &expected, &opened)?;
    }
    entries.sort_unstable_by(|a, b| a.path().cmp(b.path()));
    Ok(SourceTree::new(entries)?)
}

/// Copy only the selected canonical source inventory into a new private tree.
/// The ordinary fetched checkout stays unchanged if registry preparation fails.
pub(crate) fn copy_selected_source(
    from: &Path,
    to: &Path,
    tree: &SourceTree,
) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    tree.validate()?;
    canonical_path(from)?;
    std::fs::create_dir(to)?;
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))?;
    for entry in &tree.entries {
        match entry {
            SourceTreeEntry::Directory { path, mode } => {
                let out = to.join(path);
                std::fs::create_dir(&out)?;
                std::fs::set_permissions(out, std::fs::Permissions::from_mode(*mode))?;
            }
            SourceTreeEntry::File {
                path,
                mode,
                bytes,
                sha256,
            } => {
                let original = from.join(path);
                let raw = crate::lake_capture::read_frozen_report(&original, from, *bytes)?;
                ensure!(
                    raw.len() as u64 == *bytes && qed_core::sha256_hex(&raw) == *sha256,
                    "checked-out source differs during registry staging"
                );
                let out = to.join(path);
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&out)?
                    .write_all(&raw)?;
                std::fs::set_permissions(out, std::fs::Permissions::from_mode(*mode))?;
            }
        }
    }
    verify_source_tree(to, tree)
}

/// Measure the frozen mount again and require exact equality to the selected descriptor.
/// This verifies the named files, bytes, modes, directories and absence of additional entries;
/// it does not verify the descriptor's provenance or any Lean declaration.
pub fn verify_source_tree(root: &Path, expected: &SourceTree) -> anyhow::Result<()> {
    expected.validate()?;
    ensure!(
        &capture_source_tree(root)? == expected,
        "frozen source tree differs from the selected descriptor"
    );
    Ok(())
}
