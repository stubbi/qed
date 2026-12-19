//! Worker entry point for the held private pair byte-copy pilot. No job selector, mode switch,
//! API route, publication or runtime call is enabled here.

use std::collections::BTreeSet;
use std::path::Path;

use ed25519_dalek::VerifyingKey;
use qed_core::blob::BlobStore;
use qed_core::db::private_dependencies as staging;
use qed_verify::local::Command;
use sqlx::PgPool;
use uuid::Uuid;

pub use staging::{ExpectedPart, MaterializedDependencies, MaterializedPart};

/// The work root is the trusted worker configuration. Derive the run's path rather than
/// accepting an artifact destination, and apply the verifier's existing module-name policy.
/// Only a future exact private pilot selector may call this before starting any step.
#[allow(clippy::too_many_arguments)]
pub async fn materialize(
    pool: &PgPool,
    blobs: &dyn BlobStore,
    trusted_owner: Uuid,
    run_id: Uuid,
    trusted_log_key: &VerifyingKey,
    trusted_work_root: &Path,
    expected: &[ExpectedPart],
    reserved_roots: &BTreeSet<String>,
) -> anyhow::Result<MaterializedDependencies> {
    for part in expected {
        qed_verify::spec::check_challenge_module(&part.module, reserved_roots)?;
    }
    let work = trusted_work_root.join(format!("qed-run-{run_id}"));
    staging::materialize(
        pool,
        blobs,
        trusted_owner,
        run_id,
        trusted_log_key,
        &work,
        expected,
        reserved_roots,
    )
    .await
}

/// The future pilot reader must use this exact read-only root; no extra mount is inferred.
pub fn validate_reader(bundle: &MaterializedDependencies, cmd: &Command) -> anyhow::Result<()> {
    bundle.validate_reader_paths(&cmd.ro, &cmd.rw, &cmd.scratch, cmd.stdout_to.as_deref())
}

pub(crate) fn validate_mounts(work: &Path, cmd: &Command) -> anyhow::Result<()> {
    staging::validate_mounts(
        work,
        &cmd.ro,
        &cmd.rw,
        &cmd.scratch,
        cmd.stdout_to.as_deref(),
    )
}

#[cfg(test)]
mod tests;
