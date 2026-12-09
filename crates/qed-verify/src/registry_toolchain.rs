//! Inventory the import parts and tool executables of a frozen Lean release.
//!
//! The trusted release adapter must establish provenance, the distribution
//! archive digest, platform, and exact extraction into a frozen root. This
//! capture measures installed bytes; it does not authenticate the release,
//! check its compiled modules, or authorize them for use. Capture once per
//! immutable image/release generation, never on the per-proof path.

use std::collections::BTreeMap;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context as _, ensure};
use qed_core::package::{ImportPart, PartKind, Platform, ToolchainManifest, ToolchainModuleParts};
use sha2::{Digest, Sha256};

// Match the initial core manifest's module and module-name bounds. Additional
// limits bound filesystem work independently of the resulting JSON descriptor.
const MAX_MODULES: usize = 32_768;
const MAX_NAME_BYTES: usize = 512;
const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 262_144;
const MAX_PART_BYTES: u64 = 1 << 30;
const MAX_TOOL_BYTES: u64 = 128 << 20;
const MAX_TOTAL_BYTES: u64 = 16 << 30;

const PARTS: [(PartKind, &str); 5] = [
    (PartKind::Olean, ".olean"),
    (PartKind::OleanServer, ".olean.server"),
    (PartKind::OleanPrivate, ".olean.private"),
    (PartKind::IrSig, ".ir.sig"),
    (PartKind::Ir, ".ir"),
];

struct Budget {
    entries_left: usize,
    bytes_left: u64,
}

impl Budget {
    fn entry(&mut self) -> anyhow::Result<()> {
        ensure!(
            self.entries_left > 0,
            "toolchain inventory exceeds its entry limit"
        );
        self.entries_left -= 1;
        Ok(())
    }

    fn bytes(&mut self, bytes: u64) -> anyhow::Result<()> {
        ensure!(
            bytes <= self.bytes_left,
            "toolchain inventory exceeds its byte limit"
        );
        self.bytes_left -= bytes;
        Ok(())
    }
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

fn canonical(path: &Path) -> anyhow::Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize()? == path,
        "toolchain entry is not a canonical path: {}",
        path.display()
    );
    Ok(())
}

fn unchanged(path: &Path, expected: &Metadata, file: &File) -> anyhow::Result<()> {
    ensure!(
        identity(&file.metadata()?) == identity(expected)
            && identity(&path.symlink_metadata()?) == identity(expected),
        "toolchain entry changed during capture: {}",
        path.display()
    );
    canonical(path)
}

fn directory(path: &Path) -> anyhow::Result<(Metadata, File)> {
    canonical(path)?;
    let expected = path.symlink_metadata()?;
    ensure!(
        expected.is_dir(),
        "toolchain entry is not a directory: {}",
        path.display()
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open toolchain directory {}", path.display()))?;
    unchanged(path, &expected, &file)?;
    Ok((expected, file))
}

fn regular(path: &Path, expected: &Metadata, limit: u64) -> anyhow::Result<()> {
    ensure!(
        expected.is_file() && expected.nlink() == 1 && (1..=limit).contains(&expected.len()),
        "toolchain entry must be an unlinked, nonempty bounded regular file: {}",
        path.display()
    );
    canonical(path)
}

fn file_sha256(
    path: &Path,
    expected: &Metadata,
    limit: u64,
    budget: &mut Budget,
) -> anyhow::Result<String> {
    regular(path, expected, limit)?;
    budget.bytes(expected.len())?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open toolchain file {}", path.display()))?;
    unchanged(path, expected, &file)?;
    // Never read beyond its reserved length, even if a writer violates the
    // frozen-root contract. The descriptor/path stat checks catch changes.
    let mut reader = (&file).take(expected.len());
    let mut digest = Sha256::new();
    let mut actual = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        actual += count as u64;
        digest.update(&buf[..count]);
    }
    ensure!(
        actual == expected.len(),
        "toolchain entry length changed during capture: {}",
        path.display()
    );
    unchanged(path, expected, &file)?;
    Ok(hex::encode(digest.finalize()))
}

fn tool_sha256(path: &Path, budget: &mut Budget) -> anyhow::Result<String> {
    budget.entry()?;
    let expected = path.symlink_metadata()?;
    ensure!(
        expected.mode() & 0o111 != 0,
        "toolchain binary is not executable: {}",
        path.display()
    );
    file_sha256(path, &expected, MAX_TOOL_BYTES, budget)
}

// A module path uses one identifier per directory/file component. A dot in a
// filesystem component is not a Lean namespace separator; accepting it would
// alias a different canonical module path.
fn module_component(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_'".contains(&b))
}

fn module_name(prefix: &str, component: &str) -> anyhow::Result<String> {
    ensure!(
        module_component(component),
        "noncanonical toolchain module component {component:?}"
    );
    let length = prefix
        .len()
        .saturating_add(component.len())
        .saturating_add(usize::from(!prefix.is_empty()));
    ensure!(
        length <= MAX_NAME_BYTES,
        "toolchain module name exceeds its length limit"
    );
    Ok(if prefix.is_empty() {
        component.into()
    } else {
        format!("{prefix}.{component}")
    })
}

fn native_library(name: &str) -> bool {
    [".a", ".so", ".dylib"].iter().any(|suffix| {
        name.strip_suffix(suffix).is_some_and(|stem| {
            stem.starts_with("lib")
                && stem.len() > 3
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
    })
}

#[derive(Default)]
struct ModuleFiles {
    parts: BTreeMap<PartKind, String>,
    editor_metadata: bool,
}

fn module_entry(
    modules: &mut BTreeMap<String, ModuleFiles>,
    name: String,
) -> anyhow::Result<&mut ModuleFiles> {
    ensure!(
        modules.contains_key(&name) || modules.len() < MAX_MODULES,
        "too many installed toolchain modules"
    );
    Ok(modules.entry(name).or_default())
}

fn scan(
    path: &Path,
    prefix: &str,
    depth: usize,
    budget: &mut Budget,
    modules: &mut BTreeMap<String, ModuleFiles>,
) -> anyhow::Result<()> {
    ensure!(
        depth <= MAX_DEPTH,
        "toolchain module path nesting exceeds its limit"
    );
    let (expected, opened) = directory(path)?;
    for entry in std::fs::read_dir(path)? {
        budget.entry()?;
        let entry = entry?;
        let child = entry.path();
        let name = entry.file_name();
        let name = name.to_str().context("toolchain path is not UTF-8")?;
        let metadata = child.symlink_metadata()?;
        if metadata.is_dir() {
            let nested = module_name(prefix, name)?;
            scan(&child, &nested, depth + 1, budget, modules)?;
            continue;
        }
        // Refuse links, special files and oversized entries, including metadata
        // and libraries that do not contribute import-part hashes.
        regular(&child, &metadata, MAX_PART_BYTES)?;
        if let Some((kind, stem)) = PARTS
            .iter()
            .find_map(|(kind, suffix)| name.strip_suffix(suffix).map(|stem| (*kind, stem)))
        {
            let module = module_name(prefix, stem)?;
            let files = module_entry(modules, module)?;
            ensure!(
                !files.parts.contains_key(&kind),
                "repeated toolchain import part"
            );
            let sha = file_sha256(&child, &metadata, MAX_PART_BYTES, budget)?;
            files.parts.insert(kind, sha);
        } else if let Some(stem) = name.strip_suffix(".ilean") {
            // Editor metadata is not a compiled import part. Every such path
            // still names a module in the selected installed part inventory.
            let module = module_name(prefix, stem)?;
            let files = module_entry(modules, module)?;
            ensure!(!files.editor_metadata, "repeated toolchain editor metadata");
            files.editor_metadata = true;
        } else {
            // Stock Unix releases place native libraries at lib/lean's root.
            // Their archive provenance is separate from this import roster.
            ensure!(
                prefix.is_empty() && native_library(name),
                "unassigned toolchain entry: {}",
                child.display()
            );
        }
    }
    unchanged(path, &expected, &opened)
}

/// Capture the exact complete import roster and both tool executable hashes
/// from a trusted, canonical frozen release root. `distribution_sha256`,
/// release and platform come from the independently qualified release adapter;
/// this reader has no archive or image authority. The initial Unix inventory
/// recognizes the ordinary `.olean` and the five split part suffixes. `.ilean`
/// and root native library files are checked as regular entries but are not
/// import parts. All other entries are outside this profile.
///
/// Bounds: 32,768 modules, 262,144 entries, 512-byte module names, depth 64,
/// 1 GiB per part, 128 MiB per executable, 16 GiB total hashed bytes. Per-file
/// identity comparisons do not establish a global snapshot; all writers must
/// already be stopped. Run this synchronous capture on a blocking task once
/// per pinned release image, then use its canonical descriptor and digest.
pub fn capture(
    root: &Path,
    release: &str,
    platform: Platform,
    distribution_sha256: &str,
) -> anyhow::Result<ToolchainManifest> {
    ensure!(
        qed_core::module::is_sha256(distribution_sha256),
        "invalid distribution SHA-256"
    );
    let (root_metadata, root_file) = directory(root)?;
    let mut budget = Budget {
        entries_left: MAX_ENTRIES,
        bytes_left: MAX_TOTAL_BYTES,
    };
    let bin = root.join("bin");
    let (bin_metadata, bin_file) = directory(&bin)?;
    let lean = tool_sha256(&bin.join("lean"), &mut budget)?;
    let lake = tool_sha256(&bin.join("lake"), &mut budget)?;
    unchanged(&bin, &bin_metadata, &bin_file)?;

    let lib = root.join("lib/lean");
    let mut modules = BTreeMap::new();
    scan(&lib, "", 0, &mut budget, &mut modules)?;
    unchanged(root, &root_metadata, &root_file)?;
    let modules = modules
        .into_iter()
        .map(|(module, files)| ToolchainModuleParts {
            module,
            parts: files
                .parts
                .into_iter()
                .map(|(kind, sha256)| ImportPart { kind, sha256 })
                .collect(),
        })
        .collect();
    // Core validates nonempty, strictly sorted unique modules and complete
    // ordinary/split parts, including rejection of editor-only or orphan parts.
    Ok(ToolchainManifest::new(
        release.into(),
        platform,
        distribution_sha256.into(),
        lean,
        lake,
        modules,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_and_byte_limits_are_independent_and_exact() {
        let mut budget = Budget {
            entries_left: 2,
            bytes_left: 3,
        };
        assert!(budget.entry().is_ok());
        assert!(budget.bytes(4).is_err());
        assert!(budget.bytes(3).is_ok());
        assert!(budget.bytes(1).is_err());
        assert!(budget.entry().is_ok());
        assert!(budget.entry().is_err());
    }
}
