//! Verification environments: a Lean toolchain, its libraries, the exporter, the kernels.
//!
//! An environment is described by a JSON file (`environment.json` in an environment image, or a
//! local file for development). The kernel list is the toolchain's measured profile: which kernels
//! run, on what (the export, or a compiled module), and whether their verdict counts. See
//! `docs/verification.md`, "Kernels per toolchain".

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a kernel reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelInput {
    /// The NDJSON export: every declaration the checked theorems depend on, library included.
    Export,
    /// A compiled module, replayed on top of its imports' compiled modules (`leanchecker M`): checks
    /// the module's own declarations. Used for toolchains whose own kernels read no export.
    Module,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelSpec {
    /// The step is named `kernel:<name>`.
    pub name: String,
    pub input: KernelInput,
    /// The command. `{export}` is the export file, `{module}` the module name, `{config}` a nanoda
    /// configuration QED writes for the export.
    pub argv: Vec<String>,
    /// The toolchain the binary comes from.
    pub from: String,
    pub version: String,
    /// False when the kernel's verdict is recorded but does not decide the run (see
    /// [`qed_core::run::StepRecord::counts`]).
    pub counts: bool,
    /// Why it does not count, or what it covers, in one line for the reader.
    pub note: String,
    /// `LEAN_PATH` and `LEAN_SYSROOT` for module kernels: the toolchain directory to use.
    #[serde(default)]
    pub toolchain_dir: Option<PathBuf>,
    /// The kernel declines exports with axioms other than the standard three (measured: con-leche
    /// exits 2 on a project's own axiom and on `sorryAx`). It then checks the export without the
    /// declarations that rest on such axioms, and the step records how many it left out.
    #[serde(default)]
    pub standard_axioms_only: bool,
    /// Kernels of one family share an implementation (Lean's checker and its paranoid mode); a
    /// verdict needs two families. Defaults to the kernel's name.
    #[serde(default)]
    pub family: Option<String>,
    /// The toolchain's own checker, which every listed declaration needs.
    #[serde(default)]
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparatorSpec {
    /// `lake` of a toolchain that has `lake comparator` (v4.36 or newer).
    pub lake: PathBuf,
    pub toolchain_dir: PathBuf,
    pub from: String,
    pub counts: bool,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// `<toolchain version>-<8 hex>`, as `environments.id`.
    pub id: String,
    pub toolchain: String,
    pub toolchain_dir: PathBuf,
    /// Library directories for `LEAN_PATH`, in order (Mathlib's build, its dependencies').
    #[serde(default)]
    pub lean_path: Vec<PathBuf>,
    /// Directories the sandbox mounts read-only besides the toolchain and `lean_path`.
    #[serde(default)]
    pub read_only: Vec<PathBuf>,
    /// Package name to git revision.
    #[serde(default)]
    pub packages: BTreeMap<String, String>,
    /// Where the environment's built packages are, one directory per package (a Lake
    /// `.lake/packages`). A project that pins a package at the revision the environment has uses it
    /// from here instead of fetching and building it again.
    #[serde(default)]
    pub packages_dir: Option<PathBuf>,
    /// Module roots the environment provides (`Init`, `Mathlib`, …): a candidate that imports
    /// anything else cannot be checked here.
    #[serde(default)]
    pub roots: Vec<String>,
    pub exporter: PathBuf,
    /// The reference table of the toolchain's own constants (`qed-verify reference`).
    pub reference: PathBuf,
    pub kernel_profile: String,
    pub kernels: Vec<KernelSpec>,
    #[serde(default)]
    pub comparator: Option<ComparatorSpec>,
    /// Image role to image reference with digest, recorded in attestations.
    #[serde(default)]
    pub images: BTreeMap<String, String>,
    /// Seconds a build, export or kernel step may take.
    #[serde(default = "default_timeout")]
    pub step_timeout_secs: u64,
}

fn default_timeout() -> u64 {
    1800
}

impl Environment {
    pub fn load(path: &Path) -> anyhow::Result<Environment> {
        let text = std::fs::read_to_string(path)?;
        let env: Environment = serde_json::from_str(&text)?;
        anyhow::ensure!(
            env.toolchain_dir.join("bin/lean").exists(),
            "no lean in {}",
            env.toolchain_dir.display()
        );
        Ok(env)
    }

    pub fn lean(&self) -> PathBuf {
        self.toolchain_dir.join("bin/lean")
    }

    /// `LEAN_PATH` for code built in this environment, with extra directories first.
    pub fn lean_path_with(&self, first: &[PathBuf]) -> String {
        let mut parts: Vec<String> = first.iter().map(|p| p.display().to_string()).collect();
        parts.extend(self.lean_path.iter().map(|p| p.display().to_string()));
        parts.push(self.toolchain_dir.join("lib/lean").display().to_string());
        parts.join(":")
    }

    /// Every directory a Lean process of this environment must read.
    pub fn mounts(&self) -> Vec<PathBuf> {
        let mut v = vec![self.toolchain_dir.clone()];
        v.extend(self.lean_path.iter().cloned());
        v.extend(self.read_only.iter().cloned());
        for k in &self.kernels {
            if let Some(d) = &k.toolchain_dir {
                v.push(d.clone());
            }
            if let Some(b) = k.argv.first()
                && let Some(parent) = Path::new(b).parent()
            {
                v.push(parent.to_path_buf());
            }
        }
        if let Some(c) = &self.comparator {
            v.push(c.toolchain_dir.clone());
        }
        if let Some(p) = self.exporter.parent() {
            v.push(p.to_path_buf());
        }
        v.sort();
        v.dedup();
        v
    }

    /// Whether `module` is provided by the environment (one of its roots, or below one).
    pub fn provides(&self, module: &str) -> bool {
        self.roots
            .iter()
            .any(|r| module == r || module.starts_with(&format!("{r}.")))
    }
}

/// The reference table of a toolchain: name to local hash ([`crate::export::Export::local_hash`])
/// of every constant of its `Init`, as QED's parser hashes them. Only `Init`: every module that is not a `prelude` file imports all of
/// it, so no module can declare another constant of one of its names. (`Std` is not imported
/// everywhere, and Lean names the auxiliary declarations it generates on demand after the
/// declaration they are for, so two modules that do not import each other can each generate their
/// own `_private.Init.….match_1_1`; measured, see docs/verification.md.)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reference {
    pub toolchain: String,
    pub lean_githash: String,
    pub export_sha256: String,
    pub constants: BTreeMap<String, String>,
}

impl Reference {
    pub fn load(path: &Path) -> anyhow::Result<(Reference, String)> {
        let bytes = std::fs::read(path)?;
        let sha = qed_core::sha256_hex(&bytes);
        Ok((serde_json::from_slice(&bytes)?, sha))
    }
}
