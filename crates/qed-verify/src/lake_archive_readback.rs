//! Run the pinned stock leantar reader over exact frozen archives in a separate
//! offline Job. Only its private restoration directory is writable. The trusted
//! side measures the resulting roster, not an archive-supplied manifest.

use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use qed_core::package::{
    ARCHIVE_READBACK_SCHEMA, ArchiveReadback, ArchiveReadbackRecord, LakeTransport, RestoredFile,
};
use serde::Serialize;

use crate::{
    lake_capture::{CapturedModule, read_frozen_report},
    local::Command,
};

const MAX_FILE: u64 = 64 << 20;
const MAX_ARCHIVE: u64 = 16 << 20;
const MAX_TOTAL: u64 = 512 << 20;
const MAX_TRACE: u64 = 16 << 10;
const MAX_ENTRIES: usize = 128;

#[derive(Serialize)]
struct RestoreInput {
    file: PathBuf,
    base: [PathBuf; 2],
    hash: String,
}

pub(super) struct RestorePlan {
    pub root: PathBuf,
    pub control: PathBuf,
    pub cache: PathBuf,
    pub leantar: PathBuf,
}

impl RestorePlan {
    pub fn prepare(
        area: &Path,
        cache: &Path,
        toolchain: &Path,
        transport: &LakeTransport,
    ) -> anyhow::Result<Self> {
        ensure!(
            (1..=16).contains(&transport.archives.len()),
            "archive restoration roster outside its bound"
        );
        let cache = cache.join("artifacts");
        crate::package_build::directory(&cache)?;
        let root = area.join("archive-restored");
        let control = area.join("archive-control");
        fs::create_dir(&root)?;
        fs::create_dir(&control)?;
        let mut inputs = Vec::new();
        for (index, archive) in transport.archives.iter().enumerate() {
            let file = cache.join(format!("{}.ltar", archive.lake_hash));
            let raw = read_frozen_report(&file, &cache, MAX_ARCHIVE)?;
            ensure!(
                raw.len() as u64 == archive.bytes && qed_core::sha256_hex(&raw) == archive.sha256,
                "archive bytes differ before restoration"
            );
            let target = root.join(index.to_string());
            let bases = [
                target.join(".lake/build/lib/lean"),
                target.join(".lake/build/ir"),
            ];
            for base in &bases {
                fs::create_dir_all(base)?;
            }
            inputs.push(RestoreInput {
                file,
                base: bases,
                hash: archive.input_hash.clone(),
            });
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(control.join("inputs.json"))?
            .write_all(&serde_json::to_vec(&inputs)?)?;
        let leantar = toolchain.join("bin/leantar");
        ensure!(
            leantar.symlink_metadata()?.is_file() && leantar.canonicalize()? == leantar,
            "pinned leantar executable unavailable"
        );
        Ok(Self {
            root,
            control,
            cache,
            leantar,
        })
    }

    pub fn bind_command(&self, mut command: Command) -> Command {
        command.argv = vec![
            "/bin/sh".into(),
            "-c".into(),
            "exec \"$1\" --jobs 1 -f -x -j - < \"$2\"".into(),
            "restore-lake-archives".into(),
            self.leantar.display().to_string(),
            self.control.join("inputs.json").display().to_string(),
        ];
        command
            .ro
            .extend([self.control.clone(), self.cache.clone()]);
        command.rw.push(self.root.clone());
        command.max_file_bytes = MAX_FILE;
        command
    }
}

fn roster(root: &Path) -> anyhow::Result<(BTreeSet<String>, BTreeSet<String>)> {
    crate::package_build::directory(root)?;
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            let rel = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF-8 restored path")?
                .to_owned();
            let kind = item.file_type()?;
            ensure!(
                files.len() + dirs.len() < MAX_ENTRIES,
                "restored file roster exceeds its bound"
            );
            if kind.is_dir() {
                ensure!(dirs.insert(rel), "duplicate restored directory");
                stack.push(path);
            } else {
                ensure!(
                    kind.is_file() && files.insert(rel),
                    "restoration contains a link or special file"
                );
            }
        }
    }
    Ok((files, dirs))
}

fn parents(paths: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for path in paths {
        for (index, _) in path.match_indices('/') {
            out.insert(path[..index].to_owned());
        }
    }
    out
}

pub(super) fn measure_restored(
    root: &Path,
    cache: &Path,
    transport: &LakeTransport,
    modules: &[CapturedModule],
) -> anyhow::Result<ArchiveReadback> {
    crate::package_build::directory(root)?;
    let mut actual_roots = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_dir(),
            "unexpected archive restoration entry"
        );
        ensure!(
            actual_roots.insert(
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("invalid archive restoration directory name"))?
            ),
            "duplicate archive restoration directory"
        );
        ensure!(
            actual_roots.len() <= 16,
            "too many archive restoration directories"
        );
    }
    ensure!(
        (1..=16).contains(&modules.len())
            && transport.archives.len() == modules.len()
            && actual_roots == (0..modules.len()).map(|i| i.to_string()).collect(),
        "restoration root roster differs from exact archive map"
    );
    let mut total = 0u64;
    let mut records = Vec::new();
    for (index, (archive, module)) in transport.archives.iter().zip(modules).enumerate() {
        ensure!(
            module.lake_hash == archive.lake_hash,
            "archive restoration module order differs"
        );
        let input = read_frozen_report(
            &cache.join(format!("{}.ltar", archive.lake_hash)),
            cache,
            MAX_ARCHIVE,
        )?;
        ensure!(
            input.len() as u64 == archive.bytes && qed_core::sha256_hex(&input) == archive.sha256,
            "archive changed during restoration"
        );
        let target = root.join(index.to_string());
        let expected: BTreeSet<_> = module
            .parts
            .iter()
            .map(|p| p.file.path.clone())
            .chain(module.transport_files.iter().map(|f| f.path.clone()))
            .collect();
        let (files, dirs) = roster(&target)?;
        ensure!(
            files == expected && dirs == parents(&expected),
            "restored archive file or directory roster differs"
        );
        let mut restored = Vec::new();
        let mut trace_json = None;
        for path in files {
            let trace = path.ends_with(".trace");
            let raw = read_frozen_report(
                &target.join(&path),
                &target,
                if trace { MAX_TRACE } else { MAX_FILE },
            )?;
            total = total
                .checked_add(raw.len() as u64)
                .context("archive restoration byte count overflow")?;
            ensure!(
                total <= MAX_TOTAL,
                "archive restoration aggregate exceeds its bound"
            );
            if trace {
                ensure!(
                    trace_json.replace(String::from_utf8(raw)?).is_none(),
                    "multiple restored traces"
                );
            } else {
                let file = module
                    .parts
                    .iter()
                    .map(|p| &p.file)
                    .chain(module.transport_files.iter())
                    .find(|f| f.path == path)
                    .context("restored file has no producer identity")?;
                let sha256 = qed_core::sha256_hex(&raw);
                let bytes = raw.len() as u64;
                ensure!(
                    file.sha256 == sha256 && file.bytes == bytes,
                    "restored archive bytes differ from the producer"
                );
                restored.push(RestoredFile {
                    path,
                    sha256,
                    bytes,
                });
            }
        }
        records.push(ArchiveReadbackRecord {
            module: module.module.clone(),
            input_hash: archive.input_hash.clone(),
            lake_hash: archive.lake_hash.clone(),
            archive_sha256: archive.sha256.clone(),
            archive_bytes: archive.bytes,
            files: restored,
            trace_json: trace_json.context("restored trace missing")?,
        });
    }
    Ok(ArchiveReadback {
        schema: ARCHIVE_READBACK_SCHEMA.into(),
        records,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the actual pinned native Lake producer and stock archive restoration fixture"]
    fn actual_stock_archive_restoration_matches_producer_files() {
        let root = PathBuf::from(std::env::var_os("QED_ARCHIVE_RESTORATION_FIXTURE").unwrap());
        let cache = root.join("cache");
        let names =
            ["QedRegistryBase", "QedRegistryListSum", "QedRegistryScalar"].map(str::to_owned);
        let measured = crate::lake_capture::measure(
            &root.join("registry-base"),
            &cache,
            &cache.join("mappings.jsonl"),
            &names,
        )
        .unwrap();
        let bound = measured.bind_transport(&"a".repeat(64)).unwrap();
        let restored = measure_restored(
            &root.join("restored"),
            &cache.join("artifacts"),
            &bound.transport,
            &bound.modules,
        )
        .unwrap();
        assert_eq!(restored.records.len(), 3);
        assert!(restored.records.iter().all(|r| r.files.len() == 3));
    }

    #[test]
    fn restoration_roster_refuses_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("lib")).unwrap();
        fs::write(root.join("lib/M.olean"), b"ordinary").unwrap();
        let (files, dirs) = roster(&root).unwrap();
        assert_eq!(files, BTreeSet::from(["lib/M.olean".to_owned()]));
        assert_eq!(dirs, parents(&files));
        std::os::unix::fs::symlink(root.join("lib/M.olean"), root.join("other")).unwrap();
        assert!(roster(&root).is_err());
    }
}
