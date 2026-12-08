//! Reusing a challenge module that an earlier QED run compiled (ADR 0023).
//!
//! Before a challenge module's build, a run asks its [`ModuleRegistry`] for a record of the
//! module's key. It uses one only after it checked, in the earlier run's sealed attestation, that
//! the earlier run compiled this very key to the record's SHA-256 and that every counted kernel of
//! that run accepted it, and only once the bytes it placed hash to that SHA-256. Reuse does not
//! change which later steps run. The export, module check and kernels use the module if reached.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::blob::BlobStore;
use qed_core::module::{self, MAX_COMPILED_BYTES};

/// Compiled modules that earlier runs built, as the run's requester may see them. A run without
/// one builds every module.
#[async_trait]
pub trait ModuleRegistry: Send + Sync {
    /// The record of `key`, or `None` when there is none this run may use or it could not be read
    /// in time. A registry never fails a run: a run that finds nothing builds the module.
    async fn find(&self, key: &str) -> Option<ReusableModule>;

    /// How long a run may take to read a record's compiled module from the blob store before it
    /// builds the module instead.
    fn read_timeout(&self) -> Duration {
        READ_TIMEOUT
    }
}

/// A record a run may reuse, with the sealed attestation of the run that built the module.
#[derive(Debug, Clone)]
pub struct ReusableModule {
    pub compiled_sha256: String,
    pub compiled_bytes: u64,
    /// The verification that recorded it, for links.
    pub verification_id: String,
    pub attestation: Attestation,
}

/// What became of a module's record.
#[derive(Debug)]
pub enum Reuse {
    /// No registry, or no record: the module is built.
    None,
    /// A record that this run does not use, and why: the module is built.
    Refused(String),
    /// The compiled module is in place.
    Placed(Box<ReusableModule>),
}

/// How long reading a compiled module from the blob store may take, unless the registry says.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Why `found` cannot stand for the module of `key`, or `None` when it can: its attestation must
/// be sealed and must record that this key compiled to the record's SHA-256, in a run of QED's own
/// whose counted kernels all accepted the run's modules.
pub fn refusal(key: &str, found: &ReusableModule) -> Option<String> {
    let a = &found.attestation;
    if !a.check_seal() {
        return Some("the record's attestation does not hold its seal".into());
    }
    if !(1..=MAX_COMPILED_BYTES).contains(&found.compiled_bytes) {
        return Some(format!(
            "the record's module is {} bytes; QED reuses 1 to {MAX_COMPILED_BYTES}",
            found.compiled_bytes
        ));
    }
    let built = module::recordable(a);
    match built.iter().find(|m| m.key == key) {
        None => Some(format!(
            "attestation {} records no accepted build of this module's key",
            short(&a.attestation_sha256)
        )),
        Some(m) if m.compiled_sha256 != found.compiled_sha256 => Some(format!(
            "attestation {} sealed {} for this key, not the record's {}",
            short(&a.attestation_sha256),
            short(&m.compiled_sha256),
            short(&found.compiled_sha256)
        )),
        Some(_) => None,
    }
}

/// Place the compiled module of `key` at `dst`, where its build would have sealed it, when the
/// registry has a record this run can use. `staged` is a free path in the step's own directory.
pub async fn place(
    registry: Option<&dyn ModuleRegistry>,
    blobs: &dyn BlobStore,
    key: &str,
    staged: &Path,
    dst: &Path,
) -> Reuse {
    let Some(registry) = registry else {
        return Reuse::None;
    };
    let Some(found) = registry.find(key).await else {
        return Reuse::None;
    };
    if let Some(why) = refusal(key, &found) {
        return Reuse::Refused(why);
    }
    // A reason is sealed into the attestation, so it is one of a fixed set of texts; what the
    // worker saw (paths, the store's errors) goes to its log.
    if dst.symlink_metadata().is_ok() {
        tracing::warn!(key, path = %dst.display(), "the sealed module's path is already taken");
        return Reuse::Refused(REFUSED_TAKEN.into());
    }
    let limit = registry.read_timeout();
    let read = tokio::time::timeout(
        limit,
        write_checked(blobs, &found.compiled_sha256, found.compiled_bytes, staged),
    )
    .await;
    let read = match read {
        Ok(Ok(())) => None,
        Ok(Err(e)) if e.is::<qed_core::blob::WrongBytes>() => {
            tracing::warn!(key, error = %format!("{e:#}"), "a recorded module's stored bytes are not its own");
            Some(REFUSED_WRONG_BYTES.to_string())
        }
        Ok(Err(e)) => {
            tracing::warn!(key, error = %format!("{e:#}"), "a recorded module could not be read");
            Some(REFUSED_UNREADABLE.to_string())
        }
        Err(_) => Some(format!(
            "reading the compiled module took longer than {} s",
            limit.as_secs_f64()
        )),
    };
    if let Some(why) = read {
        let _ = std::fs::remove_file(staged);
        return Reuse::Refused(why);
    }
    let sealed = crate::local::seal_file(staged, dst, MAX_COMPILED_BYTES);
    let _ = std::fs::remove_file(staged);
    match sealed {
        Ok(sha) if sha == found.compiled_sha256 => Reuse::Placed(Box::new(found)),
        Ok(sha) => {
            let _ = std::fs::remove_file(dst);
            Reuse::Refused(format!(
                "the placed module hashes to {}, not the record's {}",
                short(&sha),
                short(&found.compiled_sha256)
            ))
        }
        Err(e) => {
            let _ = std::fs::remove_file(dst);
            tracing::warn!(key, error = %e, "a recorded module could not be placed");
            Reuse::Refused(REFUSED_UNPLACED.into())
        }
    }
}

/// The reasons [`place`] gives besides those that name SHA-256s and times.
pub const REFUSED_TAKEN: &str = "the module's sealed path already holds a file";
pub const REFUSED_WRONG_BYTES: &str =
    "the stored module is not the bytes its record names: its size or SHA-256 differs";
pub const REFUSED_UNREADABLE: &str = "the compiled module could not be read from QED's storage";
pub const REFUSED_UNPLACED: &str = "the compiled module could not be placed in the run's directory";

/// Write the object `sha256` to `to` a chunk at a time, checked to hold `bytes` bytes that hash to
/// `sha256`.
async fn write_checked(
    blobs: &dyn BlobStore,
    sha256: &str,
    bytes: u64,
    to: &Path,
) -> anyhow::Result<()> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;
    let mut chunks = qed_core::blob::checked(blobs.stream(sha256).await?, sha256.into(), bytes);
    let mut file = tokio::fs::File::create(to).await?;
    while let Some(chunk) = chunks.next().await {
        file.write_all(&chunk?).await?;
    }
    file.flush().await?;
    Ok(())
}

/// A module a run compiled, stored in the blob store for later runs.
#[derive(Debug, Clone)]
pub struct Stored {
    pub module: module::BuiltModule,
    pub bytes: u64,
}

/// How long storing one compiled module may take.
pub const STORE_TIMEOUT: Duration = Duration::from_secs(60);

/// A module a run compiled that QED may record, and its sealed file in the run's directory.
#[derive(Debug, Clone)]
pub struct Built {
    pub module: module::BuiltModule,
    pub path: PathBuf,
}

/// The modules that `a` lets QED record ([`module::recordable`]), each with the file
/// [`crate::pipeline::run_pair`] sealed under `sealed/challenge` in the run's directory `work`.
pub fn recordable_files(work: &Path, a: &Attestation) -> Vec<Built> {
    module::recordable(a)
        .into_iter()
        .filter_map(|m| {
            let rel = crate::spec::module_path(&m.inputs.module).ok()?;
            let path = work
                .join("sealed/challenge")
                .join(rel.replace(".lean", ".olean"));
            Some(Built { module: m, path })
        })
        .collect()
}

/// Store one module's sealed file in the blob store within `timeout`. The file is read again and
/// must hash to what the attestation sealed. Call this before the run's directory is removed. A
/// module that cannot be stored is `None`: storing never fails a run.
pub async fn store(blobs: &dyn BlobStore, built: Built, timeout: Duration) -> Option<Stored> {
    let Built { module: m, path } = built;
    let bytes = match std::fs::symlink_metadata(&path) {
        Ok(md) if md.is_file() && (1..=MAX_COMPILED_BYTES).contains(&md.len()) => md.len(),
        _ => return None,
    };
    // Content-addressed: a file that changed since the run sealed it lands under another
    // address, and its module is not recorded.
    match tokio::time::timeout(timeout, blobs.put_file(&path)).await {
        Ok(Ok(sha)) if sha == m.compiled_sha256 => Some(Stored { module: m, bytes }),
        Ok(Ok(_)) => {
            tracing::warn!(module = %m.inputs.module, "a sealed module changed after the run sealed it");
            None
        }
        Ok(Err(e)) => {
            tracing::warn!(module = %m.inputs.module, error = %e, "a compiled module could not be stored");
            None
        }
        Err(_) => {
            tracing::warn!(module = %m.inputs.module, "storing a compiled module timed out");
            None
        }
    }
}
