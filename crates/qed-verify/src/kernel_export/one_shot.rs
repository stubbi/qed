//! The shared one-shot command of the worker and `qed-verify export-check`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, ensure};
use qed_core::library_basis::{Basis, basis_of_digest};

use super::KernelRequest;
use crate::env::{Environment, LibraryImage, Reference};

#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
pub struct CheckCommand {
    /// The environment, or the verifier's own core profile when mounting a library.
    #[arg(long)]
    pub env: PathBuf,
    /// The pinned image at /opt/env/<id>. Only the core profile supplies executable paths.
    #[arg(long)]
    pub library_id: Option<String>,
    /// The counted kernel by name in that profile.
    #[arg(long)]
    pub kernel: String,
    /// The request, JSON.
    #[arg(long)]
    pub request: PathBuf,
    /// The library image digest the worker checks this environment against.
    #[arg(long)]
    pub image_digest: String,
    /// The SHA-256 of that image's library name table.
    #[arg(long)]
    pub name_table_sha256: String,
    /// CPU seconds the kernel has after it gets the request (decision 4).
    #[arg(long, default_value_t = super::KERNEL_CPU_SECONDS)]
    pub cpu_seconds: u64,
}

impl CheckCommand {
    /// The command as executed in a pod. No export line or source byte enters the pod spec.
    pub fn argv(&self) -> Vec<String> {
        let mut args = vec![
            "/usr/local/bin/qed-verify".into(),
            "export-check".into(),
            "--env".into(),
            self.env.display().to_string(),
            "--kernel".into(),
            self.kernel.clone(),
            "--request".into(),
            self.request.display().to_string(),
            "--image-digest".into(),
            self.image_digest.clone(),
            "--name-table-sha256".into(),
            self.name_table_sha256.clone(),
            "--cpu-seconds".into(),
            self.cpu_seconds.to_string(),
        ];
        if let Some(id) = &self.library_id {
            args.extend(["--library-id".into(), id.clone()]);
        }
        args
    }

    /// The library image holds only library.json and compiled modules. Bind those to the
    /// same core and Lean build as the worker, never to a profile provided by the submission.
    pub fn environment(&self) -> anyhow::Result<Environment> {
        self.environment_at(Path::new("/opt/env"))
    }

    fn environment_at(&self, images: &Path) -> anyhow::Result<Environment> {
        let core = Environment::read(&self.env)?;
        let Some(id) = &self.library_id else {
            return Ok(core);
        };
        let digest = self
            .image_digest
            .strip_prefix("sha256:")
            .context("missing library image digest")?;
        ensure!(
            basis_of_digest(id, digest) == Basis::Given,
            "unqualified library image for {id}"
        );
        let root = images.join(id);
        let library = LibraryImage::read(&root, id)?;
        let (reference, _) = Reference::load(&core.reference)?;
        library.bind(root, &core, &reference.lean_githash)
    }

    /// No registry entries are admitted over the mounted-image transport until the worker
    /// has a visibility-checked, qualified resolver of registry closures.
    pub fn check_imports(&self, request: &KernelRequest) -> anyhow::Result<()> {
        if self.library_id.is_some() {
            ensure!(
                request.registry_modules.is_empty()
                    && request.imports.iter().all(|i| i.registry.is_none()),
                "registry imports are unavailable in kernel pods"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn library_mount_is_bound_to_the_image_and_lean_build() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let pin = &qed_core::library_basis::GIVEN[0];
        let root = tmp.path().join(pin.environment);
        fs::create_dir_all(root.join("lib/FormalConjectures"))?;
        let mut core: Environment = serde_json::from_str(include_str!(
            "../../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        core.toolchain_dir = tmp.path().join("lean");
        fs::create_dir_all(core.toolchain_dir.join("lib/lean"))?;
        core.reference = tmp.path().join("reference.json");
        fs::write(
            &core.reference,
            serde_json::to_vec(&json!({
                "toolchain":core.toolchain, "lean_githash":"123", "export_sha256":"abc", "constants":{}
            }))?,
        )?;
        let mut library = json!({
            "schema":"qed.library/v1", "id":pin.environment, "toolchain":core.toolchain,
            "lean_githash":"123", "packages":{"FC":"c".repeat(40)}, "lean_path":["lib"]
        });
        fs::write(root.join("library.json"), serde_json::to_vec(&library)?)?;
        let mut command = CheckCommand {
            env: tmp.path().join("env-v4.33.1-core.json"),
            library_id: Some(pin.environment.into()),
            kernel: core.kernels[0].name.clone(),
            request: "/dev/stdin".into(),
            image_digest: format!("sha256:{}", pin.image_sha256),
            name_table_sha256: "6".repeat(64),
            cpu_seconds: 30,
        };
        fs::write(&command.env, serde_json::to_vec(&core)?)?;
        let env = command.environment_at(tmp.path())?;
        assert_eq!(env.id, pin.environment);
        assert_eq!(env.kernels, core.library_profile()?.1);
        assert_eq!(env.lean_path, [root.join("lib")]);
        assert!(env.provides("FormalConjectures"));
        let mut wrong = command.clone();
        wrong.image_digest = format!("sha256:{}", "0".repeat(64));
        assert!(wrong.environment_at(tmp.path()).is_err());
        library["lean_githash"] = "999".into();
        fs::write(root.join("library.json"), serde_json::to_vec(&library)?)?;
        assert!(command.environment_at(tmp.path()).is_err());
        command.library_id = None;
        assert_eq!(command.environment_at(tmp.path())?, core);
        Ok(())
    }
}
