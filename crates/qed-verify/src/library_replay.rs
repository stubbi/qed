//! The plan of a library image's replay (ADR 0048): the image's modules, split into roots that each
//! fit one step, and what binds the replay to the programs that check it.
//!
//! QED's counted module kernels take each name they are given as a prefix (ADR 0022): `M` covers
//! the module `M` and every module in `M`'s directory. A root is a list of such targets whose
//! modules together stay within a bound. A module with more modules under it than the bound cannot
//! be a target, since it would bring all of them into one step: its root checks instead that it
//! declares nothing (`=M`, from `qed-modcheck --report`), and the modules under it go to roots of
//! their own. In the Mathlib image those are umbrella files such as `Mathlib` itself, which import
//! every other module and declare nothing.
//!
//! QED no longer runs a replay (ADR 0058): the worker's loop that ran roots is gone. The plan and
//! the runner of a root ([`crate::pipeline::run_library_root`]) stay, so that the records of the
//! replay that ran stay readable against the rules they were made under, and the attack tests on a
//! root (`tests/attacks.rs`) stay in the corpus, which only grows (AGENTS.md).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env::{Environment, KernelInput};
pub use qed_core::library_replay::{KERNELS_SCHEMA, RECORD_SCHEMA, modules_sha256};

/// How a step gives its targets to a capable module kernel (ADR 0026): one process per target,
/// or every target in one process with one import. Both give the same verdicts; the mode is not
/// part of what a replay is keyed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    PerModule,
    Shared,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::PerModule => "per-module",
            Mode::Shared => "shared",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "per-module" => Some(Mode::PerModule),
            "shared" => Some(Mode::Shared),
            _ => None,
        }
    }
}

/// One root of a replay: the unit of a record, of a database row and of a set of steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    /// The root's name: its one target, `first..last` of several targets, or `=M` for a module
    /// checked to declare nothing.
    pub root: String,
    /// The names the counted kernels are given, in order. Empty for a `=M` root.
    pub targets: Vec<String>,
    /// The module with too many modules under it to be a target, whose last part must hold no
    /// constant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declares_nothing: Option<String>,
    /// Every module the root covers, sorted.
    pub modules: Vec<String>,
}

impl Root {
    pub fn modules_sha256(&self) -> String {
        modules_sha256(&self.modules)
    }
}

/// The compiled-module part files besides `.olean`. Lean v4.33.1 writes all four for a module
/// of the module system and none for any other (`Lean/Environment.lean`, `writeModule`).
pub const PARTS: [&str; 4] = [".olean.server", ".olean.private", ".ir", ".ir.sig"];

/// Every module of the library directories of `env` (`lean_path`; the toolchain's own modules are
/// not the library's), sorted. Fails on what no root could name: a link or special file, a part
/// without its `.olean`, or a module whose name has a part QED cannot pass to a kernel.
pub fn library_modules(env: &Environment) -> Result<Vec<String>, String> {
    let mut out = BTreeSet::new();
    for dir in &env.lean_path {
        for m in modules_in(dir)? {
            if !out.insert(m.clone()) {
                return Err(format!(
                    "module {m} is in two library directories of {}",
                    env.id
                ));
            }
        }
    }
    if out.is_empty() {
        return Err(format!("environment {} has no library module", env.id));
    }
    Ok(out.into_iter().collect())
}

/// The modules under one library directory, which must be reached without a link inside it.
fn modules_in(dir: &Path) -> Result<Vec<String>, String> {
    let mut modules = Vec::new();
    let mut parts_seen: BTreeSet<String> = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        for e in entries {
            let e = e.map_err(|e| format!("{}: {e}", d.display()))?;
            let p = e.path();
            let ft = e.file_type().map_err(|e| format!("{}: {e}", p.display()))?;
            if ft.is_symlink() {
                return Err(format!("the library holds a link: {}", p.display()));
            }
            if ft.is_dir() {
                stack.push(p);
                continue;
            }
            let file = e.file_name().to_string_lossy().into_owned();
            let stem = if let Some(stem) = file.strip_suffix(".olean") {
                stem
            } else if let Some(stem) = PARTS.iter().find_map(|s| file.strip_suffix(s)) {
                parts_seen.insert(name_of(dir, &d, stem)?);
                continue;
            } else {
                continue;
            };
            if !ft.is_file() {
                return Err(format!(
                    "the library holds a module that is not a file: {}",
                    p.display()
                ));
            }
            modules.push(name_of(dir, &d, stem)?);
        }
    }
    modules.sort();
    let named: BTreeSet<&String> = modules.iter().collect();
    if let Some(orphan) = parts_seen.iter().find(|m| !named.contains(m)) {
        return Err(format!(
            "the library holds parts of module {orphan} without its .olean"
        ));
    }
    Ok(modules)
}

/// The module name of file `<stem>.olean` in directory `d` under library directory `dir`, as the
/// kernels and `qed-modcheck` read it back ([`escaped`]).
fn name_of(dir: &Path, d: &Path, stem: &str) -> Result<String, String> {
    let rel = d.strip_prefix(dir).map_err(|e| e.to_string())?;
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.push(stem.to_string());
    escaped(&parts).map_err(|why| {
        format!(
            "the library holds a module QED cannot name for its kernels, {}: {why}",
            d.join(stem).display()
        )
    })
}

/// A module name that Lean's `String.toName` reads back as `components`: a component that is
/// not a plain identifier goes in `«»`. Formal Conjectures has modules such as
/// `FormalConjectures.ErdosProblems.«1»` and `FormalConjectures.Arxiv.«0805.3777».TensorRank`;
/// unescaped, `1` would be read as a number and `0805.3777` as two components. Refuses a
/// component with any character but ASCII letters, digits, `_`, `'`, `.` and `-`.
pub fn escaped(components: &[String]) -> Result<String, String> {
    if components.is_empty() {
        return Err("an empty name".into());
    }
    let mut out = Vec::with_capacity(components.len());
    for c in components {
        let plain = c
            .chars()
            .next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
            && c.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '\'');
        if plain {
            out.push(c.clone());
        } else if !c.is_empty()
            && c != "."
            && c != ".."
            && c.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '\'' | '.' | '-'))
        {
            out.push(format!("«{c}»"));
        } else {
            return Err(format!(
                "the part {c:?} has a character QED does not pass on"
            ));
        }
    }
    Ok(out.join("."))
}

/// A module name's components, split as Lean's `String.toName` splits it: at each dot outside
/// `«»`, with the `«»` removed.
pub fn components(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in name.chars() {
        match ch {
            '«' if !quoted => quoted = true,
            '»' if quoted => quoted = false,
            '.' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out
}

/// Split `modules` into roots of at most `max` modules each, in the order of their names'
/// components. Every module is in exactly one root. A module that has more than `max` modules
/// under it gets a root `=M` of its own (see the module documentation). Deterministic: the same
/// modules and bound give the same roots.
pub fn split(modules: &[String], max: usize) -> Vec<Root> {
    let max = max.max(1);
    let mut trie = Node::default();
    for m in modules {
        trie.insert(&components(m), m);
    }
    let mut items = Vec::new();
    for (part, child) in &trie.children {
        child.walk(&mut vec![part.clone()], max, &mut items);
    }
    pack(items, max)
}

#[derive(Default)]
struct Node {
    /// The module's name as the library lists it, when the node is a module.
    module: Option<String>,
    size: usize,
    children: BTreeMap<String, Node>,
}

enum Item {
    /// A kernel target and the modules it covers.
    Target(String, Vec<String>),
    /// A module that must declare nothing.
    Exact(String),
}

impl Node {
    fn insert(&mut self, parts: &[String], name: &str) {
        let mut node = self;
        for part in parts {
            node.size += 1;
            node = node.children.entry(part.clone()).or_default();
        }
        node.size += 1;
        node.module = Some(name.to_string());
    }

    fn walk(&self, prefix: &mut Vec<String>, max: usize, items: &mut Vec<Item>) {
        if self.size <= max {
            let mut covered = Vec::new();
            self.collect(&mut covered);
            // Every component was checked when the modules were listed.
            let target = escaped(prefix).unwrap_or_else(|_| prefix.join("."));
            items.push(Item::Target(target, covered));
            return;
        }
        if let Some(m) = &self.module {
            items.push(Item::Exact(m.clone()));
        }
        for (part, child) in &self.children {
            prefix.push(part.clone());
            child.walk(prefix, max, items);
            prefix.pop();
        }
    }

    fn collect(&self, out: &mut Vec<String>) {
        if let Some(m) = &self.module {
            out.push(m.clone());
        }
        for child in self.children.values() {
            child.collect(out);
        }
    }
}

/// Put consecutive targets in one root while their modules stay within `max`.
fn pack(items: Vec<Item>, max: usize) -> Vec<Root> {
    let mut roots = Vec::new();
    let mut targets: Vec<String> = Vec::new();
    let mut modules: Vec<String> = Vec::new();
    let close = |targets: &mut Vec<String>, modules: &mut Vec<String>, roots: &mut Vec<Root>| {
        if targets.is_empty() {
            return;
        }
        let root = match targets.as_slice() {
            [one] => one.clone(),
            [first, .., last] => format!("{first}..{last}"),
            [] => unreachable!("checked above"),
        };
        let mut covered = std::mem::take(modules);
        covered.sort();
        roots.push(Root {
            root,
            targets: std::mem::take(targets),
            declares_nothing: None,
            modules: covered,
        });
    };
    for item in items {
        match item {
            Item::Target(name, covered) => {
                if modules.len() + covered.len() > max {
                    close(&mut targets, &mut modules, &mut roots);
                }
                targets.push(name);
                modules.extend(covered);
            }
            Item::Exact(name) => {
                close(&mut targets, &mut modules, &mut roots);
                roots.push(Root {
                    root: format!("={name}"),
                    targets: vec![],
                    declares_nothing: Some(name.clone()),
                    modules: vec![name],
                });
            }
        }
    }
    close(&mut targets, &mut modules, &mut roots);
    roots
}

/// What a module of the library is made of on disk, as the trusted side checks it before any
/// program reads it: a regular `.olean`, and either no other part or all four (`.olean.server`,
/// `.olean.private`, `.ir`, `.ir.sig`). Lean's import reads a module's other parts only when its
/// first part says it belongs to the module system, while the counted kernels replay the last
/// part they find (ADR 0005, `n12_split_module_parts`); `qed-modcheck` then checks that the first
/// part says so exactly when the parts are there. Returns whether the module has parts.
pub fn module_parts(env: &Environment, module: &str) -> Result<bool, String> {
    let parts = components(module);
    if parts
        .iter()
        .any(|p| p.is_empty() || p == "." || p == ".." || p.contains('/'))
    {
        return Err(format!("{module} is no module name"));
    }
    let rel: PathBuf = parts.iter().collect();
    let root = parts[0].as_str();
    // Lean takes a module's root from the first directory that has it (ADR 0032).
    let dir = env
        .lean_path
        .iter()
        .find(|d| d.join(root).exists() || d.join(format!("{root}.olean")).exists())
        .ok_or_else(|| format!("module {module} is in no library directory"))?;
    let base = dir.join(rel);
    // Appended, never `with_extension`: a last component may hold a dot (`«0805.3777»`).
    let olean = PathBuf::from(format!("{}.olean", base.display()));
    match std::fs::symlink_metadata(&olean) {
        Ok(m) if m.file_type().is_file() => {}
        Ok(_) => return Err(format!("{} is not a regular file", olean.display())),
        Err(e) => return Err(format!("{}: {e}", olean.display())),
    }
    let mut present = Vec::new();
    for part in PARTS {
        let p = PathBuf::from(format!("{}{part}", base.display()));
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_file() => present.push(part),
            Ok(_) => return Err(format!("{} is not a regular file", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    match present.len() {
        0 => Ok(false),
        n if n == PARTS.len() => Ok(true),
        _ => Err(format!(
            "module {module} has {} of the parts {}; a module has its .olean alone or all five \
             parts, so that Lean's import and the counted kernels read the same data",
            present.join(", "),
            PARTS.join(", ")
        )),
    }
}

/// The version of QED's own rules that turn a replay's output into a root's verdict: the listing
/// and split of the modules (`library_modules`, `split`, [`halves`]), the parts check
/// (`module_parts`), the reading of `qed-modcheck`'s report with the `=M` rule, and the steps of a
/// root with what they mount and the classifiers that judge them (`pipeline::library_replay`). It
/// is part of `kernels_sha256`. Raise it with every change to them that can turn a root's pass,
/// fail or fault into another, so that the image is replayed again under the new rules (ADR 0048).
///
/// 2: a root's kernel step reads lean4lean's `at <declaration>: (kernel) …` lines, so a lean4lean
/// rejection is a fail and its stops are faults (14 Dec 2026).
///
/// 3: a root's kernel steps mount the root's empty `scratch` directory read-only, so that the
/// Kubernetes executor finds the run directory to run them in. Under 2 each of them faulted in
/// the cluster before it ran, and a root that faulted three times stays a fault under its key
/// (14 Dec 2026).
///
/// 4: a root's step that ends with exit code 128 and no reason but `Error` runs again with 16 GiB
/// and, in `shared` mode, then with one process per target, as after a memory kill
/// (`local::RUNTIME_ERROR_EXIT`): runsc 20261012.0 reports a memory kill so under the systemd
/// cgroup driver. Under 3 root `FormalConjectures.ErdosProblems.«184»..` faulted so on each of
/// its three attempts (15 Dec 2026).
///
/// 5: a root's step runs again with the memory of its attempt (the worker's
/// `QED_LIBRARY_REPLAY_MEMORY` until ADR 0058, by default 10, 16 and 20 GiB), a kernel step in `shared` mode no longer falls back to one process
/// per target, and a root of several targets that ran out of memory or time is split into its
/// [`halves`]. Under 4 the same root ended with exit code 128 at 16 GiB on each attempt; natively
/// its module `«231»` needs 13.2 GiB (19 Dec 2026).
pub const RULES: u32 = 5;

/// The two roots a root is split into when it ran out of memory or time with all it could use
/// (ADR 0048, decision 8): its targets in order, cut where the two sides hold the nearest to half
/// of its modules. Each half is named as [`split`] names a root, so a split root's modules are
/// covered by its halves and by nothing else. `None` for a `=M` root and for a root of one target:
/// a kernel target is a prefix (ADR 0022), so no name replays part of one target's modules.
pub fn halves(root: &Root) -> Option<[Root; 2]> {
    if root.declares_nothing.is_some() || root.targets.len() < 2 {
        return None;
    }
    let under: Vec<Vec<String>> = root
        .targets
        .iter()
        .map(|t| {
            let t = components(t);
            root.modules
                .iter()
                .filter(|m| components(m).starts_with(&t))
                .cloned()
                .collect()
        })
        .collect();
    // The plan gives each module to exactly one target; a root that does not is no root `split`
    // made, and is not split further.
    if under.iter().map(Vec::len).sum::<usize>() != root.modules.len() {
        return None;
    }
    let total = root.modules.len();
    let mut before = 0;
    let mut cut = 1;
    let mut best = usize::MAX;
    for (i, u) in under.iter().enumerate().take(under.len() - 1) {
        before += u.len();
        let off = (2 * before).abs_diff(total);
        if off < best {
            best = off;
            cut = i + 1;
        }
    }
    let half = |targets: &[String], under: &[Vec<String>]| {
        let mut modules: Vec<String> = under.iter().flatten().cloned().collect();
        modules.sort();
        Root {
            root: match targets {
                [one] => one.clone(),
                [first, .., last] => format!("{first}..{last}"),
                [] => unreachable!("each side keeps a target"),
            },
            targets: targets.to_vec(),
            declares_nothing: None,
            modules,
        }
    };
    Some([
        half(&root.targets[..cut], &under[..cut]),
        half(&root.targets[cut..], &under[cut..]),
    ])
}

/// The roots of `plan` with each root in `split` replaced by its [`halves`], and theirs in turn,
/// in the order of the plan. `split` names a root by its name and the SHA-256 of its modules, as
/// its row does. The same plan and splits give the same roots.
pub fn expand(plan: &[Root], split: &BTreeSet<(String, String)>) -> Vec<Root> {
    let mut out = Vec::with_capacity(plan.len());
    let mut stack: Vec<Root> = plan.iter().rev().cloned().collect();
    while let Some(root) = stack.pop() {
        let is_split = split.contains(&(root.root.clone(), root.modules_sha256()));
        match is_split.then(|| halves(&root)).flatten() {
            Some([first, second]) => {
                stack.push(second);
                stack.push(first);
            }
            None => out.push(root),
        }
    }
    out
}

/// What binds a replay to the programs that check it: the kernel profile's name, the toolchain,
/// each counted module kernel and the module check with the SHA-256 of its binary, and the
/// version of QED's own rules ([`RULES`]). A replay by other binaries or rules is another replay
/// (ADR 0048).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayKernels {
    pub schema: String,
    pub rules: u32,
    pub kernel_profile: String,
    pub toolchain: String,
    pub lean_githash: String,
    pub module_check_sha256: String,
    pub kernels: Vec<ReplayKernel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayKernel {
    pub name: String,
    pub family: String,
    pub own: bool,
    pub version: String,
    pub from: String,
    pub argv: Vec<String>,
    pub binary_sha256: String,
    pub shared_module_imports: bool,
}

impl ReplayKernels {
    /// The counted module kernels of `env`'s profile, with `lean_githash` from its reference
    /// table. Fails when the profile has none, or its module check cannot check a module's parts
    /// (`module_check_parts`).
    pub fn of(env: &Environment, lean_githash: &str) -> Result<ReplayKernels, String> {
        let check = env
            .module_check
            .as_ref()
            .ok_or_else(|| format!("environment {} names no module check", env.id))?;
        if !env.module_check_parts {
            return Err(format!(
                "environment {}: its qed-modcheck does not check a module's parts or write a \
                 report (`module_check_parts`); a library replay needs a verifier image that has \
                 it",
                env.id
            ));
        }
        let hash = |p: &Path| {
            let h = crate::pipeline::tool_sha256(p);
            if h.len() == 64 {
                Ok(h)
            } else {
                Err(format!("{} cannot be read", p.display()))
            }
        };
        let kernels = env
            .kernels
            .iter()
            .filter(|k| k.counts && k.input == KernelInput::Module)
            .map(|k| {
                let binary = k
                    .argv
                    .first()
                    .ok_or_else(|| format!("kernel {} has no command", k.name))?;
                Ok(ReplayKernel {
                    name: k.name.clone(),
                    family: k.family.clone().unwrap_or_else(|| k.name.clone()),
                    own: k.own,
                    version: k.version.clone(),
                    from: k.from.clone(),
                    argv: k.argv.clone(),
                    binary_sha256: hash(Path::new(binary))?,
                    shared_module_imports: k.shared_module_imports,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        if kernels.is_empty() {
            return Err(format!(
                "environment {} has no counted kernel that replays modules",
                env.id
            ));
        }
        if env
            .kernels
            .iter()
            .any(|k| k.counts && k.input != KernelInput::Module)
        {
            return Err(format!(
                "environment {}: a counted kernel reads exports or replays fresh; its runs check \
                 the library's declarations themselves",
                env.id
            ));
        }
        Ok(ReplayKernels {
            schema: KERNELS_SCHEMA.into(),
            rules: RULES,
            kernel_profile: env.kernel_profile.clone(),
            toolchain: env.toolchain.clone(),
            lean_githash: lean_githash.into(),
            module_check_sha256: hash(check)?,
            kernels,
        })
    }

    pub fn sha256(&self) -> String {
        qed_core::canonical::sha256_of_serializable(self).expect("strings serialize")
    }

    /// Each counted kernel's name with the SHA-256 of its binary, as a replay set names them.
    pub fn binaries(&self) -> BTreeMap<String, String> {
        self.kernels
            .iter()
            .map(|k| (k.name.clone(), k.binary_sha256.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests;
