//! Command plan for building a prepared, immutable pure-Lean package with stock Lake.
//!
//! The trusted resolver and staging adapter must already bind the source tree,
//! toolchain, selected dependency versions and the complete private seed cache to
//! their exact identities. A path check is not admission or proof evidence. The
//! executor must enforce the requested read-only mounts and strict terminal
//! readback; the independent checks bind the actual frozen import views.

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use qed_core::{module::is_sha256, sha256_hex};

use crate::local::{Command, Stage};

const MAX_DEPENDENCIES: usize = 256;
const MAX_CONTROL_BYTES: u64 = 1 << 20;
const MAX_STEP_TIME: Duration = Duration::from_secs(1800);
const MAX_OUTPUT_FILE_BYTES: u64 = 64 << 20;

/// A build command and its fresh map output path. The layout is code-owned, not
/// supplied by a source package. Lake's default targets are left intact.
#[derive(Debug)]
pub struct PackageBuildPlan {
    command: Command,
    mapping_path: PathBuf,
}

pub(crate) fn directory(path: &Path) -> anyhow::Result<()> {
    ensure!(
        path.is_absolute() && path.symlink_metadata()?.is_dir() && path.canonicalize()? == path,
        "prepared package path is not an exact canonical directory: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn empty_directory(path: &Path) -> anyhow::Result<()> {
    directory(path)?;
    ensure!(
        fs::read_dir(path)?.next().is_none(),
        "package build requires a fresh directory: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn file_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.len() <= MAX_CONTROL_BYTES
            && path.canonicalize()? == path,
        "package build control file is absent, linked or oversized: {}",
        path.display()
    );
    let identity = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && identity(&file.metadata()?) == identity(&metadata),
        "package build control identity changed before read"
    );
    let mut data = Vec::with_capacity(metadata.len() as usize);
    (&file).take(metadata.len() + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == metadata.len()
            && identity(&file.metadata()?) == identity(&metadata)
            && identity(&path.symlink_metadata()?) == identity(&metadata),
        "package build control file changed during read"
    );
    Ok(data)
}

fn absent(path: &Path) -> anyhow::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

impl PackageBuildPlan {
    /// Prepare the command in an already staged run. The caller freezes every
    /// source/dependency/control writer including writers through any hardlink
    /// alias, and supplies independently selected
    /// manifest digests. Writable build and scratch paths must be new; the
    /// dependency seed cache is a run-private copy with no alias into any
    /// immutable source, dependency, control or toolchain mount. The caller
    /// binds the source tree before adding the code-owned .lake mount stubs.
    pub fn prepare(
        work: &Path,
        toolchain: &Path,
        dependency_manifests: &[String],
        overrides_sha256: Option<&str>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        ensure!(
            !timeout.is_zero() && timeout <= MAX_STEP_TIME,
            "package build timeout outside the supported range"
        );
        ensure!(
            dependency_manifests.len() <= MAX_DEPENDENCIES
                && dependency_manifests.iter().all(|d| is_sha256(d)),
            "invalid package dependency manifest set"
        );
        let expected: BTreeSet<_> = dependency_manifests.iter().map(String::as_str).collect();
        ensure!(
            expected.len() == dependency_manifests.len(),
            "repeated package dependency manifest"
        );
        directory(work)?;
        directory(toolchain)?;
        ensure!(
            !toolchain.starts_with(work) && !work.starts_with(toolchain),
            "toolchain and package run must be separate"
        );
        let lake = toolchain.join("bin/lake");
        ensure!(
            lake.symlink_metadata()?.is_file() && lake.canonicalize()? == lake,
            "selected Lake executable is not a regular file"
        );

        let source = work.join("source");
        let build = source.join(".lake/build");
        let config = source.join(".lake/config");
        let package_links = source.join(".lake/packages");
        let dependencies = work.join("dependencies");
        let cache = work.join("lake-cache");
        let control = work.join("control");
        let home = work.join("home");
        let tmp = work.join("tmp");
        for path in [&source, &dependencies, &cache, &control] {
            directory(path)?;
        }
        for path in [&build, &config, &package_links, &home, &tmp] {
            empty_directory(path)?;
        }

        let mut actual = BTreeSet::new();
        for entry in fs::read_dir(&dependencies)? {
            let entry = entry?;
            ensure!(
                actual.len() < MAX_DEPENDENCIES,
                "too many staged package dependencies"
            );
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF-8 dependency mount"))?;
            ensure!(
                expected.contains(name.as_str()),
                "unexpected staged dependency"
            );
            directory(&entry.path())?;
            actual.insert(name);
        }
        ensure!(
            actual.len() == expected.len(),
            "a selected dependency is not staged"
        );

        let lake_config = control.join("lake-config.toml");
        ensure!(
            file_bytes(&lake_config)?.is_empty(),
            "Lake cache configuration must be empty"
        );
        let override_path = control.join("lake-packages.json");
        let mapping_path = cache.join("mappings.jsonl");
        ensure!(
            absent(&mapping_path)?,
            "package mapping output already exists"
        );
        let mut argv = vec![
            lake.display().to_string(),
            "--file=lakefile.toml".into(),
            "--no-cache".into(),
        ];
        if expected.is_empty() {
            ensure!(
                overrides_sha256.is_none() && absent(&override_path)?,
                "a dependency-free build takes no package override"
            );
            empty_directory(&cache)?;
        } else {
            let digest = overrides_sha256
                .context("selected dependencies require an exact package override")?;
            ensure!(
                is_sha256(digest) && sha256_hex(&file_bytes(&override_path)?) == digest,
                "package override differs from the selected identity"
            );
            // These directories are staged by the trusted delivery adapter.
            // Presence alone is not a verified seed cache; the adapter binds all bytes.
            directory(&cache.join("artifacts"))?;
            directory(&cache.join("outputs"))?;
            argv.push(format!("--packages={}", override_path.display()));
        }
        argv.extend([
            "build".into(),
            "-o".into(),
            mapping_path.display().to_string(),
        ]);
        let env = vec![
            (
                "PATH".into(),
                format!("{}/bin:/usr/bin:/bin", toolchain.display()),
            ),
            ("LEAN_SYSROOT".into(), toolchain.display().to_string()),
            ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
            ("LC_ALL".into(), "C.UTF-8".into()),
            ("HOME".into(), home.display().to_string()),
            ("TMPDIR".into(), tmp.display().to_string()),
            ("LAKE_CONFIG".into(), lake_config.display().to_string()),
            ("LAKE_CACHE_DIR".into(), cache.display().to_string()),
            ("LAKE_ARTIFACT_CACHE".into(), "true".into()),
            ("LAKE_RESTORE_ARTIFACTS".into(), "true".into()),
        ];
        let command = Command {
            argv,
            env,
            cwd: source.clone(),
            ro: vec![source, dependencies, control, toolchain.to_path_buf()],
            rw: vec![build, config, cache],
            scratch: vec![home, tmp],
            network: false,
            timeout,
            max_file_bytes: MAX_OUTPUT_FILE_BYTES,
            stage: Stage::Build,
            strict_dependency_readback: true,
            ..Command::default()
        };
        Ok(Self {
            command,
            mapping_path,
        })
    }

    pub fn command(&self) -> &Command {
        &self.command
    }

    pub fn into_command(self) -> Command {
        self.command
    }

    pub fn mapping_path(&self) -> &Path {
        &self.mapping_path
    }
}
