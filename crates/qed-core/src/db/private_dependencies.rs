//! Byte transport for a held same-owner private pair trial. This is not a dependency admission
//! decision. The worker supplies its trusted run identity, exact expected ordinary part pins,
//! reserved module roots and trusted log public key; no user path or credentials enter here.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::VerifyingKey;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::blob::{self, BlobStore};
use crate::db::dependency_evidence::{
    AuthorizedLogEvidence, EvidenceRequest, EvidenceScope, authorized_log_evidence,
};
use crate::db::modules::{self, Lookup};
use crate::module::{self, MAX_COMPILED_BYTES, MAX_NAME_BYTES, is_sha256};

pub const DEPENDENCY_DIR: &str = "verified-deps";
/// Initial private-pair trial bounds, not general package size limits.
pub const MAX_PARTS: usize = 16;
pub const MAX_BUNDLE_BYTES: u64 = 64 << 20;
pub const MATERIALIZE_TIMEOUT: Duration = Duration::from_secs(60);

/// One ordinary .olean from an already sealed, exact base pair verification. The trusted
/// pilot selector supplies every pin, including the length. The relative path is derived
/// solely from the validated, exact module name. This is not a public request type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPart {
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub module_key: String,
    pub module: String,
    pub compiled_sha256: String,
    pub compiled_bytes: u64,
}

/// A local copy of the exact pinned ordinary part and the independently authenticated sealed
/// attestation/log evidence behind its scoped registry row. Not proof of measured view coverage.
pub struct MaterializedPart {
    expected: ExpectedPart,
    relative_path: PathBuf,
    evidence: AuthorizedLogEvidence,
}

impl MaterializedPart {
    pub fn expected(&self) -> &ExpectedPart {
        &self.expected
    }

    pub fn relative_path(&self) -> &Path {
        &self.relative_path
    }

    pub fn evidence(&self) -> &AuthorizedLogEvidence {
        &self.evidence
    }
}

/// A fresh, run-local copy. Owns the directory until the last reader has finished.
/// No serialization, public sharing, admission or authorization for reduced replay.
pub struct MaterializedDependencies {
    owner: Uuid,
    run: Uuid,
    directory: PrivateDirectory,
    parts: Vec<MaterializedPart>,
}

impl MaterializedDependencies {
    pub fn root(&self) -> &Path {
        &self.directory.root
    }

    pub fn parts(&self) -> &[MaterializedPart] {
        &self.parts
    }

    pub fn owner(&self) -> Uuid {
        self.owner
    }

    pub fn run_id(&self) -> Uuid {
        self.run
    }

    /// A reader must receive the one exact read-only path, never an ancestor or alias.
    /// The Kubernetes renderer independently checks all commands while this path exists.
    pub fn validate_reader_paths(
        &self,
        ro: &[PathBuf],
        rw: &[PathBuf],
        scratch: &[PathBuf],
        stdout: Option<&Path>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            ro.iter().filter(|p| *p == self.root()).count() == 1,
            "the dependency reader needs the exact read-only dependency root"
        );
        validate_mounts(&self.directory.work, ro, rw, scratch, stdout)
    }
}

/// Materialize only after the trusted worker resolved an approved owner and opened a new
/// private pair run, before it starts any step. The caller owns that job lease and supplies
/// the run's private filesystem work directory, with no other host writer. The reserved roots
/// are all actual toolchain, environment and fresh challenge roots, not client-provided flags.
/// For the first pilot all parts come from one earlier verification. No retries or fallback.
/// No local executor or public runtime callers are enabled by this adapter.
#[allow(clippy::too_many_arguments)]
pub async fn materialize(
    pool: &PgPool,
    blobs: &dyn BlobStore,
    trusted_owner: Uuid,
    run_id: Uuid,
    trusted_log_key: &VerifyingKey,
    work: &Path,
    expected: &[ExpectedPart],
    reserved_roots: &BTreeSet<String>,
) -> anyhow::Result<MaterializedDependencies> {
    tokio::time::timeout(
        MATERIALIZE_TIMEOUT,
        materialize_once(
            pool,
            blobs,
            trusted_owner,
            run_id,
            trusted_log_key,
            work,
            expected,
            reserved_roots,
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("private dependency materialization timed out"))?
}

#[allow(clippy::too_many_arguments)]
async fn materialize_once(
    pool: &PgPool,
    blobs: &dyn BlobStore,
    owner: Uuid,
    run: Uuid,
    key: &VerifyingKey,
    work: &Path,
    expected: &[ExpectedPart],
    reserved_roots: &BTreeSet<String>,
) -> anyhow::Result<MaterializedDependencies> {
    let paths = checked_plan(expected, reserved_roots)?;
    check_work(work, run)?;
    let environment = private_destination(pool, owner, run).await?;
    let mut directory = PrivateDirectory::create(work)?;
    let mut parts = Vec::with_capacity(expected.len());
    for (part, path) in expected.iter().zip(paths) {
        let evidence = exact_evidence(pool, owner, key, &environment, part).await?;
        let dst = directory.new_file_path(&path)?;
        write_checked(blobs, part, &dst).await?;
        parts.push(MaterializedPart {
            expected: part.clone(),
            relative_path: path,
            evidence,
        });
    }
    // Recheck the destination just before handing back private data. The caller still must hold
    // the same lease and bind the run's intent at record time; this is not a lease credential.
    anyhow::ensure!(
        private_destination(pool, owner, run).await? == environment,
        "private dependency destination changed"
    );
    directory.seal()?;
    Ok(MaterializedDependencies {
        owner,
        run,
        directory,
        parts,
    })
}

fn checked_plan(
    expected: &[ExpectedPart],
    reserved_roots: &BTreeSet<String>,
) -> anyhow::Result<Vec<PathBuf>> {
    anyhow::ensure!(
        (1..=MAX_PARTS).contains(&expected.len()),
        "invalid private dependency part count"
    );
    let base = &expected[0];
    let mut total = 0u64;
    let mut paths = Vec::with_capacity(expected.len());
    let mut keys = BTreeSet::new();
    // Refuse even case-folded path aliases, so the same plan never depends on a host filesystem's
    // case handling. Distinct parts may share an exactly spelled directory.
    let mut spellings = BTreeMap::new();
    let mut files = BTreeSet::new();
    for part in expected {
        anyhow::ensure!(
            part.verification_id == base.verification_id
                && part.attestation_sha256 == base.attestation_sha256
                && is_sha256(&part.attestation_sha256)
                && is_sha256(&part.module_key)
                && is_sha256(&part.compiled_sha256)
                && keys.insert(&part.module_key)
                && (1..=MAX_COMPILED_BYTES).contains(&part.compiled_bytes),
            "invalid or conflicting private dependency part identity"
        );
        total = total
            .checked_add(part.compiled_bytes)
            .ok_or_else(|| anyhow::anyhow!("private dependency size overflow"))?;
        anyhow::ensure!(
            total <= MAX_BUNDLE_BYTES,
            "private dependency bundle exceeds its byte cap"
        );
        let path = part_path(&part.module, reserved_roots)?;
        let mut prefix = PathBuf::new();
        for component in path.components() {
            prefix.push(component.as_os_str());
            let plain = prefix
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid module path"))?;
            let folded = plain.to_ascii_lowercase();
            if let Some(prior) = spellings.insert(folded, plain.to_owned()) {
                anyhow::ensure!(prior == plain, "private dependency paths have an alias");
            }
        }
        anyhow::ensure!(
            files.insert(path.clone()),
            "duplicate private dependency path"
        );
        paths.push(path);
    }
    Ok(paths)
}

fn part_path(module: &str, reserved: &BTreeSet<String>) -> anyhow::Result<PathBuf> {
    // Match the existing ordinary challenge path grammar. The verifier wrapper also checks its
    // own module collision policy before invoking this adapter. No arbitrary file paths.
    anyhow::ensure!(
        !module.is_empty()
            && module.len() <= MAX_NAME_BYTES
            && module.split('.').all(|p| !p.is_empty()
                && !p.starts_with(|c: char| c.is_ascii_digit())
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'\'')),
        "invalid ordinary dependency module name"
    );
    let root = module
        .split('.')
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing module root"))?;
    anyhow::ensure!(
        !["Init", "Std", "Lean", "Lake", "QedRoot", "QedSubmission"]
            .iter()
            .any(|r| r.eq_ignore_ascii_case(root))
            && !reserved.iter().any(|r| r.eq_ignore_ascii_case(root)),
        "dependency module collides with a reserved root"
    );
    Ok(PathBuf::from(module.replace('.', "/")).with_extension("olean"))
}

fn check_work(work: &Path, run: Uuid) -> anyhow::Result<()> {
    let name = format!("qed-run-{run}");
    let metadata = fs::symlink_metadata(work)?;
    anyhow::ensure!(
        work.is_absolute()
            && work.file_name().and_then(|s| s.to_str()) == Some(name.as_str())
            && metadata.is_dir()
            && metadata.mode() & 0o022 == 0
            && work.canonicalize()? == work,
        "dependency destination is not the canonical worker run directory"
    );
    Ok(())
}

async fn private_destination(pool: &PgPool, owner: Uuid, run: Uuid) -> anyhow::Result<String> {
    // The separate candidate and job keys must actually name the same private batch item.
    // A trusted caller cannot accidentally stage bytes into a public or different-owner run.
    let environment = sqlx::query_scalar(
        "select r.environment_id from runs r
         join candidates c on c.id = r.candidate_id and c.visibility = 'private'
              and c.owner_id = $2 and c.kind = 'pair'
         join verification_batch_items i on i.candidate_id = c.id and i.job_id = r.job_id
         join verification_batches b on b.id = i.batch_id and b.owner_id = $2
         join verification_clients vc on vc.owner_id = b.owner_id and vc.enabled
         join jobs j on j.id = i.job_id and j.state = 'running'
         where r.id = $1 and r.visibility = 'private' and r.runner = 'qed'
           and r.kind = 'pair' and r.state = 'running' and r.verification_id is null
           and (r.owner_id is null or r.owner_id = $2) and r.environment_id is not null
           and not exists (select 1 from run_steps s where s.run_id = r.id)",
    )
    .bind(run)
    .bind(owner)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("no eligible private pair destination"))?;
    Ok(environment)
}

async fn exact_evidence(
    pool: &PgPool,
    owner: Uuid,
    key: &VerifyingKey,
    environment: &str,
    part: &ExpectedPart,
) -> anyhow::Result<AuthorizedLogEvidence> {
    // This existing v1 lookup is only a transport locator. Never fall back to a preferred
    // record, and never use the unscoped attestation helper.
    let row = modules::find(
        pool,
        &Lookup::KeyVerification {
            key: &part.module_key,
            verification_id: part.verification_id,
        },
        Some(owner),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("no exact scoped dependency artifact"))?;
    let evidence = authorized_log_evidence(
        pool,
        Some(owner),
        &EvidenceRequest {
            module_key: &part.module_key,
            verification_id: part.verification_id,
            attestation_sha256: &part.attestation_sha256,
        },
        key,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("no exact authorized signed dependency evidence"))?;
    anyhow::ensure!(
        evidence.scope() == EvidenceScope::Private(owner)
            && row.visibility == "private"
            && row.verification_id == part.verification_id
            && row.key == part.module_key
            && row.attestation_sha256 == part.attestation_sha256
            && row.compiled_sha256 == part.compiled_sha256
            && u64::try_from(row.compiled_bytes).ok() == Some(part.compiled_bytes)
            && row.module == part.module
            && row.environment_id == environment
            && evidence.attestation().environment.id == environment,
        "exact private dependency artifact does not match its pins"
    );
    // Require the hash and ordinary module identity in the actual sealed build. V1 recordable
    // explicitly excludes reused, unsealed/split or non-Job builds. Its coarse kernel predicate
    // is not a measured import-view coverage or current-policy acceptance assertion.
    let all = module::recordable(evidence.attestation());
    let mut matching = all.iter().filter(|m| m.key == part.module_key);
    let built = matching
        .next()
        .ok_or_else(|| anyhow::anyhow!("sealed run has no matching ordinary build"))?;
    anyhow::ensure!(
        matching.next().is_none()
            && built.inputs.problem().is_none()
            && built.compiled_sha256 == part.compiled_sha256
            && built.inputs.module == row.module
            && built.step == row.step
            && built.inputs.environment == row.environment_id
            && built.inputs.environment_image == row.environment_image
            && built.inputs.lean_sha256 == row.lean_sha256
            && built.inputs.source_sha256 == row.source_sha256
            && built.inputs.imports == row.imports,
        "artifact locator disagrees with the sealed build identity"
    );
    Ok(evidence)
}

/// The directory is exclusively created, never adopted or shared. Host ownership is trusted;
/// no subprocess is given this path until it is sealed. Track its created directories to clean
/// incomplete copies and to remove a complete read-only tree on drop.
struct PrivateDirectory {
    work: PathBuf,
    root: PathBuf,
    directories: Vec<PathBuf>,
}

impl PrivateDirectory {
    fn create(work: &Path) -> anyhow::Result<Self> {
        let root = work.join(DEPENDENCY_DIR);
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        Ok(Self {
            work: work.to_owned(),
            root: root.clone(),
            directories: vec![root],
        })
    }

    fn new_file_path(&mut self, relative: &Path) -> anyhow::Result<PathBuf> {
        let dst = self.root.join(relative);
        let parent = relative
            .parent()
            .ok_or_else(|| anyhow::anyhow!("dependency has no parent path"))?;
        let mut path = self.root.clone();
        for component in parent.components() {
            path.push(component.as_os_str());
            if !self.directories.contains(&path) {
                fs::DirBuilder::new().mode(0o700).create(&path)?;
                self.directories.push(path.clone());
            }
        }
        Ok(dst)
    }

    fn seal(&self) -> anyhow::Result<()> {
        for dir in self.directories.iter().rev() {
            let md = fs::symlink_metadata(dir)?;
            anyhow::ensure!(md.is_dir(), "dependency directory is not plain");
            fs::set_permissions(dir, fs::Permissions::from_mode(0o555))?;
        }
        Ok(())
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        // All these paths were created here under the exclusive root. Never follow a symbolic
        // link on cleanup, nor chmod an arbitrary path provided by a caller.
        for dir in &self.directories {
            if fs::symlink_metadata(dir).is_ok_and(|md| md.is_dir()) {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn write_checked(
    blobs: &dyn BlobStore,
    part: &ExpectedPart,
    dst: &Path,
) -> anyhow::Result<()> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dst)?;
    let mut file = tokio::fs::File::from_std(file);
    // The existing CAS transport is not an immutable provider-version receipt. Check the complete
    // bytes actually delivered to EOF against the expected size and SHA before returning a copy.
    let mut stream = blob::checked(
        blobs.stream(&part.compiled_sha256).await?,
        part.compiled_sha256.clone(),
        part.compiled_bytes,
    );
    while let Some(chunk) = stream.next().await {
        file.write_all(&chunk?).await?;
    }
    file.flush().await?;
    file.sync_data().await?;
    drop(file);

    // Independently hash the newly created file, not the provider's digest or the write stream.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(dst)?;
    let before = file.metadata()?;
    anyhow::ensure!(
        before.is_file() && before.nlink() == 1 && before.len() == part.compiled_bytes,
        "private dependency copy is not one exact regular file"
    );
    let mut file = tokio::fs::File::from_std(file);
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut left = part.compiled_bytes;
    while left > 0 {
        let cap = left.min(buf.len() as u64) as usize;
        let n = file.read(&mut buf[..cap]).await?;
        anyhow::ensure!(n > 0, "private dependency copy ended early");
        left -= n as u64;
        h.update(&buf[..n]);
    }
    anyhow::ensure!(
        file.read(&mut buf[..1]).await? == 0 && hex::encode(h.finalize()) == part.compiled_sha256,
        "private dependency copy did not match its exact bytes"
    );
    let after = file.metadata().await?;
    anyhow::ensure!(
        after.is_file()
            && after.nlink() == 1
            && after.len() == before.len()
            && after.dev() == before.dev()
            && after.ino() == before.ino(),
        "private dependency copy changed while being read"
    );
    file.set_permissions(fs::Permissions::from_mode(0o444))
        .await?;
    Ok(())
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

// Resolve an existing path or its deepest existing parent so a not-yet-existing write through
// a symlink parent is recognized too. The worker creates ordinary absolute mount paths.
fn resolved_path(path: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_))),
        "dependency mounts need plain absolute paths"
    );
    let mut parent = path;
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(parent) {
            Ok(_) => {
                let mut resolved = parent.canonicalize()?;
                for part in tail.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tail.push(parent.file_name().ok_or(e)?.to_owned());
                parent = parent
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("mount has no existing parent"))?;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Checked by the Kubernetes mount renderer before any active command can expose this reserved
/// directory. It has no effect on ordinary runs without this reserved root. A materialized tree
/// can only be mounted at its exact root as a read-only mount, never another path/ancestor,
/// nested mount or writable mount. The collector is trusted; its normal archive checker is
/// still required. File modes alone cannot protect a tree from its host owner.
pub fn validate_mounts(
    work: &Path,
    ro: &[PathBuf],
    rw: &[PathBuf],
    scratch: &[PathBuf],
    stdout: Option<&Path>,
) -> anyhow::Result<()> {
    let root = work.join(DEPENDENCY_DIR);
    let all = || {
        ro.iter()
            .map(PathBuf::as_path)
            .chain(rw.iter().map(PathBuf::as_path))
            .chain(scratch.iter().map(PathBuf::as_path))
            .chain(stdout)
    };
    let md = match fs::symlink_metadata(&root) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            anyhow::ensure!(
                !all().any(|p| p.starts_with(&root)),
                "dependency root has not been materialized"
            );
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        md.is_dir() && md.mode() & 0o777 == 0o555 && root.canonicalize()? == root,
        "dependency root is not a sealed plain directory"
    );
    let touches = |p: &Path| -> anyhow::Result<bool> {
        Ok(overlaps(p, &root) || overlaps(&resolved_path(p)?, &root))
    };
    for p in rw
        .iter()
        .map(PathBuf::as_path)
        .chain(scratch.iter().map(PathBuf::as_path))
        .chain(stdout)
    {
        anyhow::ensure!(
            !touches(p)?,
            "a writer may not mount a dependency path or alias"
        );
    }
    let mut exact = false;
    for p in ro {
        if touches(p)? {
            anyhow::ensure!(
                p == &root && !exact,
                "dependency root has a second or alternate mount"
            );
            exact = true;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
