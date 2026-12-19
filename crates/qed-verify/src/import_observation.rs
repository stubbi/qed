//! Bind the sandboxed, pinned Lean import observation to the worker's exact input files.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

mod frozen;
pub use frozen::{FrozenImportHashStats, FrozenImportHashes};

pub const SCHEMA: &str = "qed.module-import-observation/v2";
pub const LEAN4LEAN_SCHEMA: &str = "qed.lean4lean-module-import-observation/v2";
pub const LEAN4LEAN_PIN: &str = "61ff34ddcc852e9cec61a73f3e688b6b2011b78e";
pub const LEAN_PIN: &str = "819816b2e0a3bf405af45ae5c7af2491d8f5bee6";
const MAX_REPORT: u64 = 16 << 20;
const MAX_REGIONS: usize = 10240;
const MAX_PART: u64 = 32 << 20;
const MAX_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Fresh,
    Module,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observer {
    Lean,
    Lean4Lean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootRole {
    Toolchain,
    Dependency,
    Challenge,
    Solution,
    Synthetic,
}

#[derive(Debug, Clone)]
pub struct Root {
    pub path: PathBuf,
    pub role: RootRole,
}

// A separately qualified ordinary package profile: exact fixed root slots, with
// one slot per already selected immutable dependency. Other observation modes
// continue to require role uniqueness and do not gain this layout.
pub(super) use qed_core::package::MAX_REGISTRY_CAPTURE_DEPENDENCIES as MAX_PACKAGE_DEPENDENCIES;
pub(super) fn package_root_role(index: usize, dependencies: usize, mode: Mode) -> Option<RootRole> {
    if !(1..=MAX_PACKAGE_DEPENDENCIES).contains(&dependencies) {
        return None;
    }
    match index {
        0 => Some(RootRole::Toolchain),
        1 => Some(RootRole::Solution),
        i if i < 2 + dependencies => Some(RootRole::Dependency),
        i if i == 2 + dependencies && mode == Mode::Fresh => Some(RootRole::Synthetic),
        _ => None,
    }
}
pub(super) fn package_root_count(dependencies: usize, mode: Mode) -> usize {
    2 + dependencies + usize::from(mode == Mode::Fresh)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub module: String,
    pub import_all: bool,
    pub is_exported: bool,
    pub is_meta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Region {
    pub root_index: usize,
    pub path: String,
    pub part: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveModule {
    pub module: String,
    pub import_all: bool,
    pub is_exported: bool,
    pub is_meta: bool,
    pub has_data: bool,
    pub ir_phases: String,
    pub needs_ir_trans: bool,
    pub data_is_module: bool,
    pub declared_imports: Vec<Import>,
    pub oleans: Vec<Region>,
    pub ir_parts: Vec<Region>,
    pub main_data_candidates: Vec<usize>,
    #[serde(deserialize_with = "required_option")]
    pub ir_data_candidates: Option<Vec<usize>>,
    #[serde(deserialize_with = "required_option")]
    pub server_data_candidates: Option<Vec<usize>>,
    #[serde(deserialize_with = "required_option")]
    pub run_declared_names: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub schema: String,
    pub lean_githash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lean4lean_commit: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_nullable"
    )]
    pub finalized_main_module: Option<Option<String>>,
    pub mode: Mode,
    pub target: String,
    pub roots: Vec<PathBuf>,
    pub toolchain_root_index: usize,
    pub effective_search_order: Vec<usize>,
    pub global_level: String,
    pub import_state: String,
    pub finalizer: String,
    pub load_ir_sig: bool,
    pub finalized_is_module: bool,
    pub trust_level: u64,
    pub direct_imports: Vec<Import>,
    pub target_loaded_oleans: Vec<Region>,
    #[serde(deserialize_with = "required_option")]
    pub target_replay_part_index: Option<usize>,
    #[serde(deserialize_with = "required_option")]
    pub target_run_declared_names: Option<Vec<String>>,
    pub modules: Vec<EffectiveModule>,
    pub finalized_regions: Vec<Region>,
    pub ambiguous_loaded_data_choices: bool,
    pub ordinary_names_disjoint: bool,
    pub ordinary_selected_constants_match: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundPart {
    pub region: Region,
    pub role: RootRole,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundObservation {
    pub observation: Observation,
    /// All loaded olean/IR regions in group order, then the standalone module target.
    /// Lean4Lean module finalization does not place the loaded IR regions in its header.
    pub parts: Vec<BoundPart>,
}

fn required_option<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d)
}

fn present_nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(d)?))
}

pub fn read(path: &Path) -> anyhow::Result<Observation> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_REPORT + 1)
        .read_to_end(&mut bytes)?;
    parse(&bytes)
}

/// Parse measured bytes from a bounded, independently frozen output file.
pub fn parse(bytes: &[u8]) -> anyhow::Result<Observation> {
    ensure!(
        (bytes.len() as u64) <= MAX_REPORT,
        "import observation exceeds its size bound"
    );
    let report: Observation =
        serde_json::from_slice(bytes).context("read the bounded import observation")?;
    let raw: serde_json::Value = serde_json::from_slice(bytes)?;
    let has_lean4lean_fields =
        raw.get("lean4lean_commit").is_some() && raw.get("finalized_main_module").is_some();
    let no_lean4lean_fields =
        raw.get("lean4lean_commit").is_none() && raw.get("finalized_main_module").is_none();
    ensure!(
        (report.schema == SCHEMA && no_lean4lean_fields)
            || (report.schema == LEAN4LEAN_SCHEMA && has_lean4lean_fields),
        "import observation schema-specific fields differ"
    );
    Ok(report)
}

fn portable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && name.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 128
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

fn check_imports(imports: &[Import]) -> anyhow::Result<()> {
    ensure!(
        imports.len() <= 256 && imports.iter().all(|i| portable(&i.module)),
        "import observation has an unsupported declared import"
    );
    Ok(())
}

fn check_names(names: &[String], total: &mut usize) -> anyhow::Result<()> {
    *total += names.len();
    let unique: BTreeSet<_> = names.iter().collect();
    ensure!(
        *total <= 8192
            && unique.len() == names.len()
            && names.iter().all(|n| !n.is_empty() && n.len() <= 2048),
        "import observation has an invalid ordinary declaration inventory"
    );
    Ok(())
}

fn check_group(
    module: &str,
    group: &[Region],
    allowed: &[&str],
    roots: &[Root],
) -> anyhow::Result<()> {
    ensure!(
        group.len() <= allowed.len(),
        "import observation has too many region parts"
    );
    let prefix = module.replace('.', "/");
    for (region, kind) in group.iter().zip(allowed) {
        ensure!(
            region.root_index < roots.len()
                && &region.part == kind
                && region.path == format!("{prefix}.{kind}")
                && region.bytes > 0
                && region.bytes <= MAX_PART,
            "import observation has an invalid region slot"
        );
    }
    Ok(())
}

fn ordinary_part(module: &str, r: &Region, roots: &[Root]) -> anyhow::Result<()> {
    let root = &roots[r.root_index];
    ensure!(
        root.role != RootRole::Toolchain,
        "ordinary run part is in the toolchain"
    );
    let prefix = module.replace('.', "/");
    for suffix in ["olean.server", "olean.private", "ir.sig", "ir"] {
        let path = root.path.join(format!("{prefix}.{suffix}"));
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => anyhow::bail!("ordinary run module has an additional part"),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    nlink: u64,
    mode: u32,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl From<&std::fs::Metadata> for FileIdentity {
    fn from(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            nlink: m.nlink(),
            mode: m.mode(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_nsec: m.ctime_nsec(),
        }
    }
}

fn hash_exact(path: &Path, expected: &std::fs::Metadata, bytes: u64) -> anyhow::Result<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    let identity = FileIdentity::from(expected);
    ensure!(
        identity == FileIdentity::from(&before) && before.is_file(),
        "observed file changed before read"
    );
    let mut reader = (&file).take(bytes + 1);
    let mut hash = Sha256::new();
    let mut total = 0;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buf[..n]);
    }
    let after = file.metadata()?;
    let path_after = path.symlink_metadata()?;
    ensure!(
        total == bytes
            && identity == FileIdentity::from(&after)
            && identity == FileIdentity::from(&path_after)
            && path_after.is_file(),
        "observed file changed during read"
    );
    Ok(hex::encode(hash.finalize()))
}

/// The report records what Lean loaded, not a verdict. Reject unsupported views and hash every
/// exact region in the trusted worker copy; even toolchain candidate aliases remain explicit.
/// Callers separately bind the measured release and actual successful kernel invocations.
pub fn bind(
    report: Observation,
    roots: &[Root],
    mode: Mode,
    target: &str,
) -> anyhow::Result<BoundObservation> {
    bind_with(report, roots, mode, target, Observer::Lean)
}

pub fn bind_with(
    report: Observation,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
) -> anyhow::Result<BoundObservation> {
    bind_using(
        report,
        roots,
        mode,
        target,
        observer,
        None,
        |_, region, path, metadata| hash_exact(path, metadata, region.bytes),
    )
}

fn bind_using(
    report: Observation,
    roots: &[Root],
    mode: Mode,
    target: &str,
    observer: Observer,
    package_dependencies: Option<usize>,
    mut resolve: impl FnMut(&Root, &Region, &Path, &std::fs::Metadata) -> anyhow::Result<String>,
) -> anyhow::Result<BoundObservation> {
    let l4_module = observer == Observer::Lean4Lean && mode == Mode::Module;
    let schema_ok = match observer {
        Observer::Lean => {
            report.schema == SCHEMA
                && report.lean4lean_commit.is_none()
                && report.finalized_main_module.is_none()
        }
        Observer::Lean4Lean => {
            report.schema == LEAN4LEAN_SCHEMA
                && report.lean4lean_commit.as_deref() == Some(LEAN4LEAN_PIN)
                && report
                    .finalized_main_module
                    .as_ref()
                    .is_some_and(|main| main.as_deref() == l4_module.then_some(target))
        }
    };
    ensure!(
        schema_ok
            && report.lean_githash == LEAN_PIN
            && report.mode == mode
            && report.target == target
            && portable(target)
            && report.global_level == "private"
            && report.import_state == "isolated-core"
            && report.finalizer
                == if l4_module {
                    "Lean.Kernel.Environment.finalizeImport"
                } else {
                    "Lean.Environment.finalizeImport"
                }
            && !report.load_ir_sig
            && report.finalized_is_module == (mode == Mode::Module && !l4_module)
            && report.trust_level == 0
            && report.ordinary_names_disjoint
            && report.ordinary_selected_constants_match,
        "import observation profile differs from the qualified mode"
    );
    ensure!(
        !roots.is_empty() && roots.len() <= 8 && report.roots.len() == roots.len(),
        "import observation root count differs"
    );
    if let Some(n) = package_dependencies {
        ensure!(
            roots.len() == package_root_count(n, mode)
                && roots
                    .iter()
                    .enumerate()
                    .all(|(i, r)| package_root_role(i, n, mode) == Some(r.role)),
            "ordinary dependency package root slots differ"
        );
    }
    let tc: Vec<_> = roots
        .iter()
        .enumerate()
        .filter(|(_, r)| r.role == RootRole::Toolchain)
        .map(|(i, _)| i)
        .collect();
    ensure!(
        tc == [report.toolchain_root_index],
        "import observation toolchain root differs"
    );
    let order: Vec<_> = (0..roots.len()).chain(std::iter::once(tc[0])).collect();
    ensure!(
        report.effective_search_order == order,
        "import observation search order differs"
    );
    for (i, r) in roots.iter().enumerate() {
        ensure!(
            report.roots[i] == r.path
                && r.path.is_absolute()
                && r.path.canonicalize()? == r.path
                && r.path.symlink_metadata()?.is_dir()
                && r.path != Path::new("/")
                && roots[..i].iter().all(|p| !r.path.starts_with(&p.path)
                    && !p.path.starts_with(&r.path)
                    && (p.role != r.role
                        || (package_dependencies.is_some() && r.role == RootRole::Dependency))),
            "import observation root is not the exact distinct canonical input"
        );
    }
    check_imports(&report.direct_imports)?;
    ensure!(
        report.modules.len() <= 2048 && report.finalized_regions.len() <= MAX_REGIONS,
        "import observation exceeds module or region bounds"
    );
    let mut names = BTreeSet::new();
    let mut oleans = Vec::new();
    let mut ir_parts = Vec::new();
    let mut ambiguous = false;
    let mut decls = 0;
    for m in &report.modules {
        ensure!(
            portable(&m.module)
                && names.insert(m.module.as_str())
                && m.import_all
                && !m.is_exported
                && m.has_data
                && m.ir_phases == "all",
            "import observation has an invalid effective module"
        );
        check_imports(&m.declared_imports)?;
        check_group(
            &m.module,
            &m.oleans,
            &["olean", "olean.server", "olean.private"],
            roots,
        )?;
        check_group(&m.module, &m.ir_parts, &["ir.sig", "ir"], roots)?;
        let count = m.oleans.len() + m.ir_parts.len();
        let root = m
            .oleans
            .first()
            .context("imported module has no olean")?
            .root_index;
        ensure!(
            m.oleans
                .iter()
                .chain(&m.ir_parts)
                .all(|r| r.root_index == root),
            "imported module regions belong to different roots"
        );
        ensure!(
            m.ir_data_candidates.is_none() == l4_module
                && m.server_data_candidates.is_none() == l4_module,
            "import observation finalizer candidate applicability differs"
        );
        for possibilities in std::iter::once(&m.main_data_candidates)
            .chain(m.ir_data_candidates.iter())
            .chain(m.server_data_candidates.iter())
        {
            let candidate_count = if l4_module { m.oleans.len() } else { count };
            ensure!(
                !possibilities.is_empty()
                    && possibilities.iter().all(|i| *i < candidate_count)
                    && possibilities.windows(2).all(|w| w[0] < w[1]),
                "import observation has invalid data candidates"
            );
            ambiguous |= possibilities.len() > 1;
        }
        if roots[root].role == RootRole::Toolchain {
            ensure!(
                m.run_declared_names.is_none(),
                "toolchain declaration inventory is not a run inventory"
            );
        } else {
            ensure!(
                m.oleans.len() == 1
                    && m.ir_parts.is_empty()
                    && !m.data_is_module
                    && m.main_data_candidates == [0]
                    && (l4_module || m.ir_data_candidates.as_deref() == Some(&[0]))
                    && (l4_module || m.server_data_candidates.as_deref() == Some(&[0])),
                "ordinary module has an unsupported data view"
            );
            ordinary_part(&m.module, &m.oleans[0], roots)?;
            check_names(
                m.run_declared_names
                    .as_deref()
                    .context("ordinary run declaration inventory missing")?,
                &mut decls,
            )?;
        }
        oleans.extend(m.oleans.iter().cloned());
        ir_parts.extend(m.ir_parts.iter().cloned());
    }
    // The qualified ordinary view has exact depth-first dependency-before-dependent order.
    // Preserve repeated declared edges and require the full reachable set, not only files
    // reported by the reader. Other import-phase shapes remain outside this pilot.
    let indices: BTreeMap<_, _> = report
        .modules
        .iter()
        .enumerate()
        .map(|(i, m)| (m.module.as_str(), i))
        .collect();
    for (index, m) in report.modules.iter().enumerate() {
        ensure!(
            m.declared_imports.iter().all(|edge| indices
                .get(edge.module.as_str())
                .is_some_and(|i| *i < index)),
            "import observation is missing a declared dependency or has a different order"
        );
    }
    let mut reachable = BTreeSet::new();
    let mut ordered = Vec::new();
    let mut todo: Vec<_> = report
        .direct_imports
        .iter()
        .rev()
        .map(|e| (e.module.as_str(), false))
        .collect();
    while let Some((name, expanded)) = todo.pop() {
        let i = *indices
            .get(name)
            .context("import observation is missing a direct dependency")?;
        if expanded {
            ordered.push(i);
        } else if reachable.insert(name) {
            todo.push((name, true));
            todo.extend(
                report.modules[i]
                    .declared_imports
                    .iter()
                    .rev()
                    .map(|e| (e.module.as_str(), false)),
            );
        }
    }
    ensure!(
        ordered == (0..report.modules.len()).collect::<Vec<_>>(),
        "import observation is not the full ordered reachable closure"
    );

    if l4_module {
        ensure!(
            oleans == report.finalized_regions,
            "Lean4Lean finalized a different olean region order"
        );
        oleans.extend(ir_parts);
    } else {
        oleans.extend(ir_parts);
        ensure!(
            oleans == report.finalized_regions,
            "Lean finalized a different region order"
        );
    }
    ensure!(
        ambiguous == report.ambiguous_loaded_data_choices,
        "import observation data candidates disagree"
    );
    match mode {
        Mode::Fresh => {
            ensure!(
                target == crate::env::ROOT_MODULE
                    && report.target_loaded_oleans.is_empty()
                    && report.target_replay_part_index.is_none()
                    && report.target_run_declared_names.is_none()
                    && report.direct_imports.len() == 1
                    && report.direct_imports[0].module == target
                    && !report.direct_imports[0].import_all
                    && report.direct_imports[0].is_exported
                    && !report.direct_imports[0].is_meta,
                "import observation does not identify the fresh root"
            );
            let root = report
                .modules
                .iter()
                .find(|m| m.module == target)
                .context("fresh root missing")?;
            ensure!(
                root.run_declared_names.as_deref() == Some(&[])
                    && roots[root.oleans[0].root_index].role == RootRole::Synthetic,
                "fresh root is not the empty synthetic module"
            );
        }
        Mode::Module => {
            ensure!(
                target != crate::env::ROOT_MODULE
                    && !names.contains(target)
                    && report.target_loaded_oleans.len() == 1
                    && report.target_replay_part_index == Some(0),
                "import observation does not identify the ordinary module target"
            );
            check_group(target, &report.target_loaded_oleans, &["olean"], roots)?;
            ordinary_part(target, &report.target_loaded_oleans[0], roots)?;
            check_names(
                report
                    .target_run_declared_names
                    .as_deref()
                    .context("module target inventory missing")?,
                &mut decls,
            )?;
            oleans.extend(report.target_loaded_oleans.iter().cloned());
        }
    }
    ensure!(
        oleans.len() <= MAX_REGIONS,
        "import observation exceeds total region count"
    );
    let mut paths = BTreeSet::new();
    let mut bytes = 0u64;
    let mut parts = Vec::with_capacity(oleans.len());
    for region in oleans {
        bytes += region.bytes;
        ensure!(
            bytes <= MAX_BYTES && paths.insert((region.root_index, region.path.clone())),
            "import observation repeats a region or exceeds the byte bound"
        );
        let root = &roots[region.root_index];
        let path = root.path.join(&region.path);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() == region.bytes && path.canonicalize()? == path,
            "observed file does not match the independently inspected slot"
        );
        parts.push(BoundPart {
            sha256: resolve(root, &region, &path, &meta)?,
            region,
            role: root.role,
        });
    }
    Ok(BoundObservation {
        observation: report,
        parts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(root: &std::path::Path) -> (Observation, Vec<Root>) {
        let tc = root.join("toolchain");
        let run = root.join("run");
        std::fs::create_dir(&tc).unwrap();
        std::fs::create_dir(&run).unwrap();
        std::fs::write(tc.join("Init.olean"), b"init").unwrap();
        std::fs::write(run.join("Base.olean"), b"base").unwrap();
        let r = |root_index, path, bytes| {
            json!({
                "root_index": root_index, "path": path, "part": "olean", "bytes": bytes
            })
        };
        let row = |module, r: serde_json::Value, names: serde_json::Value| {
            json!({
                "module":module,"import_all":true,"is_exported":false,"is_meta":false,
                "has_data":true,"ir_phases":"all","needs_ir_trans":false,
                "data_is_module":false,"declared_imports":[],"oleans":[r],"ir_parts":[],
                "main_data_candidates":[0],"ir_data_candidates":[0],"server_data_candidates":[0],
                "run_declared_names":names
            })
        };
        let report = json!({
            "schema":SCHEMA,"lean_githash":LEAN_PIN,"mode":"module","target":"Base",
            "roots":[tc,run],"toolchain_root_index":0,"effective_search_order":[0,1,0],
            "global_level":"private","import_state":"isolated-core",
            "finalizer":"Lean.Environment.finalizeImport","load_ir_sig":false,
            "finalized_is_module":true,"trust_level":0,
            "direct_imports":[{"module":"Init","import_all":false,"is_exported":true,"is_meta":false}],
            "target_loaded_oleans":[r(1,"Base.olean",4)],"target_replay_part_index":0,
            "target_run_declared_names":["Base.theorem"],
            "modules":[row("Init",r(0,"Init.olean",4),json!(null))],
            "finalized_regions":[r(0,"Init.olean",4)],"ambiguous_loaded_data_choices":false,
            "ordinary_names_disjoint":true,"ordinary_selected_constants_match":true
        });
        (
            serde_json::from_value(report).unwrap(),
            vec![
                Root {
                    path: tc,
                    role: RootRole::Toolchain,
                },
                Root {
                    path: run,
                    role: RootRole::Dependency,
                },
            ],
        )
    }

    /// Optional qualification against actual native reader outputs, including split toolchain
    /// data. The source of the report and its exact roots must be present on the test machine.
    #[test]
    #[ignore = "requires QED_OBSERVATION_SAMPLE from the pinned Lean reader"]
    fn binds_measured_native_reports() {
        let dir = std::path::PathBuf::from(std::env::var("QED_OBSERVATION_SAMPLE").unwrap());
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            for (target, mode) in [
                ("A", Mode::Module),
                ("B", Mode::Module),
                ("QedRoot", Mode::Fresh),
            ] {
                let prefix = if observer == Observer::Lean4Lean {
                    "lean4lean-"
                } else {
                    ""
                };
                let observed = read(&dir.join(format!("{prefix}{target}.json"))).unwrap();
                let temp = tempfile::NamedTempFile::new().unwrap();
                std::fs::write(
                    temp.path(),
                    qed_core::canonical::to_vec_of(&observed).unwrap(),
                )
                .unwrap();
                assert_eq!(read(temp.path()).unwrap(), observed);
                let roles = [
                    RootRole::Toolchain,
                    RootRole::Dependency,
                    RootRole::Solution,
                    RootRole::Synthetic,
                ];
                let roots: Vec<_> = observed
                    .roots
                    .iter()
                    .cloned()
                    .zip(roles)
                    .map(|(path, role)| Root { path, role })
                    .collect();
                let count = observed
                    .modules
                    .iter()
                    .map(|m| m.oleans.len() + m.ir_parts.len())
                    .sum::<usize>()
                    + observed.target_loaded_oleans.len();
                let bound = bind_with(observed, &roots, mode, target, observer).unwrap();
                assert_eq!(bound.parts.len(), count);
                assert!(bound.observation.ambiguous_loaded_data_choices);
            }
        }
    }

    #[test]
    fn binds_every_loaded_file_to_its_exact_role_and_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let (r, roots) = fixture(&path);
        let result = bind(r, &roots, Mode::Module, "Base").unwrap();
        assert_eq!(result.parts.len(), 2);
        assert_eq!(result.parts[0].sha256, qed_core::sha256_hex(b"init"));
        assert_eq!(result.parts[1].sha256, qed_core::sha256_hex(b"base"));
        assert_eq!(result.parts[1].role, RootRole::Dependency);
    }

    #[test]
    fn lean4lean_module_finalizer_does_not_claim_ir_or_server_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let (mut r, roots) = fixture(&path);
        r.schema = LEAN4LEAN_SCHEMA.into();
        r.lean4lean_commit = Some(LEAN4LEAN_PIN.into());
        r.finalized_main_module = Some(Some("Base".into()));
        r.finalized_is_module = false;
        r.finalizer = "Lean.Kernel.Environment.finalizeImport".into();
        r.modules[0].ir_data_candidates = None;
        r.modules[0].server_data_candidates = None;
        assert!(bind_with(r.clone(), &roots, Mode::Module, "Base", Observer::Lean4Lean).is_ok());
        assert!(bind(r.clone(), &roots, Mode::Module, "Base").is_err());
        r.modules[0].ir_data_candidates = Some(vec![0]);
        assert!(bind_with(r, &roots, Mode::Module, "Base", Observer::Lean4Lean).is_err());
    }

    #[test]
    fn missing_region_or_changed_length_or_search_order_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let (r, roots) = fixture(&path);
        let mut incomplete = r.clone();
        incomplete.finalized_regions.clear();
        assert!(bind(incomplete, &roots, Mode::Module, "Base").is_err());
        let mut missing_direct = r.clone();
        missing_direct.direct_imports[0].module = "Absent".into();
        assert!(bind(missing_direct, &roots, Mode::Module, "Base").is_err());
        let mut missing_transitive = r.clone();
        missing_transitive.modules[0].declared_imports = vec![Import {
            module: "Absent".into(),
            import_all: false,
            is_meta: false,
            is_exported: true,
        }];
        assert!(bind(missing_transitive, &roots, Mode::Module, "Base").is_err());
        let mut unreachable = r.clone();
        unreachable.direct_imports.clear();
        assert!(bind(unreachable, &roots, Mode::Module, "Base").is_err());
        let mut unbound = r.clone();
        unbound.ordinary_selected_constants_match = false;
        assert!(bind(unbound, &roots, Mode::Module, "Base").is_err());
        let mut flags = r.clone();
        flags.modules[0].is_exported = true;
        assert!(bind(flags, &roots, Mode::Module, "Base").is_err());
        let mut order = r.clone();
        order.effective_search_order = vec![1, 0, 0];
        assert!(bind(order, &roots, Mode::Module, "Base").is_err());
        std::fs::write(roots[1].path.join("Base.olean"), b"changed").unwrap();
        assert!(bind(r, &roots, Mode::Module, "Base").is_err());
    }

    fn frozen_fixture(
        root: &Path,
    ) -> (
        Observation,
        Vec<Root>,
        PathBuf,
        qed_core::package::ToolchainManifest,
    ) {
        use qed_core::package::{
            ImportPart, PartKind, Platform, ToolchainManifest, ToolchainModuleParts,
        };
        let (mut report, mut roots) = fixture(root);
        let release = root.join("release");
        std::fs::create_dir_all(release.join("lib")).unwrap();
        let lib = release.join("lib/lean");
        std::fs::rename(&roots[0].path, &lib).unwrap();
        roots[0].path = lib.clone();
        report.roots[0] = lib;
        let manifest = ToolchainManifest::new(
            "leanprover/lean4:v4.33.1".into(),
            Platform {
                os: "linux".into(),
                architecture: "amd64".into(),
                variant: String::new(),
            },
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64),
            vec![ToolchainModuleParts {
                module: "Init".into(),
                parts: vec![ImportPart {
                    kind: PartKind::Olean,
                    sha256: qed_core::sha256_hex(b"init"),
                }],
            }],
        )
        .unwrap();
        (report, roots, release, manifest)
    }

    #[test]
    fn frozen_binding_preserves_full_observation_and_hashes_each_run_file_once() {
        let temp = tempfile::tempdir().unwrap();
        let (report, roots, release, manifest) =
            frozen_fixture(&temp.path().canonicalize().unwrap());
        let exact = bind(report.clone(), &roots, Mode::Module, "Base").unwrap();
        let mut cached =
            FrozenImportHashes::new(&release, &manifest, &manifest.digest().unwrap(), &roots)
                .unwrap();
        assert_eq!(
            cached
                .bind(report.clone(), Mode::Module, "Base", Observer::Lean)
                .unwrap(),
            exact
        );
        let first = cached.stats();
        assert_eq!(first.toolchain_files, 1);
        assert_eq!(first.run_files_hashed, 1);
        assert_eq!(first.run_bytes_hashed, 4);
        assert_eq!(first.cache_hits, 0);
        assert_eq!(
            cached
                .bind(report, Mode::Module, "Base", Observer::Lean)
                .unwrap(),
            exact
        );
        assert_eq!(cached.stats().run_bytes_hashed, 4);
        assert_eq!(cached.stats().run_files_hashed, 1);
        assert_eq!(cached.stats().cache_hits, 2);
    }

    #[test]
    fn frozen_binding_rejects_wrong_root_manifest_unknown_slot_and_report_size() {
        use qed_core::package::{ImportPart, PartKind, ToolchainManifest, ToolchainModuleParts};
        let temp = tempfile::tempdir().unwrap();
        let (report, roots, release, manifest) =
            frozen_fixture(&temp.path().canonicalize().unwrap());
        assert!(FrozenImportHashes::new(&release, &manifest, &"d".repeat(64), &roots).is_err());
        assert!(
            FrozenImportHashes::new(
                &roots[1].path,
                &manifest,
                &manifest.digest().unwrap(),
                &roots
            )
            .is_err()
        );
        let unknown = ToolchainManifest::new(
            manifest.release().into(),
            manifest.platform().clone(),
            manifest.distribution_sha256().into(),
            manifest.lean_sha256().into(),
            manifest.lake_sha256().into(),
            vec![ToolchainModuleParts {
                module: "Other".into(),
                parts: vec![ImportPart {
                    kind: PartKind::Olean,
                    sha256: "a".repeat(64),
                }],
            }],
        )
        .unwrap();
        let mut cached =
            FrozenImportHashes::new(&release, &unknown, &unknown.digest().unwrap(), &roots)
                .unwrap();
        assert!(
            cached
                .bind(report.clone(), Mode::Module, "Base", Observer::Lean)
                .is_err()
        );
        let mut cached =
            FrozenImportHashes::new(&release, &manifest, &manifest.digest().unwrap(), &roots)
                .unwrap();
        let mut wrong = report;
        wrong.finalized_regions[0].bytes = 3;
        wrong.modules[0].oleans[0].bytes = 3;
        assert!(
            cached
                .bind(wrong, Mode::Module, "Base", Observer::Lean)
                .is_err()
        );
    }

    #[test]
    fn frozen_binding_refuses_changed_file_identity_and_poisoned_run() {
        for path_kind in ["run", "toolchain", "alias", "root"] {
            let temp = tempfile::tempdir().unwrap();
            let (report, roots, release, manifest) =
                frozen_fixture(&temp.path().canonicalize().unwrap());
            let mut cached =
                FrozenImportHashes::new(&release, &manifest, &manifest.digest().unwrap(), &roots)
                    .unwrap();
            cached
                .bind(report.clone(), Mode::Module, "Base", Observer::Lean)
                .unwrap();
            match path_kind {
                "run" => std::fs::write(roots[1].path.join("Base.olean"), b"BASE").unwrap(),
                "toolchain" => std::fs::write(roots[0].path.join("Init.olean"), b"INIT").unwrap(),
                "alias" => {
                    std::fs::hard_link(roots[1].path.join("Base.olean"), release.join("alias"))
                        .unwrap()
                }
                "root" => std::fs::create_dir(roots[1].path.join("new-dir")).unwrap(),
                _ => unreachable!(),
            }
            assert!(
                cached
                    .bind(report.clone(), Mode::Module, "Base", Observer::Lean)
                    .is_err(),
                "{path_kind}"
            );
            // No retry with a stale or partially populated cache after any failed bind.
            assert!(
                cached
                    .bind(report, Mode::Module, "Base", Observer::Lean)
                    .is_err()
            );
        }
    }

    #[test]
    #[ignore = "requires exact native frozen Base/Mid reports and qualified toolchain manifest"]
    fn frozen_native_bind_matches_independent_full_hashing() {
        use std::time::Instant;
        let dir = PathBuf::from(std::env::var_os("QED_FROZEN_IMPORT_SAMPLE").unwrap());
        let manifest_path =
            PathBuf::from(std::env::var_os("QED_FROZEN_TOOLCHAIN_MANIFEST").unwrap());
        let manifest = qed_core::package::ToolchainManifest::from_canonical(
            &std::fs::read(manifest_path).unwrap(),
        )
        .unwrap();
        let expected = "8a55754f8d5db29f07a0f2ecc5b468b7f601ef5a3e3ae424fa99837c218e3a9a";
        assert_eq!(manifest.digest().unwrap(), expected);
        let reports = [
            read(&dir.join("base.json")).unwrap(),
            read(&dir.join("mid.json")).unwrap(),
        ];
        assert_eq!(reports[0].roots, reports[1].roots);
        let roles = [
            RootRole::Toolchain,
            RootRole::Dependency,
            RootRole::Solution,
        ];
        let roots: Vec<_> = reports[0]
            .roots
            .iter()
            .cloned()
            .zip(roles)
            .map(|(path, role)| Root { path, role })
            .collect();
        let release = roots[0].path.parent().unwrap().parent().unwrap();
        let mut full = Vec::new();
        let start = Instant::now();
        for report in &reports {
            full.push(bind(report.clone(), &roots, Mode::Module, &report.target).unwrap());
        }
        let baseline = start.elapsed();
        let start = Instant::now();
        let mut cache = FrozenImportHashes::new(release, &manifest, expected, &roots).unwrap();
        for (report, uncached) in reports.iter().zip(&full) {
            assert_eq!(
                &cache
                    .bind(report.clone(), Mode::Module, &report.target, Observer::Lean)
                    .unwrap(),
                uncached
            );
        }
        let elapsed = start.elapsed();
        let stats = cache.stats();
        assert_eq!(stats.run_files_hashed, 2);
        assert!(stats.toolchain_files > 3000 && stats.cache_hits > 3000);
        assert_eq!(stats.run_bytes_hashed, 10816);
        eprintln!(
            "native exact two-view comparison: full {:.3}s, frozen {:.3}s, {:?}",
            baseline.as_secs_f64(),
            elapsed.as_secs_f64(),
            stats
        );
    }
}
