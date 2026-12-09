//! Exact bound inputs for the prepared registry package builder.
//!
//! This is the worker-side build adapter. The source and dependency resolution
//! must already have established the actual Git provenance, entitlement,
//! toolchain release/profile, immutable dependency bytes and cache seeds. This
//! adapter binds them to the command; it neither admits a package nor checks a
//! declaration. The existing executor and independently measured check views
//! must supply actual isolation and verification evidence.

use std::{fs, io::Write, path::Path, time::Duration};

use anyhow::{Context as _, ensure};
use qed_core::package::{
    BuildInputs, ClosurePlan, LakeSourcePins, PackageVersion, RegistryBuildProfile, SourceTree,
    ToolchainManifest, project_lake_overrides,
};

use crate::{
    local::{Command, Outcome},
    package_build::PackageBuildPlan,
    source_inventory::verify_source_tree,
    telemetry::StrictDependencyReadback,
};

/// Inputs selected by the trusted source/closure staging adapter. The actual
/// toolchain release and file inventory are established by that adapter.
#[derive(Clone, Copy)]
pub struct RegistryBuildSpec<'a> {
    pub work: &'a Path,
    pub toolchain: &'a Path,
    pub toolchain_manifest: &'a ToolchainManifest,
    pub build_profile: &'a RegistryBuildProfile,
    pub inputs: &'a BuildInputs,
    pub source_tree: &'a SourceTree,
    pub closure: &'a ClosurePlan,
    pub selected_packages: &'a [&'a PackageVersion],
    pub timeout: Duration,
}

/// Bound source, resolution and generated control identities for the recorder.
#[derive(Debug)]
pub struct RegistryBuildPlan {
    plan: PackageBuildPlan,
    build_key: String,
    source_tree_sha256: String,
    source_lock_sha256: String,
    closure_sha256: String,
    override_sha256: Option<String>,
    image_sha256: String,
}

fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

impl RegistryBuildPlan {
    /// Bind all immutable inputs before adding the separate output scaffolding.
    /// A failed preparation consumes this private run directory; retries use a
    /// new generation of the same independently resolved input identities.
    pub fn prepare(spec: RegistryBuildSpec<'_>) -> anyhow::Result<Self> {
        let RegistryBuildSpec {
            work,
            toolchain,
            toolchain_manifest,
            build_profile,
            inputs,
            source_tree,
            closure,
            selected_packages,
            timeout,
        } = spec;
        let build_key = inputs.key()?;
        let source_tree_sha256 = source_tree.digest()?;
        ensure!(
            source_tree_sha256 == inputs.source_tree_sha256,
            "staged source identity differs from the selected build"
        );
        let request = closure.request();
        ensure!(
            toolchain_manifest.digest()? == inputs.toolchain_manifest_sha256
                && toolchain_manifest.platform() == &inputs.platform
                && toolchain_manifest.release() == build_profile.release()
                && build_profile.digest()? == inputs.build_profile_sha256
                && qed_core::canonical::sha256_of_serializable(&toolchain_manifest.modules())?
                    == closure.toolchain_inventory_sha256()
                && toolchain_manifest.roots() == closure.toolchain_roots(),
            "toolchain or build profile differs from the selected inputs"
        );
        ensure!(
            request.toolchain_manifest_sha256 == inputs.toolchain_manifest_sha256
                && request.build_profile_sha256 == inputs.build_profile_sha256
                && request.platform == inputs.platform
                && request.dependencies == inputs.dependency_edges,
            "resolved closure differs from the selected package build"
        );
        inputs.scoped(request.scope)?;
        ensure!(
            inputs.declared_inputs.is_empty(),
            "external build inputs are outside the initial pure Lean profile"
        );
        crate::package_build::directory(work)?;
        crate::package_build::directory(toolchain)?;
        ensure!(
            !toolchain.starts_with(work) && !work.starts_with(toolchain),
            "toolchain and package run must be separate"
        );
        for (binary, expected) in [
            ("bin/lean", toolchain_manifest.lean_sha256()),
            ("bin/lake", toolchain_manifest.lake_sha256()),
        ] {
            let path = toolchain.join(binary);
            ensure!(
                path.symlink_metadata()?.is_file()
                    && path.canonicalize()? == path
                    && crate::pipeline::file_sha256(&path)? == expected,
                "selected toolchain binary differs from its immutable identity"
            );
        }
        let source = work.join("source");
        let control = work.join("control");
        crate::package_build::empty_directory(&control)?;
        verify_source_tree(&source, source_tree)?;
        crate::libraries::refuse_compiled(&source, None).map_err(anyhow::Error::msg)?;
        let toolchain_tag = toolchain_manifest.release();
        // All reads here are now from the frozen measured source tree.
        let source_toolchain = crate::package_build::file_bytes(&source.join("lean-toolchain"))?;
        ensure!(
            source_toolchain == toolchain_tag.as_bytes()
                || source_toolchain == format!("{toolchain_tag}\n").as_bytes(),
            "source toolchain file differs from the selected release"
        );
        crate::package_build::file_bytes(&source.join("lakefile.toml"))
            .context("the initial package profile requires a plain Lake TOML configuration")?;
        let raw_lock = crate::package_build::file_bytes(&source.join("lake-manifest.json"))?;
        let pins = LakeSourcePins::parse(&raw_lock)?;
        ensure!(
            pins.package() == inputs.package,
            "lockfile package differs from the selected build"
        );
        let projection = project_lake_overrides(
            &pins,
            closure,
            selected_packages,
            build_profile.override_version(),
        )?;
        let closure_sha256 = closure.digest()?;
        ensure!(
            projection.closure_plan_sha256() == closure_sha256
                && projection.source_lock_sha256() == pins.sha256()
                && projection.source_lock_bytes() == pins.bytes(),
            "generated Lake override differs from the selected inputs"
        );

        // Only these code-owned mount stubs are created in the source tree.
        // The executor mounts their parent RO and the exact generated children RW.
        fs::create_dir(source.join(".lake"))?;
        for child in ["build", "config", "packages"] {
            fs::create_dir(source.join(".lake").join(child))?;
        }
        write_new(&control.join("lake-config.toml"), b"")?;
        let manifests = closure
            .packages()
            .iter()
            .map(|p| p.manifest_sha256().to_string())
            .collect::<Vec<_>>();
        let override_sha256 = if manifests.is_empty() {
            None
        } else {
            write_new(&control.join("lake-packages.json"), projection.stock_json())?;
            Some(projection.stock_json_sha256().to_string())
        };
        let plan = PackageBuildPlan::prepare(
            work,
            toolchain,
            &manifests,
            override_sha256.as_deref(),
            timeout,
        )?;
        Ok(Self {
            plan,
            build_key,
            source_tree_sha256,
            source_lock_sha256: pins.sha256().to_owned(),
            closure_sha256,
            override_sha256,
            image_sha256: build_profile.verifier_image_sha256().to_owned(),
        })
    }

    /// Match the actual terminal executor evidence to the immutable build profile.
    /// This is an execution identity check, independent of whether Lean succeeded.
    pub fn check_execution(&self, image: &str, outcome: &Outcome) -> anyhow::Result<()> {
        ensure!(
            StrictDependencyReadback::pinned_digest(image) == Some(self.image_sha256.as_str()),
            "the actual executor image differs from the selected build profile"
        );
        ensure!(
            !outcome.timed_out
                && outcome.sandbox_error.is_none()
                && outcome
                    .kubernetes_pod_timing
                    .as_ref()
                    .and_then(|x| x.strict_dependency_readback.as_ref())
                    .is_some_and(|r| r.matches(image, outcome.exit_code, outcome.signal)),
            "the package build has no matching strict terminal execution evidence"
        );
        Ok(())
    }

    pub fn build_key(&self) -> &str {
        &self.build_key
    }
    pub fn source_tree_sha256(&self) -> &str {
        &self.source_tree_sha256
    }
    pub fn source_lock_sha256(&self) -> &str {
        &self.source_lock_sha256
    }
    pub fn closure_sha256(&self) -> &str {
        &self.closure_sha256
    }
    pub fn override_sha256(&self) -> Option<&str> {
        self.override_sha256.as_deref()
    }
    pub fn command(&self) -> &Command {
        self.plan.command()
    }
    pub fn mapping_path(&self) -> &Path {
        self.plan.mapping_path()
    }
    pub fn into_command(self) -> Command {
        self.plan.into_command()
    }
}
