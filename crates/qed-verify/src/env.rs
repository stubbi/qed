//! Verification environments: a Lean toolchain, its libraries, the exporter, the kernels.
//!
//! An environment is described by a JSON file (`environment.json` in an environment image, or a
//! local file for development). The kernel list is the toolchain's measured profile: which kernels
//! run, on what (the export, or a compiled module), and whether their verdict counts. See
//! `docs/verification.md`, "Kernels per toolchain".

mod library;
pub use library::LibraryImage;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

/// The module roots of every toolchain's own library.
pub const CORE_ROOTS: [&str; 4] = ["Init", "Std", "Lean", "Lake"];

/// The module a fresh kernel replays: `qed-modcheck --root` writes it, importing the run's modules.
/// No module of a run may take its name.
pub const ROOT_MODULE: &str = "QedRoot";

/// What a kernel reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelInput {
    /// The NDJSON export: every declaration the checked theorems depend on, library included.
    Export,
    /// Compiled modules, each replayed on top of its imports' compiled modules. When the binary
    /// supports shared sequential imports, several modules can be given to one process. Used by
    /// library environments of toolchains whose own kernels read no export (ADR 0021, ADR 0026).
    Module,
    /// Every constant Lean's import loads for the run's modules, replayed into an empty environment
    /// (`qed-leanchecker --fresh QedRoot`, where `QedRoot` imports the run's modules and declares
    /// nothing): the environment's library included, so nothing compiled is taken as given.
    Fresh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelSpec {
    /// The step is named `kernel:<name>`.
    pub name: String,
    pub input: KernelInput,
    /// The command. `{export}` is the export file, `{module}` one module per process, `{modules}`
    /// the module list for a capable binary (one module at a time unless the trusted caller
    /// enables shared replay), `{root}` the root module of a fresh kernel, `{config}` a nanoda
    /// configuration QED writes for the export.
    pub argv: Vec<String>,
    /// The verifier image's binary supports sequential replay with shared imports (ADR 0026).
    /// An older image's descriptor omits this; its binaries require one process per module.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_module_imports: bool,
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
    /// The code that reads the kernel's input, such as the export parser it uses
    /// (`qed_core::listing::CountedKernel::reader`). A verdict needs two families that read with
    /// different code. Without one the kernel reads as its family's own; v4.33.1's and v4.36.0's
    /// environments name none, and keep the rule they were qualified under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    /// The kernel's export input (ADR 0056, decision 5), for checks of submitted exports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_input: Option<ExportInputSpec>,
}

/// How a counted kernel reads a kernel input (`qed.kernel-input/v1`,
/// docs/kernel-input.md): the command of a cold slot and of the one-shot step, to
/// which a slot that imports before its lease adds `--pool` or `--generic` and its modules, and
/// the parser it reads the canonical form with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportInputSpec {
    pub argv: Vec<String>,
    pub parser: ParserSpec,
}

/// A parser of the canonical form: the source file in stubbi/qed that holds it, and that file's
/// SHA-256. Two counted kernels with the same parser count as one family (decision 5, rule 2;
/// `qed_core::listing::enough`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParserSpec {
    pub source: String,
    pub path: String,
    pub sha256: String,
}

impl ParserSpec {
    /// The parser's identity in a step's outputs: `stubbi/qed:<path>@sha256:<hex>`.
    pub fn id(&self) -> String {
        format!("{}:{}@sha256:{}", self.source, self.path, self.sha256)
    }
}

/// Where a capable module kernel's command takes module names (ADR 0026): one per process by
/// default, or all names as separate arguments of one process when the caller enables it.
pub const MODULES: &str = "{modules}";

/// Where a legacy module kernel's command takes one module (ADR 0021).
pub const MODULE: &str = "{module}";

impl KernelSpec {
    fn module_placeholder(&self) -> &'static str {
        if self.shared_module_imports {
            MODULES
        } else {
            MODULE
        }
    }

    /// The module placeholder must match the binary's capability, occur once, and never be
    /// combined with the other form. Neither is an argument of a fresh or export kernel.
    pub fn check_placeholders(&self) -> anyhow::Result<()> {
        let count = |s: &str| self.argv.iter().filter(|a| *a == s).count();
        if self.input == KernelInput::Module {
            let expected = self.module_placeholder();
            anyhow::ensure!(
                count(expected) == 1 && count(MODULE) + count(MODULES) == 1,
                "kernel {}: a module kernel's command names `{expected}` once, according to \
                 shared_module_imports, and no other module placeholder",
                self.name
            );
        } else {
            anyhow::ensure!(
                count(MODULE) + count(MODULES) == 0,
                "kernel {}: only a module kernel's command can name `{MODULE}` or `{MODULES}`",
                self.name
            );
        }
        Ok(())
    }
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
    /// `qed-modcheck` of the same toolchain (deploy/lean): the check every run module passes
    /// before a kernel reads it, and the writer of a fresh kernel's root module. A profile whose
    /// counted kernels read modules needs it.
    #[serde(default)]
    pub module_check: Option<PathBuf>,
    /// The module check also refuses a module whose parts disagree with its first part's header
    /// and writes what each module holds with `--report` (ADR 0048). A library replay needs it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub module_check_parts: bool,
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
    /// Read the profile without requiring tools used by unrelated operations. Reference
    /// generation needs only the primary toolchain and exporter.
    pub fn read(path: &Path) -> anyhow::Result<Environment> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text).with_context(|| format!("read environment {}", path.display()))
    }

    /// Load the files needed for a complete local verdict. Missing advisory tools can report a
    /// fault during a run without invalidating a verdict from the counted kernels.
    pub fn load(path: &Path) -> anyhow::Result<Environment> {
        Self::load_for_run(path, false)
    }

    /// Read a mounted environment and check that its verification tools are installed. The trusted side
    /// lists the libraries for the module roots a run may not use ([`Environment::module_roots`])
    /// and hashes the tools for the attestation, so an environment with a library or a tool
    /// missing is refused instead of checking less. In a cluster the worker reads them from the
    /// verify image, mounted at the paths the image has (docs/decisions/0008-environment-images.md).
    pub fn load_mounted(path: &Path) -> anyhow::Result<Environment> {
        Self::load_for_run(path, true)
    }

    fn load_for_run(path: &Path, mounted: bool) -> anyhow::Result<Environment> {
        let env = Self::read(path)?;
        let missing = |what: &str, p: &Path| {
            anyhow::anyhow!(
                "environment {} ({}): {what} {} is not there; mount what the environment names at \
                 the same path, or remove the file",
                env.id,
                path.display(),
                p.display()
            )
        };
        let mut dirs = env.library_dirs();
        dirs.extend(env.packages_dir.iter().cloned());
        for d in &dirs {
            drop(std::fs::read_dir(d).with_context(|| {
                format!(
                    "environment {} ({}): list {}",
                    env.id,
                    path.display(),
                    d.display()
                )
            })?);
        }
        env.check_one_dir_per_root()?;
        let mut files = vec![env.lean(), env.exporter.clone()];
        if env
            .kernels
            .iter()
            .any(|kernel| kernel.counts && kernel.input != KernelInput::Export)
        {
            anyhow::ensure!(
                env.module_check.is_some(),
                "environment {} ({}): counted module kernels require module_check",
                env.id,
                path.display()
            );
        }
        files.extend(env.module_check.iter().cloned());
        files.extend(
            env.kernels
                .iter()
                .filter(|kernel| mounted || kernel.counts)
                .filter_map(|k| k.argv.first().map(PathBuf::from))
                .filter(|p| p.is_absolute()),
        );
        files.extend(
            env.comparator
                .iter()
                .filter(|comparator| mounted || comparator.counts)
                .map(|c| c.lake.clone()),
        );
        for f in &files {
            if !f.is_file() {
                return Err(missing("the file", f));
            }
        }
        for k in &env.kernels {
            k.check_placeholders()
                .with_context(|| format!("environment {} ({})", env.id, path.display()))?;
        }
        Ok(env)
    }

    pub fn lean(&self) -> PathBuf {
        self.toolchain_dir.join("bin/lean")
    }

    /// The environment's own library directories: the toolchain's, then `lean_path`.
    pub fn library_dirs(&self) -> Vec<PathBuf> {
        let mut v = vec![self.toolchain_dir.join("lib/lean")];
        v.extend(self.lean_path.iter().cloned());
        v
    }

    /// `LEAN_PATH` for a run: the environment's libraries (including the toolchain), then
    /// `env_libs` (its packages a project links), then the run's own libraries. Lean takes a module
    /// root from the first directory that has it, so with the environment first a run can never put
    /// its copy in place of one of the environment's modules; [`Environment::module_roots`] faults a
    /// run that tries. Lean v4.33.1 tries every directory before the one with a module's root, for
    /// each module. A single library directory holds more of an import closure's modules than the
    /// toolchain's, so it goes first. Older images with several directories keep the toolchain first
    /// until rebuilt (ADR 0032). Each root is in one of the environment's directories
    /// ([`Environment::check_one_dir_per_root`]), so the order does not change module resolution.
    pub fn lean_path(&self, env_libs: &[PathBuf], run: &[PathBuf]) -> String {
        let mut dirs = self.library_dirs();
        if self.lean_path.len() == 1 {
            dirs.swap(0, 1);
        }
        dirs.iter()
            .chain(env_libs)
            .chain(run)
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(":")
    }

    /// Fails when a module root is in two of the environment's own library directories, the
    /// toolchain's included (ADR 0032). Lean resolves a module by its root alone
    /// (`SearchPath.findWithExt`): the first directory with a directory `<root>` or a file
    /// `<root>.olean` gives the path. With every root in one directory, no order of these
    /// directories changes the file a module name resolves to.
    pub fn check_one_dir_per_root(&self) -> anyhow::Result<()> {
        let mut owner: BTreeMap<String, PathBuf> = BTreeMap::new();
        for dir in self.library_dirs() {
            for root in roots_in(&dir)? {
                if let Some(first) = owner.get(&root) {
                    anyhow::bail!(
                        "environment {}: module root {root} is in {} and in {}; each root must be \
                         in one library directory",
                        self.id,
                        first.display(),
                        dir.display()
                    );
                }
                owner.insert(root, dir.clone());
            }
        }
        Ok(())
    }

    /// The kernel profile of a library environment built on this core profile (ADR 0021). Each
    /// kernel that replays the whole import closure (`fresh`) replays the run's own modules on top
    /// of the library's compiled modules instead (`qed-leanchecker M1 M2 …`): the same binary,
    /// without `--fresh`. Binaries that support ADR 0026 can get every module in one process
    /// when the trusted caller enables shared replay. Otherwise they, like older binaries, get
    /// one process per module, as in ADR 0021. Fresh replay of a Mathlib closure did
    /// not finish within a step's time limit. The library's modules are taken as given in the run.
    /// Other kernels are kept as they are.
    pub fn library_profile(&self) -> anyhow::Result<(String, Vec<KernelSpec>)> {
        let mut kernels = self.kernels.clone();
        let mut fresh = 0;
        for k in kernels.iter_mut().filter(|k| k.input == KernelInput::Fresh) {
            k.check_placeholders()?;
            let count = |s: &str| k.argv.iter().filter(|a| *a == s).count();
            anyhow::ensure!(
                count("--fresh") == 1 && count("{root}") == 1,
                "kernel {} of {}: a fresh kernel's command must have `--fresh` and `{{root}}` once",
                k.name,
                self.id
            );
            let placeholder = k.module_placeholder();
            k.argv.retain(|a| a != "--fresh");
            for a in &mut k.argv {
                if a == "{root}" {
                    *a = placeholder.into();
                }
            }
            k.input = KernelInput::Module;
            k.note = format!(
                "{} replays the run's own modules, each on top of its imports' \
                 compiled modules, which this run takes as given",
                k.name
            );
            fresh += 1;
        }
        if fresh == 0 {
            return Ok((self.kernel_profile.clone(), kernels));
        }
        let profile = self.kernel_profile.replacen("-fresh", "-module-replay", 1);
        anyhow::ensure!(
            profile != self.kernel_profile,
            "{}: the kernel profile {} does not say `-fresh`",
            self.id,
            self.kernel_profile
        );
        Ok((profile, kernels))
    }

    /// Every module root the environment provides: the toolchain's four, the declared `roots`, and
    /// the name of each module file or directory at the top of its libraries and of `env_libs`. A
    /// module of a run under one of these would resolve to the environment's copy, or replace it.
    pub fn module_roots(&self, env_libs: &[PathBuf]) -> anyhow::Result<BTreeSet<String>> {
        let mut out: BTreeSet<String> = CORE_ROOTS.iter().map(|r| r.to_string()).collect();
        out.extend(self.roots.iter().cloned());
        for dir in self.library_dirs().iter().chain(env_libs) {
            out.extend(roots_in(dir)?);
        }
        Ok(out)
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
        if let Some(p) = self.module_check.as_ref().and_then(|m| m.parent()) {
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

/// The module roots at the top of a library directory: the name of each directory, and of each
/// file `<root>.olean…`. Module root entries must not be symbolic links (ADR 0022, ADR 0032).
/// The library directory itself can be reached through a link, as with a linked Lake package.
fn roots_in(dir: &Path) -> anyhow::Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("list module roots in {}", dir.display()))?;
    for e in entries {
        let e = e.with_context(|| format!("read module root in {}", dir.display()))?;
        let name = e.file_name().to_string_lossy().to_string();
        let kind = e
            .file_type()
            .with_context(|| format!("inspect module root {}", e.path().display()))?;
        let root = match name.split_once('.') {
            Some((root, ext)) if !kind.is_dir() && ext.starts_with("olean") && !root.is_empty() => {
                Some(root)
            }
            // Lean follows directory links during lookup. Refuse any extensionless link that
            // could be a root instead of silently omitting it from this scan.
            None if kind.is_dir() || kind.is_symlink() => Some(name.as_str()),
            _ => None,
        };
        if let Some(root) = root {
            anyhow::ensure!(
                !kind.is_symlink(),
                "module root {} must not be a symbolic link",
                e.path().display()
            );
            out.insert(root.to_string());
        }
    }
    Ok(out)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn env_at(toolchain: &Path, lean_path: Vec<PathBuf>) -> Environment {
        Environment {
            id: "t".into(),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            toolchain_dir: toolchain.to_path_buf(),
            lean_path,
            read_only: vec![],
            packages: BTreeMap::new(),
            packages_dir: None,
            roots: vec!["Mathlib".into()],
            exporter: PathBuf::from("/x/qed-export"),
            module_check: None,
            module_check_parts: false,
            reference: PathBuf::from("/x/reference.json"),
            kernel_profile: "p".into(),
            kernels: vec![],
            comparator: None,
            images: BTreeMap::new(),
            step_timeout_secs: 1,
        }
    }

    /// A toolchain with `bin/lean` and `lib/lean`, an exporter and one kernel, under `root`.
    fn complete_env(root: &Path) -> (PathBuf, Environment) {
        let tc = root.join("lean");
        std::fs::create_dir_all(tc.join("bin")).unwrap();
        std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
        for f in ["bin/lean", "bin/leanchecker", "bin/lake"] {
            std::fs::write(tc.join(f), b"").unwrap();
        }
        let lib = root.join("mathlib/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::create_dir_all(root.join("packages")).unwrap();
        std::fs::write(root.join("qed-export"), b"").unwrap();
        let mut e = env_at(&tc, vec![lib]);
        e.exporter = root.join("qed-export");
        e.packages_dir = Some(root.join("packages"));
        e.kernels = vec![KernelSpec {
            name: "lean".into(),
            input: KernelInput::Export,
            argv: vec![
                tc.join("bin/leanchecker").display().to_string(),
                "{export}".into(),
            ],
            shared_module_imports: false,
            from: "t".into(),
            version: "t".into(),
            counts: true,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: None,
            own: true,
            reader: None,
            export_input: None,
        }];
        e.comparator = Some(ComparatorSpec {
            lake: tc.join("bin/lake"),
            toolchain_dir: tc.clone(),
            from: "t".into(),
            counts: true,
            note: String::new(),
        });
        let file = root.join("env-t.json");
        std::fs::write(&file, serde_json::to_vec(&e).unwrap()).unwrap();
        (file, e)
    }

    #[test]
    fn a_complete_environment_loads() {
        let t = tempfile::tempdir().unwrap();
        let (file, e) = complete_env(t.path());
        assert_eq!(Environment::load(&file).unwrap(), e);
    }

    #[test]
    fn local_runs_can_report_missing_advisory_tools() {
        let t = tempfile::tempdir().unwrap();
        let (file, mut env) = complete_env(t.path());
        let mut advisory = env.kernels[0].clone();
        advisory.counts = false;
        advisory.argv[0] = t.path().join("advisory-checker").display().to_string();
        env.kernels.push(advisory);
        let comparator = env.comparator.as_mut().unwrap();
        comparator.counts = false;
        comparator.lake = t.path().join("advisory-lake");
        std::fs::write(&file, serde_json::to_vec(&env).unwrap()).unwrap();

        assert_eq!(Environment::load(&file).unwrap(), env);
        let error = Environment::load_mounted(&file).unwrap_err();
        assert!(error.to_string().contains("advisory-checker"));
    }

    #[test]
    fn fresh_replay_requires_an_installed_module_checker() {
        let t = tempfile::tempdir().unwrap();
        let (file, mut env) = complete_env(t.path());
        env.kernels[0].input = KernelInput::Fresh;
        std::fs::write(&file, serde_json::to_vec(&env).unwrap()).unwrap();
        let error = Environment::load(&file).unwrap_err();
        assert!(error.to_string().contains("require module_check"));

        let checker = t.path().join("qed-modcheck");
        env.module_check = Some(checker.clone());
        std::fs::write(&file, serde_json::to_vec(&env).unwrap()).unwrap();
        let error = Environment::load(&file).unwrap_err();
        assert!(error.to_string().contains("qed-modcheck"));

        std::fs::write(checker, b"").unwrap();
        assert_eq!(Environment::load(&file).unwrap(), env);
    }

    /// Upstream `leanchecker` and lean4lean list and resolve every `.olean` of the search path
    /// before they replay a module: most of each module's replay time under gVisor with Mathlib's
    /// (ADR 0022). The replaying kernels must be QED's builds, which look a module up from its own
    /// file and directory.
    #[test]
    fn module_replay_finds_modules_without_listing_the_search_path() {
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let (_, kernels) = core.library_profile().unwrap();
        let replaying: Vec<&str> = kernels
            .iter()
            .filter(|k| k.input == KernelInput::Module)
            .map(|k| k.argv[0].as_str())
            .collect();
        assert_eq!(
            replaying,
            [
                "/opt/qed-export/v4.33.1/bin/qed-leanchecker",
                "/opt/lean4lean/v4.33.1/bin/qed-lean4lean"
            ]
        );
    }

    /// ADR 0056, decision 5, rule 2: the environment names each counted kernel's export input
    /// parser by the SHA-256 of its source file, and the file in the repository is that file. No
    /// two counted kernels name one parser. A library profile keeps each kernel's export input.
    #[test]
    fn the_export_inputs_name_their_parsers_by_hash() {
        use sha2::{Digest, Sha256};
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut parsers = std::collections::BTreeSet::new();
        let mut named = 0;
        for k in core.kernels.iter().filter(|k| k.counts) {
            let Some(e) = &k.export_input else { continue };
            named += 1;
            assert_eq!(e.parser.source, "stubbi/qed");
            let bytes = std::fs::read(root.join(&e.parser.path)).unwrap();
            assert_eq!(
                hex::encode(Sha256::digest(&bytes)),
                e.parser.sha256,
                "{}: {} has changed; name its new SHA-256 in the environment file",
                k.name,
                e.parser.path
            );
            assert!(parsers.insert(e.parser.id()), "{} shares a parser", k.name);
            assert!(!e.argv.is_empty());
        }
        assert_eq!(named, 2, "both counted kernels of v4.33.1 read exports");
        let (_, library) = core.library_profile().unwrap();
        for (l, c) in library.iter().zip(&core.kernels) {
            assert_eq!(l.export_input, c.export_input);
        }
        assert!(
            core.kernels
                .iter()
                .all(|k| k.counts || k.export_input.is_none())
        );
    }

    #[test]
    fn a_library_replays_the_runs_modules_on_top_of_its_own() {
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let (profile, kernels) = core.library_profile().unwrap();
        assert_eq!(core.kernel_profile, "v4.33-fresh+v4.36-advisory");
        assert_eq!(profile, "v4.33-module-replay+v4.36-advisory");
        assert_eq!(kernels.len(), core.kernels.len());
        for (k, c) in kernels.iter().zip(&core.kernels) {
            assert_eq!(
                (&k.name, k.counts, &k.family, k.own),
                (&c.name, c.counts, &c.family, c.own)
            );
            if c.input == KernelInput::Fresh {
                assert_eq!(k.input, KernelInput::Module);
                let replay: Vec<&str> = c
                    .argv
                    .iter()
                    .filter(|a| *a != "--fresh")
                    .map(|a| if a == "{root}" { MODULES } else { a })
                    .collect();
                assert_eq!(k.argv, replay);
                assert!(k.note.ends_with("this run takes as given"), "{}", k.note);
            } else {
                assert_eq!(k, c);
            }
        }
        assert_eq!(
            kernels
                .iter()
                .filter(|k| k.counts)
                .map(|k| k.input)
                .collect::<Vec<_>>(),
            [KernelInput::Module, KernelInput::Module]
        );

        let v436: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.36.0-core.json"
        ))
        .unwrap();
        assert_eq!(
            v436.library_profile().unwrap(),
            (v436.kernel_profile.clone(), v436.kernels.clone())
        );

        let mut odd = core.clone();
        odd.kernels[0].argv.push("{root}".into());
        assert!(odd.library_profile().is_err());
        let mut odd = core.clone();
        odd.kernel_profile = "v4.33-closure".into();
        assert!(odd.library_profile().is_err());
    }

    /// lean4lean bounds the head unfoldings of one `whnf` call, at 100,000 by default, and the
    /// steps of one lazy delta reduction, at 1,000; Lean's kernel bounds neither in a replay. The
    /// counted lean4lean runs with more of both fuels, in the core profile and in the library
    /// profile derived from it (ADR 0050).
    #[test]
    fn the_counted_lean4lean_has_the_fuel_leans_kernel_does_not_bound() {
        const FUEL: [&str; 2] = ["--config:whnf=1000000000", "--config:lazyDelta=1000000000"];
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let (_, library) = core.library_profile().unwrap();
        for kernels in [&core.kernels, &library] {
            let lean4lean: Vec<&KernelSpec> = kernels
                .iter()
                .filter(|k| k.argv[0].ends_with("/qed-lean4lean"))
                .collect();
            assert_eq!(lean4lean.len(), 1);
            let k = lean4lean[0];
            assert!(k.counts, "{}", k.name);
            for fuel in FUEL {
                assert_eq!(
                    k.argv.iter().filter(|a| *a == fuel).count(),
                    1,
                    "{fuel}: {:?}",
                    k.argv
                );
            }
            assert!(
                !k.argv
                    .iter()
                    .any(|a| a.starts_with("--config") && !FUEL.contains(&a.as_str())),
                "only the fuel a measurement asked for: {:?}",
                k.argv
            );
            k.check_placeholders().unwrap();
        }
    }

    /// A capable library profile supports replaying all modules in one process when opted in;
    /// the profile's note describes coverage, not which mode the worker chose.
    #[test]
    fn a_library_profile_advertises_shared_replay_capability() {
        let core: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let (_, kernels) = core.library_profile().unwrap();
        let module_kernels: Vec<&KernelSpec> = kernels
            .iter()
            .filter(|k| k.input == KernelInput::Module)
            .collect();
        assert_eq!(module_kernels.len(), 2);
        for k in module_kernels {
            let count = |s: &str| k.argv.iter().filter(|a| *a == s).count();
            assert!(k.shared_module_imports, "{}", k.name);
            assert_eq!(count("{modules}"), 1, "{}", k.name);
            assert_eq!(count("{module}") + count("{root}") + count("--fresh"), 0);
            assert!(k.note.ends_with("this run takes as given"), "{}", k.note);
            assert!(
                k.from.contains("one import for several modules"),
                "{}: the attestation's `from` says which build replays the modules: {}",
                k.name,
                k.from
            );
        }

        let mut odd = core.clone();
        odd.kernels[0].argv.push("{modules}".into());
        assert!(odd.library_profile().is_err());
    }

    /// An older core descriptor omits the shared replay capability. A new worker loading that
    /// descriptor must continue to launch the legacy binaries one module per process.
    #[test]
    fn a_legacy_core_descriptor_keeps_one_process_per_module() {
        let mut descriptor: serde_json::Value = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        for k in descriptor["kernels"].as_array_mut().unwrap() {
            k.as_object_mut().unwrap().remove("shared_module_imports");
        }
        let core: Environment = serde_json::from_value(descriptor).unwrap();
        let (_, kernels) = core.library_profile().unwrap();
        let module_kernels: Vec<_> = kernels
            .iter()
            .filter(|k| k.input == KernelInput::Module)
            .collect();
        assert_eq!(module_kernels.len(), 2);
        for k in module_kernels {
            assert!(!k.shared_module_imports);
            let fresh = core.kernels.iter().find(|c| c.name == k.name).unwrap();
            let replay: Vec<&str> = fresh
                .argv
                .iter()
                .filter(|a| *a != "--fresh")
                .map(|a| if a == "{root}" { MODULE } else { a })
                .collect();
            assert_eq!(k.argv, replay);
            assert!(k.note.ends_with("this run takes as given"));
            k.check_placeholders().unwrap();
        }
    }

    /// The module form must match the binary's declared capability. Fresh and export kernels may
    /// not name either module placeholder.
    #[test]
    fn a_module_placeholder_must_match_the_binary_capability() {
        let t = tempfile::tempdir().unwrap();
        let (file, mut env) = complete_env(t.path());
        let checker = t.path().join("qed-modcheck");
        std::fs::write(&checker, b"").unwrap();
        env.module_check = Some(checker);
        let load = |argv: &[&str], input: KernelInput, shared: bool| {
            let mut env = env.clone();
            env.kernels[0].input = input;
            env.kernels[0].shared_module_imports = shared;
            env.kernels[0].argv.truncate(1);
            env.kernels[0]
                .argv
                .extend(argv.iter().map(|a| a.to_string()));
            std::fs::write(&file, serde_json::to_vec(&env).unwrap()).unwrap();
            Environment::load(&file)
        };
        for (shared, expected, other) in [(true, MODULES, MODULE), (false, MODULE, MODULES)] {
            assert!(load(&[expected], KernelInput::Module, shared).is_ok());
            for argv in [&[other][..], &[expected, other], &[], &[expected, expected]] {
                let e = load(argv, KernelInput::Module, shared).unwrap_err();
                assert!(format!("{e:#}").contains(expected), "{argv:?}: {e:#}");
            }
            for input in [KernelInput::Export, KernelInput::Fresh] {
                assert!(load(&[expected], input, shared).is_err());
            }
        }
    }

    /// The trusted side lists the libraries for the module roots a run may not use, and the worker
    /// hashes the tools. An environment whose files are not all there must not load: it would
    /// silently allow roots it cannot see.
    #[test]
    fn an_environment_with_a_file_missing_is_refused() {
        for missing in [
            "mathlib/lib",
            "lean/lib/lean",
            "packages",
            "qed-export",
            "lean/bin/leanchecker",
            "lean/bin/lake",
        ] {
            let t = tempfile::tempdir().unwrap();
            let (file, _) = complete_env(t.path());
            let path = t.path().join(missing);
            if path.is_dir() {
                std::fs::remove_dir_all(&path).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            let err = Environment::load(&file).unwrap_err().to_string();
            assert!(
                err.contains(&path.display().to_string()),
                "{missing}: {err}"
            );
            assert!(err.contains("environment t"), "{missing}: {err}");
        }
    }

    /// The environments the verify image carries (deploy/verify/environments) name the paths its
    /// Dockerfile puts there, and the worker reads them from the same paths.
    #[test]
    fn the_verify_images_environments_name_its_paths() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/verify/environments");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let Some(id) = name
                .strip_prefix("env-")
                .and_then(|n| n.strip_suffix(".json"))
            else {
                continue;
            };
            let e: Environment = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let version = id
                .strip_prefix('v')
                .and_then(|v| v.strip_suffix("-core"))
                .unwrap();
            assert_eq!(e.id, id);
            assert_eq!(e.toolchain, format!("leanprover/lean4:v{version}"));
            assert_eq!(
                e.toolchain_dir,
                PathBuf::from(format!("/opt/lean/v{version}"))
            );
            assert_eq!(
                e.exporter,
                PathBuf::from(format!("/opt/qed-export/v{version}/bin/qed-export"))
            );
            assert_eq!(
                e.reference,
                PathBuf::from(format!("/opt/qed/environments/reference-v{version}.json"))
            );
            assert!(e.lean_path.is_empty() && e.packages.is_empty() && e.packages_dir.is_none());
            assert_eq!(e.roots, CORE_ROOTS.map(String::from).to_vec());
            assert!(e.kernels.iter().any(|k| k.counts && k.own));
            // The toolchains, lean4lean, and QED's own builds of a checker (ADR 0022).
            for k in &e.kernels {
                assert!(
                    k.argv[0].starts_with("/opt/lean/v")
                        || k.argv[0].starts_with("/opt/lean4lean/")
                        || k.argv[0].starts_with(&format!("/opt/qed-export/v{version}/bin/")),
                    "{id}: {}",
                    k.argv[0]
                );
            }
            for d in e.mounts() {
                assert!(d.starts_with("/opt/"), "{id}: {}", d.display());
            }
            seen += 1;
        }
        assert_eq!(seen, 4, "the four core environments");
    }

    /// Two counted families must read a run with different code (`qed_core::listing`). The new
    /// profiles name each kernel's reader: Lean's checker and QED's lean4lean read the export with
    /// lean4export's parser, so on v4.35.0 a declaration that con-leche and con-ron decline (other
    /// axioms) is not listed, and on v4.37.1 nanoda reads it on its own. v4.33.1's and v4.36.0's
    /// files name none, so their new runs read as every recorded run does (owner decision of
    /// 19 Dec 2026).
    #[test]
    fn the_new_profiles_name_their_readers_and_the_others_keep_their_rule() {
        use qed_core::listing::{CountedKernel, judge};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/verify/environments");
        let other = vec!["Demo.big".to_string()];
        for (id, named, standard, conditional) in [
            ("v4.33.1-core", false, "verified", "conditional"),
            ("v4.35.0-core", true, "verified", "unchecked"),
            ("v4.36.0-core", false, "verified", "conditional"),
            ("v4.37.1-core", true, "verified", "conditional"),
        ] {
            let file = dir.join(format!("env-{id}.json"));
            let e: Environment = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            for k in &e.kernels {
                assert_eq!(k.reader.is_some(), named, "{id}: {}", k.name);
            }
            let counted: Vec<CountedKernel> = e
                .kernels
                .iter()
                .filter(|k| k.counts)
                .map(|k| {
                    let family = k.family.clone().unwrap_or_else(|| k.name.clone());
                    CountedKernel {
                        name: format!("kernel:{}", k.name),
                        parser: None,
                        reader: k.reader.clone().unwrap_or_else(|| family.clone()),
                        family,
                        own: k.own,
                        standard_axioms_only: k.standard_axioms_only,
                    }
                })
                .collect();
            assert_eq!(judge(&[], &counted).status, standard, "{id}");
            assert_eq!(judge(&other, &counted).status, conditional, "{id}");
        }
    }

    /// ADR 0032: the library's one directory holds most of an import closure's modules, so it is
    /// tried first; the run's own libraries come after everything the environment has.
    #[test]
    fn the_library_comes_first_then_the_toolchain_then_the_run() {
        let e = env_at(Path::new("/tc"), vec![PathBuf::from("/env/lib/lean")]);
        assert_eq!(
            e.lean_path(&[PathBuf::from("/env/pkg")], &[PathBuf::from("/run/lib")]),
            "/env/lib/lean:/tc/lib/lean:/env/pkg:/run/lib"
        );
        let core = env_at(Path::new("/tc"), vec![]);
        assert_eq!(core.lean_path(&[], &[]), "/tc/lib/lean");
    }

    /// Older library images keep the toolchain first until they are rebuilt and pinned.
    #[test]
    fn multiple_library_directories_keep_the_toolchain_first() {
        let legacy = env_at(
            Path::new("/tc"),
            vec![
                PathBuf::from("/env/batteries"),
                PathBuf::from("/env/mathlib"),
            ],
        );
        assert_eq!(
            legacy.lean_path(&[PathBuf::from("/env/pkg")], &[PathBuf::from("/run/lib")]),
            "/tc/lib/lean:/env/batteries:/env/mathlib:/env/pkg:/run/lib"
        );
    }

    /// ADR 0032: with each root in one directory, the order of `LEAN_PATH` cannot change the file a
    /// module name resolves to.
    #[test]
    fn a_module_root_is_in_one_library_directory() {
        let t = tempfile::tempdir().unwrap();
        let tc = t.path().join("tc");
        std::fs::create_dir_all(tc.join("lib/lean/Init")).unwrap();
        std::fs::write(tc.join("lib/lean/Lean.olean"), b"").unwrap();
        let lib = |name: &str, entries: &[&str]| {
            let d = t.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            for e in entries {
                if let Some(dir) = e.strip_suffix('/') {
                    std::fs::create_dir_all(d.join(dir)).unwrap();
                } else {
                    std::fs::write(d.join(e), b"").unwrap();
                }
            }
            d
        };
        let merged = lib(
            "merged",
            &["Mathlib/", "Mathlib.olean", "Aesop.olean.server"],
        );
        assert!(
            env_at(&tc, vec![merged.clone()])
                .check_one_dir_per_root()
                .is_ok()
        );
        for (name, entries) in [
            ("again-dir", &["Mathlib/"][..]),
            ("again-file", &["Aesop.olean"][..]),
            ("toolchain-dir", &["Init/"][..]),
            ("toolchain-file", &["Lean.olean.private"][..]),
        ] {
            let other = lib(name, entries);
            let e = env_at(&tc, vec![merged.clone(), other]);
            let err = e.check_one_dir_per_root().unwrap_err().to_string();
            assert!(err.contains("is in"), "{name}: {err}");
        }
        let unrelated = lib("unrelated", &["Mathlib.ilean", "libMathlib.a"]);
        assert!(
            env_at(&tc, vec![merged, unrelated])
                .check_one_dir_per_root()
                .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn linked_module_root_entries_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let library = t.path().join("lib");
        let target = t.path().join("modules");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let link = library.join("Example");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = roots_in(&library).unwrap_err().to_string();
        assert!(
            err.contains("symbolic link") && err.contains("Example"),
            "{err}"
        );
        std::fs::remove_file(link).unwrap();

        let module = target.join("Example.olean");
        std::fs::write(&module, b"").unwrap();
        std::os::unix::fs::symlink(module, library.join("Example.olean")).unwrap();
        let err = roots_in(&library).unwrap_err().to_string();
        assert!(
            err.contains("symbolic link") && err.contains("Example.olean"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn library_path_and_native_artifact_links_are_allowed() {
        let t = tempfile::tempdir().unwrap();
        let library = t.path().join("lib");
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(library.join("Example.olean"), b"").unwrap();
        std::fs::write(library.join("libExample.so.1"), b"").unwrap();
        std::os::unix::fs::symlink("libExample.so.1", library.join("libExample.so")).unwrap();
        let linked = t.path().join("linked");
        std::os::unix::fs::symlink(library, &linked).unwrap();
        assert_eq!(
            roots_in(&linked).unwrap(),
            BTreeSet::from(["Example".to_string()])
        );
    }

    #[test]
    fn module_roots_are_read_from_the_libraries() {
        let t = tempfile::tempdir().unwrap();
        let tc = t.path().join("tc");
        let lib = tc.join("lib/lean");
        std::fs::create_dir_all(lib.join("Init")).unwrap();
        for f in [
            "Init.olean",
            "LakeMain.olean.server",
            "libInit.a",
            "Leanc.ilean",
        ] {
            std::fs::write(lib.join(f), b"").unwrap();
        }
        let pkg = t.path().join("base");
        std::fs::create_dir_all(pkg.join("Base")).unwrap();
        std::fs::write(pkg.join("Top.olean"), b"").unwrap();
        let e = env_at(&tc, vec![]);
        let roots = e.module_roots(&[pkg]).unwrap();
        for r in [
            "Init", "Std", "Lean", "Lake", "Mathlib", "LakeMain", "Base", "Top",
        ] {
            assert!(roots.contains(r), "{r} in {roots:?}");
        }
        for r in ["libInit", "Leanc", "lib"] {
            assert!(!roots.contains(r), "{r} in {roots:?}");
        }
        let absent = t.path().join("missing-library");
        assert!(e.module_roots(&[absent]).is_err());
    }
}
