//! Bounded ordinary fixture workspace inventory. A real library admission needs the registry's
//! canonical package and import-view evidence; this does not implement admission.
use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 4096;
const MAX_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    path: String,
    mode: u32,
    mtime_s: i64,
    mtime_ns: i64,
    bytes: Option<u64>,
    sha256: Option<String>,
}

fn tree(root: &Path) -> Result<Vec<Entry>> {
    ensure!(root.canonicalize()? == root, "linked fixture workspace");
    let mut pending = vec![root.to_path_buf()];
    let mut out = Vec::new();
    let mut total = 0u64;
    while let Some(path) = pending.pop() {
        ensure!(out.len() < MAX_ENTRIES, "fixture workspace entry limit");
        let m = fs::symlink_metadata(&path)?;
        ensure!(
            m.is_dir() || m.is_file(),
            "unexpected link or special fixture file"
        );
        let (bytes, sha256) = if m.is_file() {
            total = total.saturating_add(m.len());
            ensure!(total <= MAX_BYTES, "fixture workspace byte limit");
            (
                Some(m.len()),
                Some(qed_verify::pipeline::file_sha256(&path)?),
            )
        } else {
            for child in fs::read_dir(&path)? {
                ensure!(
                    out.len() + pending.len() < MAX_ENTRIES,
                    "fixture workspace entry limit"
                );
                pending.push(child?.path());
            }
            (None, None)
        };
        out.push(Entry {
            path: path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF-8 fixture path")?
                .into(),
            mode: m.permissions().mode() & 0o777,
            mtime_s: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            bytes,
            sha256,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

pub struct Package {
    pub root: PathBuf,
    pub inventory: Vec<Entry>,
}

impl Package {
    /// Copy the checked workspace without changing Lake's input/output mtimes. Refuse links and
    /// special files before copying. The copy is outside the run's writable tree and is rehashed.
    pub fn copy(source: &Path, root: PathBuf) -> Result<Self> {
        let mut expected = tree(source)?;
        ensure!(!root.exists(), "sealed fixture destination exists");
        ensure!(
            std::process::Command::new("cp")
                .args(["-a", "--"])
                .arg(source)
                .arg(&root)
                .status()?
                .success(),
            "fixture workspace copy failed"
        );
        ensure!(tree(&root)? == expected, "fixture workspace copy differs");
        // Descendants first. Preserve execute and read permissions, remove all write bits.
        for entry in expected.iter_mut().rev() {
            entry.mode &= !0o222;
            fs::set_permissions(
                root.join(&entry.path),
                fs::Permissions::from_mode(entry.mode),
            )?;
        }
        let package = Self {
            root,
            inventory: expected,
        };
        package.check()?;
        Ok(package)
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            tree(&self.root)? == self.inventory
                && self.inventory.iter().all(|e| e.mode & 0o222 == 0),
            "sealed fixture workspace changed"
        );
        Ok(())
    }

    /// Cleanup only after all steps have exited. The copy has no use beyond this experiment.
    pub fn cleanup_permissions(&self) -> Result<()> {
        for entry in &self.inventory {
            if entry.bytes.is_none() {
                fs::set_permissions(
                    self.root.join(&entry.path),
                    fs::Permissions::from_mode(entry.mode | 0o200),
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_copy_preserves_exact_bytes_and_mtimes_and_rejects_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().canonicalize()?;
        let source = parent.join("source");
        fs::create_dir_all(source.join(".lake/build/lib"))?;
        fs::write(source.join("Proof.lean"), b"theorem p : True := trivial\n")?;
        fs::write(
            source.join(".lake/build/lib/A.olean"),
            b"ordinary module bytes",
        )?;
        let sealed = Package::copy(&source, parent.join("sealed"))?;
        sealed.check()?;
        fs::set_permissions(
            sealed.root.join("Proof.lean"),
            fs::Permissions::from_mode(0o644),
        )?;
        fs::write(sealed.root.join("Proof.lean"), b"changed")?;
        assert!(sealed.check().is_err());
        sealed.cleanup_permissions()?;
        Ok(())
    }
}
