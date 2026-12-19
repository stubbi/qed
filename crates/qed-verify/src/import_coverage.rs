//! Pure comparison of independently bound, pinned import observations.
//!
//! This proves only equality of the covered import views under their exact
//! measured profiles. The caller still has to bind the authenticated base
//! attestation, tools, actual checker exits, declared coverage and trial intent.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    env::ROOT_MODULE,
    import_observation::{
        BoundObservation, BoundPart, EffectiveModule, LEAN_PIN, LEAN4LEAN_PIN, LEAN4LEAN_SCHEMA,
        Mode, Observation, Observer, Region, RootRole, SCHEMA,
    },
};

type Result<T> = std::result::Result<T, String>;

fn require(ok: bool, reason: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(reason.into()) }
}

fn covered_role(role: RootRole) -> bool {
    matches!(role, RootRole::Toolchain | RootRole::Dependency)
}

/// Index exact parts by observed root and slot. The input must already be
/// independently bound by `import_observation::bind_with`; these consistency
/// checks also reject an incomplete or reordered serialized bound inventory.
pub(super) struct View<'a> {
    report: &'a Observation,
    parts: BTreeMap<(usize, &'a str), &'a BoundPart>,
    modules: BTreeMap<&'a str, (usize, &'a EffectiveModule)>,
    independent_module: bool,
}

impl<'a> View<'a> {
    pub(super) fn new(bound: &'a BoundObservation, mode: Mode, observer: Observer) -> Result<Self> {
        Self::with_profile(bound, mode, observer, None)
    }
    pub(super) fn new_package(
        bound: &'a BoundObservation,
        mode: Mode,
        observer: Observer,
        dependencies: usize,
    ) -> Result<Self> {
        Self::with_profile(bound, mode, observer, Some(dependencies))
    }
    fn with_profile(
        bound: &'a BoundObservation,
        mode: Mode,
        observer: Observer,
        package_dependencies: Option<usize>,
    ) -> Result<Self> {
        let r = &bound.observation;
        let l4 = observer == Observer::Lean4Lean;
        let independent_module = l4 && mode == Mode::Module;
        require(
            r.schema == if l4 { LEAN4LEAN_SCHEMA } else { SCHEMA }
                && r.lean_githash == LEAN_PIN
                && r.lean4lean_commit.as_deref() == l4.then_some(LEAN4LEAN_PIN)
                && r.finalized_main_module.as_ref().map(|m| m.as_deref())
                    == l4.then_some(independent_module.then_some(r.target.as_str()))
                && r.mode == mode
                && r.global_level == "private"
                && r.import_state == "isolated-core"
                && r.finalizer
                    == if independent_module {
                        "Lean.Kernel.Environment.finalizeImport"
                    } else {
                        "Lean.Environment.finalizeImport"
                    }
                && r.finalized_is_module == (mode == Mode::Module && !independent_module)
                && r.trust_level == 0
                && !r.load_ir_sig
                && r.ordinary_names_disjoint
                && r.ordinary_selected_constants_match,
            "import coverage observer or mode differs",
        )?;
        require(
            !r.roots.is_empty()
                && r.roots.len() <= 8
                && r.toolchain_root_index < r.roots.len()
                && r.effective_search_order
                    .iter()
                    .copied()
                    .eq((0..r.roots.len()).chain([r.toolchain_root_index]))
                && r.modules.len() <= 2048
                && bound.parts.len() <= 10240,
            "import coverage bounds or search order differ",
        )?;
        if let Some(n) = package_dependencies {
            require(
                (1..=crate::import_observation::MAX_PACKAGE_DEPENDENCIES).contains(&n)
                    && r.roots.len() == crate::import_observation::package_root_count(n, mode)
                    && r.toolchain_root_index == 0
                    && r.roots.iter().enumerate().all(|(i, path)| {
                        r.roots[..i]
                            .iter()
                            .all(|prior| !path.starts_with(prior) && !prior.starts_with(path))
                    }),
                "ordinary dependency package root slots differ",
            )?;
        }
        let oleans = r.modules.iter().flat_map(|m| &m.oleans);
        let ir = r.modules.iter().flat_map(|m| &m.ir_parts);
        let loaded = oleans.clone().chain(ir.clone());
        require(
            if independent_module {
                oleans.clone().eq(r.finalized_regions.iter())
            } else {
                loaded.clone().eq(r.finalized_regions.iter())
            },
            "import coverage finalized region order differs",
        )?;
        let expected = loaded.chain(&r.target_loaded_oleans);
        require(
            expected.eq(bound.parts.iter().map(|p| &p.region)),
            "import coverage bound parts differ from loaded regions",
        )?;
        let mut parts = BTreeMap::new();
        let mut roots = BTreeMap::new();
        let mut roles = BTreeMap::new();
        for p in &bound.parts {
            let i = p.region.root_index;
            require(
                i < r.roots.len()
                    && (p.role == RootRole::Toolchain) == (i == r.toolchain_root_index)
                    && roots.insert(i, p.role).is_none_or(|old| old == p.role)
                    && package_dependencies.map_or_else(
                        || roles.insert(p.role, i).is_none_or(|old| old == i),
                        |n| {
                            crate::import_observation::package_root_role(i, n, mode) == Some(p.role)
                        },
                    )
                    && p.sha256.len() == 64
                    && p.sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && parts.insert((i, p.region.path.as_str()), p).is_none(),
                "import coverage bound part identity or role differs",
            )?;
        }
        let mut modules = BTreeMap::new();
        for (i, m) in r.modules.iter().enumerate() {
            require(
                modules.insert(m.module.as_str(), (i, m)).is_none(),
                "duplicate covered module",
            )?;
        }
        let view = Self {
            report: r,
            parts,
            modules,
            independent_module,
        };
        view.check_closure()?;
        for m in &r.modules {
            let role = view.module_role(m)?;
            if mode == Mode::Fresh {
                require(
                    role != RootRole::Challenge,
                    "base view contains a foreign challenge role",
                )?;
            }
            require(
                m.ir_data_candidates.is_none() == independent_module
                    && m.server_data_candidates.is_none() == independent_module,
                "import coverage finalizer candidate applicability differs",
            )?;
            if role != RootRole::Toolchain {
                view.check_ordinary(m)?;
            } else {
                require(
                    m.run_declared_names.is_none(),
                    "toolchain role has run declarations",
                )?;
            }
        }
        match mode {
            Mode::Fresh => {
                let root = view
                    .modules
                    .get(ROOT_MODULE)
                    .ok_or("base fresh root missing")?
                    .1;
                require(
                    r.target == ROOT_MODULE
                        && r.target_loaded_oleans.is_empty()
                        && r.target_replay_part_index.is_none()
                        && r.target_run_declared_names.is_none()
                        && r.direct_imports.len() == 1
                        && r.direct_imports[0].module == ROOT_MODULE
                        && !r.direct_imports[0].import_all
                        && r.direct_imports[0].is_exported
                        && !r.direct_imports[0].is_meta
                        && view.module_role(root)? == RootRole::Synthetic
                        && root.run_declared_names.as_deref() == Some(&[]),
                    "base view has no exact fresh synthetic root",
                )?;
                require(
                    r.modules
                        .iter()
                        .filter(|m| {
                            view.module_role(m)
                                .is_ok_and(|role| role == RootRole::Synthetic)
                        })
                        .count()
                        == 1,
                    "base view has an unexpected synthetic module",
                )?;
            }
            Mode::Module => {
                require(
                    r.target != ROOT_MODULE
                        && !view.modules.contains_key(r.target.as_str())
                        && r.target_loaded_oleans.len() == 1
                        && r.target_replay_part_index == Some(0)
                        && r.target_run_declared_names.is_some(),
                    "import coverage has no exact ordinary standalone target",
                )?;
                let target = view.target_part()?;
                require(
                    target.region.part == "olean"
                        && target.region.path == format!("{}.olean", r.target.replace('.', "/")),
                    "import coverage target part differs",
                )?;
            }
        }
        Ok(view)
    }

    pub(super) fn part(&self, r: &Region) -> Result<&'a BoundPart> {
        self.parts
            .get(&(r.root_index, r.path.as_str()))
            .copied()
            .filter(|p| p.region == *r)
            .ok_or_else(|| "import coverage part missing".into())
    }

    pub(super) fn target_part(&self) -> Result<&'a BoundPart> {
        self.part(
            self.report
                .target_loaded_oleans
                .first()
                .ok_or("ordinary target missing")?,
        )
    }

    fn module_role(&self, m: &EffectiveModule) -> Result<RootRole> {
        let first = self.part(m.oleans.first().ok_or("covered module olean missing")?)?;
        for region in m.oleans.iter().chain(&m.ir_parts) {
            let p = self.part(region)?;
            require(
                p.role == first.role && p.region.root_index == first.region.root_index,
                "covered module contains mixed roles",
            )?;
        }
        Ok(first.role)
    }

    fn check_ordinary(&self, m: &EffectiveModule) -> Result<()> {
        require(
            m.oleans.len() == 1
                && m.oleans[0].part == "olean"
                && m.oleans[0].path == format!("{}.olean", m.module.replace('.', "/"))
                && m.ir_parts.is_empty()
                && !m.data_is_module
                && m.main_data_candidates == [0]
                && m.run_declared_names.is_some()
                && (self.independent_module
                    || (m.ir_data_candidates.as_deref() == Some(&[0])
                        && m.server_data_candidates.as_deref() == Some(&[0]))),
            "import coverage ordinary module view differs",
        )
    }

    // The independent bind establishes this complete DFS; retain the same
    // invariant when comparing serialized evidence. Duplicate import edges
    // remain ordered in each row, even though closure nodes are unique.
    fn check_closure(&self) -> Result<()> {
        let r = self.report;
        require(
            r.direct_imports.len() <= 256,
            "covered direct imports exceed bound",
        )?;
        for (index, m) in r.modules.iter().enumerate() {
            require(
                m.declared_imports.len() <= 256
                    && m.declared_imports.iter().all(|i| {
                        self.modules
                            .get(i.module.as_str())
                            .is_some_and(|(idx, _)| *idx < index)
                    }),
                "covered import closure is missing or unordered",
            )?;
        }
        let mut seen = BTreeSet::new();
        let mut ordered = Vec::new();
        let mut pending: Vec<_> = r
            .direct_imports
            .iter()
            .rev()
            .map(|i| (i.module.as_str(), false))
            .collect();
        while let Some((name, expanded)) = pending.pop() {
            let (i, m) = self
                .modules
                .get(name)
                .ok_or("covered direct import missing")?;
            if expanded {
                ordered.push(*i);
            } else if seen.insert(name) {
                pending.push((name, true));
                pending.extend(
                    m.declared_imports
                        .iter()
                        .rev()
                        .map(|i| (i.module.as_str(), false)),
                );
            }
        }
        require(
            ordered.into_iter().eq(0..r.modules.len()),
            "covered import closure is incomplete or unordered",
        )
    }
}

fn same_part(a: &BoundPart, b: &BoundPart) -> bool {
    // Root indices are run-local. The trusted role, slot and bytes are not.
    a.role == b.role
        && a.region.path == b.region.path
        && a.region.part == b.region.part
        && a.region.bytes == b.region.bytes
        && a.sha256 == b.sha256
}

fn same_group(a: &View<'_>, a_group: &[Region], b: &View<'_>, b_group: &[Region]) -> Result<()> {
    require(a_group.len() == b_group.len(), "covered part count differs")?;
    for (x, y) in a_group.iter().zip(b_group) {
        require(
            same_part(a.part(x)?, b.part(y)?),
            "covered part identity differs",
        )?;
    }
    Ok(())
}

fn same_module(
    base: &View<'_>,
    a: &EffectiveModule,
    trial: &View<'_>,
    b: &EffectiveModule,
) -> Result<()> {
    require(
        a.module == b.module && a.import_all == b.import_all && a.is_exported == b.is_exported
            && a.is_meta == b.is_meta && a.has_data == b.has_data && a.ir_phases == b.ir_phases
            && a.needs_ir_trans == b.needs_ir_trans && a.data_is_module == b.data_is_module
            && a.declared_imports == b.declared_imports
            && a.main_data_candidates == b.main_data_candidates
            && a.run_declared_names == b.run_declared_names
            // The independent module finalizer has no IR/server selection.
            // Do not infer selections from the loaded parts.
            && (trial.independent_module || (a.ir_data_candidates == b.ir_data_candidates
                && a.server_data_candidates == b.server_data_candidates)),
        "covered effective module or ordered declarations differ",
    )?;
    same_group(base, &a.oleans, trial, &b.oleans)?;
    same_group(base, &a.ir_parts, trial, &b.ir_parts)
}

fn same_ordinary_target(imported: &View<'_>, m: &EffectiveModule, target: &View<'_>) -> Result<()> {
    imported.check_ordinary(m)?;
    require(
        m.module == target.report.target
            && m.declared_imports == target.report.direct_imports
            && m.run_declared_names == target.report.target_run_declared_names
            && same_part(imported.part(&m.oleans[0])?, target.target_part()?),
        "ordinary target part, declarations or imports differ",
    )
}

fn toolchain_roster(view: &View<'_>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for m in &view.report.modules {
        if view.module_role(m)? == RootRole::Toolchain {
            names.push(m.module.clone());
        }
    }
    Ok(names)
}

fn covers_module(base: &View<'_>, trial: &View<'_>, fresh: Option<&View<'_>>) -> Result<()> {
    // The pilot does not infer a new selected toolchain constant table from a subset.
    // Its entire measured toolchain roster, in order, remains exactly the full-fresh base.
    require(
        toolchain_roster(base)? == toolchain_roster(trial)?,
        "the exact toolchain closure differs",
    )?;
    let target = trial.target_part()?;
    let base_target = base
        .modules
        .get(trial.report.target.as_str())
        .map(|(_, m)| *m);
    let base_target_covered = match base_target {
        Some(m) => covered_role(base.module_role(m)?),
        None => false,
    };
    match target.role {
        RootRole::Dependency => {
            require(
                fresh.is_none(),
                "base calibration cannot contain a fresh target",
            )?;
            let m = base_target.ok_or("base calibration target is missing from the fresh base")?;
            require(
                base.module_role(m)? == RootRole::Dependency,
                "base calibration target role differs",
            )?;
            same_ordinary_target(base, m, trial)?;
        }
        RootRole::Challenge => {
            require(
                fresh.is_none() && !base_target_covered,
                "fresh challenge target overlaps covered base",
            )?;
        }
        RootRole::Solution => {
            require(
                fresh.is_some() && !base_target_covered,
                "solution requires its separate fresh challenge",
            )?;
        }
        _ => return Err("unsupported import coverage target role".into()),
    }

    let mut last = None;
    let mut fresh_seen = false;
    for m in &trial.report.modules {
        let role = trial.module_role(m)?;
        if covered_role(role) {
            let (index, old) = base
                .modules
                .get(m.module.as_str())
                .ok_or("import not covered by the exact base")?;
            require(
                base.module_role(old)? == role && last.is_none_or(|prior| prior < *index),
                "covered module role or relative order differs",
            )?;
            same_module(base, old, trial, m)?;
            last = Some(*index);
        } else {
            let known = fresh.ok_or("unexpected fresh imported module")?;
            require(
                role == RootRole::Challenge
                    && !fresh_seen
                    && m.module == known.report.target
                    && m.import_all
                    && !m.is_exported
                    && !m.is_meta
                    && m.has_data
                    && m.ir_phases == "all"
                    && !m.needs_ir_trans,
                "unexpected or unsupported fresh challenge import",
            )?;
            same_ordinary_target(trial, m, known)?;
            fresh_seen = true;
        }
    }
    // A pair can declare the same theorem in isolated challenge and solution
    // modules, so the solution need not import its separately checked challenge.
    Ok(())
}

/// Compare a module's *entire measured import closure* with the corresponding
/// rows of a full fresh base observation for the exact same observer. Only
/// already covered toolchain and dependency roles may be omitted from replay.
/// A calibration target in the dependency role must also match its base row.
/// A solution may import only its separately measured fresh challenge, whose
/// own complete import closure must be covered. Unused rows of the base are
/// allowed; their checks are not transferred to any other module.
///
/// Equality covers observed flags, ordered imports (including duplicates),
/// candidate sets applicable to the actual pinned finalizer and the exact
/// loaded role/slot/length/SHA-256 of every part, including IR loaded by the
/// independent module checker. This does not establish equal kernel states,
/// a verdict, axiom coverage, or authority to omit any check.
pub fn check_covered_imports(
    base_fresh: &BoundObservation,
    trial_module: &BoundObservation,
    known_fresh_target: Option<&BoundObservation>,
    observer: Observer,
) -> Result<()> {
    let base = View::new(base_fresh, Mode::Fresh, observer)?;
    let trial = View::new(trial_module, Mode::Module, observer)?;
    let fresh = known_fresh_target
        .map(|known| View::new(known, Mode::Module, observer))
        .transpose()?;
    if let Some(known) = &fresh {
        require(
            known.target_part()?.role == RootRole::Challenge,
            "fresh target has a foreign role",
        )?;
        covers_module(&base, known, None)?;
    }
    covers_module(&base, &trial, fresh.as_ref())
}

/// Compare one ordinary local package module observation to the measured full-fresh
/// package replay view, for the same pinned observer. The initial dependency-free profile
/// permits only local `Solution` and toolchain roots (plus the full-fresh synthetic root).
/// Every target import row, including local modules, must be present in the fresh view with
/// equal role, part identities, flags and relative closure order. The complete ordered
/// toolchain roster is equal; unrelated local rows may remain unused. The target itself
/// must match its ordinary imported row, including ordered direct imports and declarations.
/// This compares observations; it establishes no actual checker exit, proof coverage,
/// admission, equal kernel state, or authority to omit a replay.
pub fn check_package_ordinary_coverage(
    base_fresh: &BoundObservation,
    standalone: &BoundObservation,
    observer: Observer,
) -> Result<()> {
    check_package_coverage(base_fresh, standalone, observer, None)
}

/// Compare exact root slots of a dependent ordinary package's two modes. The caller
/// separately binds each immutable mounted root to its selected manifest and validates
/// every imported dependency against that manifest, including unused fresh modules.
pub fn check_dependent_package_ordinary_coverage(
    base_fresh: &BoundObservation,
    standalone: &BoundObservation,
    observer: Observer,
    dependencies: usize,
) -> Result<()> {
    check_package_coverage(base_fresh, standalone, observer, Some(dependencies))
}

fn check_package_coverage(
    base_fresh: &BoundObservation,
    standalone: &BoundObservation,
    observer: Observer,
    dependencies: Option<usize>,
) -> Result<()> {
    let view = |bound, mode| match dependencies {
        Some(n) => View::new_package(bound, mode, observer, n),
        None => View::new(bound, mode, observer),
    };
    let base = view(base_fresh, Mode::Fresh)?;
    let target = view(standalone, Mode::Module)?;
    if dependencies.is_some() {
        require(
            base.report.roots[..target.report.roots.len()] == target.report.roots[..],
            "dependent package root search order differs",
        )?;
    } else {
        require(
            base.report.roots.len() == 3
                && target.report.roots.len() == 2
                && base_fresh.parts.iter().all(|p| {
                    matches!(
                        p.role,
                        RootRole::Toolchain | RootRole::Solution | RootRole::Synthetic
                    )
                })
                && standalone
                    .parts
                    .iter()
                    .all(|p| matches!(p.role, RootRole::Toolchain | RootRole::Solution)),
            "ordinary package coverage has an unsupported root layout",
        )?;
    }
    require(
        toolchain_roster(&base)? == toolchain_roster(&target)?,
        "the exact toolchain closure differs",
    )?;
    let target_part = target.target_part()?;
    let (target_index, fresh_target) = base
        .modules
        .get(target.report.target.as_str())
        .ok_or("ordinary package target is missing from the full fresh view")?;
    require(
        target_part.role == RootRole::Solution
            && base.module_role(fresh_target)? == RootRole::Solution
            && fresh_target.import_all
            && !fresh_target.is_exported
            && !fresh_target.is_meta
            && fresh_target.has_data
            && fresh_target.ir_phases == "all"
            && !fresh_target.needs_ir_trans,
        "ordinary package target has an unsupported effective view",
    )?;
    same_ordinary_target(&base, fresh_target, &target)?;
    require(
        (base.report.toolchain_root_index < fresh_target.oleans[0].root_index)
            == (target.report.toolchain_root_index < target_part.region.root_index),
        "ordinary package root search order differs",
    )?;
    let mut last = None;
    for module in &target.report.modules {
        let role = target.module_role(module)?;
        let (index, fresh_module) = base
            .modules
            .get(module.module.as_str())
            .ok_or("ordinary package import is missing from the full fresh view")?;
        require(
            (matches!(role, RootRole::Toolchain | RootRole::Solution)
                || (dependencies.is_some() && role == RootRole::Dependency))
                && base.module_role(fresh_module)? == role
                && (dependencies.is_none()
                    || fresh_module.oleans[0].root_index == module.oleans[0].root_index)
                && index < target_index
                && last.is_none_or(|prior| prior < *index),
            "ordinary package import role or relative order differs",
        )?;
        same_module(&base, fresh_module, &target, module)?;
        last = Some(*index);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_observation::Import;
    use std::path::PathBuf;

    fn edge(module: &str) -> Import {
        Import {
            module: module.into(),
            import_all: false,
            is_exported: true,
            is_meta: false,
        }
    }

    fn region(root_index: usize, module: &str, part: &str) -> Region {
        Region {
            root_index,
            path: format!("{}.{part}", module.replace('.', "/")),
            part: part.into(),
            bytes: 128,
        }
    }

    fn row(name: &str, root: usize, deps: &[&str], names: Option<&[&str]>) -> EffectiveModule {
        EffectiveModule {
            module: name.into(),
            import_all: true,
            is_exported: false,
            is_meta: false,
            has_data: true,
            ir_phases: "all".into(),
            needs_ir_trans: false,
            data_is_module: names.is_none(),
            declared_imports: deps.iter().map(|m| edge(m)).collect(),
            oleans: vec![region(root, name, "olean")],
            ir_parts: vec![],
            main_data_candidates: vec![0],
            ir_data_candidates: Some(vec![0]),
            server_data_candidates: Some(vec![0]),
            run_declared_names: names.map(|ns| ns.iter().map(|n| (*n).into()).collect()),
        }
    }

    fn init(root: usize) -> EffectiveModule {
        let mut r = row("Init", root, &[], None);
        r.oleans.push(region(root, "Init", "olean.server"));
        r.oleans.push(region(root, "Init", "olean.private"));
        r.ir_parts = vec![region(root, "Init", "ir.sig"), region(root, "Init", "ir")];
        r.main_data_candidates = vec![0, 1, 2];
        r.ir_data_candidates = Some(vec![4]);
        r.server_data_candidates = Some(vec![0, 1, 2]);
        r
    }

    fn fixture(
        observer: Observer,
        mode: Mode,
        target: &str,
        roles: &[RootRole],
        mut modules: Vec<EffectiveModule>,
        direct: &[&str],
        standalone: Option<(usize, &[&str])>,
    ) -> BoundObservation {
        let l4 = observer == Observer::Lean4Lean;
        let l4_module = l4 && mode == Mode::Module;
        let tc = roles
            .iter()
            .position(|r| *r == RootRole::Toolchain)
            .unwrap();
        if l4_module {
            for m in &mut modules {
                m.ir_data_candidates = None;
                m.server_data_candidates = None;
            }
        }
        let oleans: Vec<_> = modules.iter().flat_map(|m| m.oleans.clone()).collect();
        let irs: Vec<_> = modules.iter().flat_map(|m| m.ir_parts.clone()).collect();
        let target_oleans = standalone.map_or(vec![], |(r, _)| vec![region(r, target, "olean")]);
        let parts = oleans
            .iter()
            .chain(&irs)
            .chain(&target_oleans)
            .map(|r| BoundPart {
                region: r.clone(),
                role: roles[r.root_index],
                sha256: qed_core::sha256_hex(r.path.as_bytes()),
            })
            .collect();
        let finalized_regions = if l4_module {
            oleans
        } else {
            oleans.into_iter().chain(irs).collect()
        };
        BoundObservation {
            observation: Observation {
                schema: if l4 { LEAN4LEAN_SCHEMA } else { SCHEMA }.into(),
                lean_githash: LEAN_PIN.into(),
                lean4lean_commit: l4.then(|| LEAN4LEAN_PIN.into()),
                finalized_main_module: l4.then(|| l4_module.then(|| target.into())),
                mode,
                target: target.into(),
                roots: roles
                    .iter()
                    .enumerate()
                    .map(|(i, _)| PathBuf::from(format!("/run/{i}")))
                    .collect(),
                toolchain_root_index: tc,
                effective_search_order: (0..roles.len()).chain([tc]).collect(),
                global_level: "private".into(),
                import_state: "isolated-core".into(),
                finalizer: if l4_module {
                    "Lean.Kernel.Environment.finalizeImport"
                } else {
                    "Lean.Environment.finalizeImport"
                }
                .into(),
                load_ir_sig: false,
                finalized_is_module: mode == Mode::Module && !l4_module,
                trust_level: 0,
                direct_imports: direct.iter().map(|m| edge(m)).collect(),
                target_loaded_oleans: target_oleans,
                target_replay_part_index: standalone.map(|_| 0),
                target_run_declared_names: standalone
                    .map(|(_, names)| names.iter().map(|n| (*n).into()).collect()),
                modules,
                finalized_regions,
                ordinary_names_disjoint: true,
                ordinary_selected_constants_match: true,
                ambiguous_loaded_data_choices: true,
            },
            parts,
        }
    }

    fn reports(
        observer: Observer,
    ) -> (
        BoundObservation,
        BoundObservation,
        BoundObservation,
        BoundObservation,
    ) {
        let base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Solution,
                RootRole::Synthetic,
            ],
            vec![
                init(0),
                row("A", 1, &["Init", "Init"], Some(&["a"])),
                row("B", 1, &["A", "A"], Some(&["b"])),
                row("Old", 2, &["B"], Some(&["old"])),
                row("QedRoot", 3, &["A", "B", "Old"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        let calibration = fixture(
            observer,
            Mode::Module,
            "B",
            &[RootRole::Dependency, RootRole::Toolchain],
            vec![init(1), row("A", 0, &["Init", "Init"], Some(&["a"]))],
            &["A", "A"],
            Some((0, &["b"])),
        );
        let challenge = fixture(
            observer,
            Mode::Module,
            "C",
            &[
                RootRole::Dependency,
                RootRole::Toolchain,
                RootRole::Challenge,
                RootRole::Solution,
            ],
            vec![
                init(1),
                row("A", 0, &["Init", "Init"], Some(&["a"])),
                row("B", 0, &["A", "A"], Some(&["b"])),
            ],
            &["B"],
            Some((2, &["c"])),
        );
        let solution = fixture(
            observer,
            Mode::Module,
            "QedSubmission",
            &[
                RootRole::Dependency,
                RootRole::Toolchain,
                RootRole::Challenge,
                RootRole::Solution,
            ],
            vec![
                init(1),
                row("A", 0, &["Init", "Init"], Some(&["a"])),
                row("B", 0, &["A", "A"], Some(&["b"])),
                row("C", 2, &["B"], Some(&["c"])),
            ],
            &["C"],
            Some((3, &["s"])),
        );
        (base, calibration, challenge, solution)
    }

    #[test]
    fn both_pinned_observers_accept_exact_relocated_ordered_coverage() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, calibration, challenge, solution) = reports(observer);
            assert!(check_covered_imports(&base, &calibration, None, observer).is_ok());
            assert!(check_covered_imports(&base, &challenge, None, observer).is_ok());
            assert!(check_covered_imports(&base, &solution, Some(&challenge), observer).is_ok());
        }
    }

    #[test]
    fn changed_dependency_bytes_flags_candidates_and_repeated_edges_refuse() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, _, challenge, _) = reports(observer);
            let mut changed = challenge.clone();
            changed.parts[0].sha256 = "0".repeat(64);
            assert!(check_covered_imports(&base, &changed, None, observer).is_err());
            let mut changed = challenge.clone();
            changed.observation.modules[0].is_meta = true;
            assert!(check_covered_imports(&base, &changed, None, observer).is_err());
            let mut changed = challenge.clone();
            changed.observation.modules[0].main_data_candidates = vec![0, 2];
            assert!(check_covered_imports(&base, &changed, None, observer).is_err());
            let mut changed = challenge.clone();
            changed.observation.modules[1].declared_imports.pop();
            assert!(check_covered_imports(&base, &changed, None, observer).is_err());
            let mut changed = challenge.clone();
            let ir = changed
                .parts
                .iter_mut()
                .find(|p| p.region.part == "ir")
                .unwrap();
            ir.sha256 = "1".repeat(64);
            assert!(check_covered_imports(&base, &changed, None, observer).is_err());
        }
    }

    #[test]
    fn a_different_toolchain_roster_has_no_qualified_coverage() {
        let observer = Observer::Lean;
        let base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Synthetic,
            ],
            vec![
                init(0),
                row("A", 1, &["Init"], Some(&["a"])),
                row("OtherCore", 0, &[], None),
                row("QedRoot", 2, &["A", "OtherCore"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        let trial = fixture(
            observer,
            Mode::Module,
            "C",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Challenge,
            ],
            vec![init(0), row("A", 1, &["Init"], Some(&["a"]))],
            &["A"],
            Some((2, &["c"])),
        );
        assert!(check_covered_imports(&base, &trial, None, observer).is_err());
    }

    #[test]
    fn never_covers_base_solution_or_synthetic_roles_and_unknown_closures() {
        let observer = Observer::Lean;
        let (base, _, challenge, _) = reports(observer);
        let mut foreign = challenge.clone();
        foreign.observation.modules[2].module = "Old".into();
        assert!(check_covered_imports(&base, &foreign, None, observer).is_err());
        let mut missing = challenge.clone();
        missing.observation.modules.remove(1);
        assert!(check_covered_imports(&base, &missing, None, observer).is_err());
        let mut role = challenge.clone();
        role.parts[0].role = RootRole::Dependency;
        assert!(check_covered_imports(&base, &role, None, observer).is_err());
        assert!(check_covered_imports(&base, &challenge, None, Observer::Lean4Lean).is_err());
    }

    #[test]
    fn solution_can_be_isolated_from_its_separately_measured_challenge() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, _, challenge, _) = reports(observer);
            let solution = fixture(
                observer,
                Mode::Module,
                "QedSubmission",
                &[
                    RootRole::Dependency,
                    RootRole::Toolchain,
                    RootRole::Challenge,
                    RootRole::Solution,
                ],
                vec![
                    init(1),
                    row("A", 0, &["Init", "Init"], Some(&["a"])),
                    row("B", 0, &["A", "A"], Some(&["b"])),
                ],
                &["B"],
                Some((3, &["s"])),
            );
            assert!(check_covered_imports(&base, &solution, Some(&challenge), observer).is_ok());
            assert!(check_covered_imports(&base, &solution, None, observer).is_err());
        }
    }

    #[test]
    fn exact_base_solution_bytes_are_not_dependency_coverage() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, _, _, _) = reports(observer);
            let trial = fixture(
                observer,
                Mode::Module,
                "C",
                &[
                    RootRole::Dependency,
                    RootRole::Toolchain,
                    RootRole::Challenge,
                ],
                vec![
                    init(1),
                    row("A", 0, &["Init", "Init"], Some(&["a"])),
                    row("B", 0, &["A", "A"], Some(&["b"])),
                    row("Old", 0, &["B"], Some(&["old"])),
                ],
                &["Old"],
                Some((2, &["c"])),
            );
            assert!(check_covered_imports(&base, &trial, None, observer).is_err());
        }
    }

    #[test]
    fn relative_order_of_independent_covered_modules_cannot_change() {
        let observer = Observer::Lean;
        let base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Synthetic,
            ],
            vec![
                init(0),
                row("A", 1, &["Init"], Some(&["a"])),
                row("B", 1, &["Init"], Some(&["b"])),
                row("QedRoot", 2, &["A", "B"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        let trial = fixture(
            observer,
            Mode::Module,
            "C",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Challenge,
            ],
            vec![
                init(0),
                row("B", 1, &["Init"], Some(&["b"])),
                row("A", 1, &["Init"], Some(&["a"])),
            ],
            &["B", "A"],
            Some((2, &["c"])),
        );
        assert!(check_covered_imports(&base, &trial, None, observer).is_err());
    }

    #[test]
    fn prior_solution_name_may_be_replayed_fresh_without_taking_its_coverage() {
        let observer = Observer::Lean;
        let (_, _, challenge, solution) = reports(observer);
        let mut base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Solution,
                RootRole::Synthetic,
            ],
            vec![
                init(0),
                row("A", 1, &["Init", "Init"], Some(&["a"])),
                row("B", 1, &["A", "A"], Some(&["b"])),
                row("QedSubmission", 2, &["B"], Some(&["old"])),
                row("QedRoot", 3, &["A", "B", "QedSubmission"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        base.parts
            .iter_mut()
            .find(|p| p.role == RootRole::Solution)
            .unwrap()
            .sha256 = "f".repeat(64);
        assert!(check_covered_imports(&base, &solution, Some(&challenge), observer).is_ok());
    }

    #[test]
    fn dependent_package_slots_are_exact_and_do_not_change_private_profiles() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let module_roles = [
                RootRole::Toolchain,
                RootRole::Solution,
                RootRole::Dependency,
                RootRole::Dependency,
            ];
            let target = |second_root| {
                fixture(
                    observer,
                    Mode::Module,
                    "Own",
                    &module_roles,
                    vec![
                        init(0),
                        row("A", 2, &["Init"], Some(&["a"])),
                        row("B", second_root, &["A", "A"], Some(&["b"])),
                    ],
                    &["B", "A"],
                    Some((1, &["own"])),
                )
            };
            let base = fixture(
                observer,
                Mode::Fresh,
                "QedRoot",
                &[
                    RootRole::Toolchain,
                    RootRole::Solution,
                    RootRole::Dependency,
                    RootRole::Dependency,
                    RootRole::Synthetic,
                ],
                vec![
                    init(0),
                    row("A", 2, &["Init"], Some(&["a"])),
                    row("B", 3, &["A", "A"], Some(&["b"])),
                    row("Own", 1, &["B", "A"], Some(&["own"])),
                    row("Unused", 3, &["Init"], Some(&["unused"])),
                    row("QedRoot", 4, &["A", "B", "Own", "Unused"], Some(&[])),
                ],
                &["QedRoot"],
                None,
            );
            let good = target(3);
            assert!(View::new(&good, Mode::Module, observer).is_err());
            assert!(check_package_ordinary_coverage(&base, &good, observer).is_err());
            assert!(check_dependent_package_ordinary_coverage(&base, &good, observer, 2).is_ok());
            assert!(
                check_dependent_package_ordinary_coverage(&base, &target(2), observer, 2).is_err()
            );
            assert!(check_dependent_package_ordinary_coverage(&base, &good, observer, 3).is_err());
            let mut wrong = good.clone();
            wrong.observation.roots.swap(2, 3);
            assert!(check_dependent_package_ordinary_coverage(&base, &wrong, observer, 2).is_err());
            wrong.observation.roots[2] = wrong.observation.roots[3].clone();
            assert!(check_dependent_package_ordinary_coverage(&base, &wrong, observer, 2).is_err());
        }
    }

    #[test]
    fn dependent_view_retains_global_relative_order_across_package_slots() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let module_roles = [
                RootRole::Toolchain,
                RootRole::Solution,
                RootRole::Dependency,
                RootRole::Dependency,
            ];
            let base = fixture(
                observer,
                Mode::Fresh,
                "QedRoot",
                &[
                    RootRole::Toolchain,
                    RootRole::Solution,
                    RootRole::Dependency,
                    RootRole::Dependency,
                    RootRole::Synthetic,
                ],
                vec![
                    init(0),
                    row("A", 2, &["Init"], Some(&["a"])),
                    row("B", 3, &["Init"], Some(&["b"])),
                    row("Own", 1, &["B", "A"], Some(&["own"])),
                    row("QedRoot", 4, &["A", "B", "Own"], Some(&[])),
                ],
                &["QedRoot"],
                None,
            );
            let target = fixture(
                observer,
                Mode::Module,
                "Own",
                &module_roles,
                vec![
                    init(0),
                    row("B", 3, &["Init"], Some(&["b"])),
                    row("A", 2, &["Init"], Some(&["a"])),
                ],
                &["B", "A"],
                Some((1, &["own"])),
            );
            assert!(
                check_dependent_package_ordinary_coverage(&base, &target, observer, 2).is_err()
            );
            // Reordering within one package, even with the same bytes, is withheld.
            let same_base = fixture(
                observer,
                Mode::Fresh,
                "QedRoot",
                &[
                    RootRole::Toolchain,
                    RootRole::Solution,
                    RootRole::Dependency,
                    RootRole::Synthetic,
                ],
                vec![
                    init(0),
                    row("A", 2, &["Init"], Some(&["a"])),
                    row("B", 2, &["Init"], Some(&["b"])),
                    row("Own", 1, &["B", "A"], Some(&["own"])),
                    row("QedRoot", 3, &["A", "B", "Own"], Some(&[])),
                ],
                &["QedRoot"],
                None,
            );
            let same_target = fixture(
                observer,
                Mode::Module,
                "Own",
                &[
                    RootRole::Toolchain,
                    RootRole::Solution,
                    RootRole::Dependency,
                ],
                vec![
                    init(0),
                    row("B", 2, &["Init"], Some(&["b"])),
                    row("A", 2, &["Init"], Some(&["a"])),
                ],
                &["B", "A"],
                Some((1, &["own"])),
            );
            assert!(
                check_dependent_package_ordinary_coverage(&same_base, &same_target, observer, 1)
                    .is_err()
            );
            let mut different = target.clone();
            different.observation.direct_imports.swap(0, 1);
            assert!(
                check_dependent_package_ordinary_coverage(&base, &different, observer, 2).is_err()
            );
        }
    }

    fn package_reports(observer: Observer) -> (BoundObservation, BoundObservation) {
        let base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[RootRole::Toolchain, RootRole::Solution, RootRole::Synthetic],
            vec![
                init(0),
                row("A", 1, &["Init", "Init"], Some(&["a"])),
                row("B", 1, &["A", "A"], Some(&["b"])),
                row("Unused", 1, &["Init"], Some(&["unused"])),
                row("QedRoot", 2, &["A", "B", "Unused"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        let target = fixture(
            observer,
            Mode::Module,
            "B",
            &[RootRole::Toolchain, RootRole::Solution],
            vec![init(0), row("A", 1, &["Init", "Init"], Some(&["a"]))],
            &["A", "A"],
            Some((1, &["b"])),
        );
        (base, target)
    }

    #[test]
    fn package_ordinary_coverage_matches_local_target_and_all_import_rows() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, target) = package_reports(observer);
            assert!(check_package_ordinary_coverage(&base, &target, observer).is_ok());
            let mut relocated = target.clone();
            relocated.observation.roots.iter_mut().for_each(|path| {
                *path = PathBuf::from("/relocated").join(path.file_name().unwrap())
            });
            assert!(check_package_ordinary_coverage(&base, &relocated, observer).is_ok());
        }
    }

    #[test]
    fn package_ordinary_coverage_refuses_different_target_and_import_measurements() {
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let (base, target) = package_reports(observer);
            let mut changed = target.clone();
            changed.parts.last_mut().unwrap().sha256 = "0".repeat(64);
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed.observation.direct_imports[1].is_meta = true;
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed.observation.direct_imports.pop();
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed.observation.target_run_declared_names = Some(vec!["changed".into()]);
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed
                .parts
                .iter_mut()
                .find(|p| p.region.path == "A.olean")
                .unwrap()
                .sha256 = "1".repeat(64);
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed.observation.modules[0].main_data_candidates = vec![0, 2];
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed.observation.modules[1].declared_imports[1].is_meta = true;
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = target.clone();
            changed
                .parts
                .iter_mut()
                .filter(|p| p.role == RootRole::Solution)
                .for_each(|p| p.role = RootRole::Dependency);
            assert!(check_package_ordinary_coverage(&base, &changed, observer).is_err());
            let mut changed = base.clone();
            changed.observation.modules[2].is_meta = true;
            assert!(check_package_ordinary_coverage(&changed, &target, observer).is_err());
        }
    }

    #[test]
    fn package_ordinary_coverage_requires_exact_toolchain_roster_relative_order_and_roles() {
        let observer = Observer::Lean;
        let (_, target) = package_reports(observer);
        let base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[RootRole::Toolchain, RootRole::Solution, RootRole::Synthetic],
            vec![
                init(0),
                row("A", 1, &["Init", "Init"], Some(&["a"])),
                row("B", 1, &["A", "A"], Some(&["b"])),
                row("OtherCore", 0, &[], None),
                row("QedRoot", 2, &["A", "B", "OtherCore"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        assert!(check_package_ordinary_coverage(&base, &target, observer).is_err());
        let match_base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[RootRole::Toolchain, RootRole::Solution, RootRole::Synthetic],
            vec![
                init(0),
                row("C", 1, &["Init"], Some(&["c"])),
                row("A", 1, &["Init"], Some(&["a"])),
                row("B", 1, &["A", "C"], Some(&["b"])),
                row("QedRoot", 2, &["C", "A", "B"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        let reordered_target = fixture(
            observer,
            Mode::Module,
            "B",
            &[RootRole::Toolchain, RootRole::Solution],
            vec![
                init(0),
                row("A", 1, &["Init"], Some(&["a"])),
                row("C", 1, &["Init"], Some(&["c"])),
            ],
            &["A", "C"],
            Some((1, &["b"])),
        );
        assert!(check_package_ordinary_coverage(&match_base, &reordered_target, observer).is_err());
        let foreign_base = fixture(
            observer,
            Mode::Fresh,
            "QedRoot",
            &[
                RootRole::Toolchain,
                RootRole::Solution,
                RootRole::Synthetic,
                RootRole::Dependency,
            ],
            vec![
                init(0),
                row("A", 1, &["Init", "Init"], Some(&["a"])),
                row("B", 1, &["A", "A"], Some(&["b"])),
                row("Foreign", 3, &["Init"], Some(&["foreign"])),
                row("QedRoot", 2, &["A", "B", "Foreign"], Some(&[])),
            ],
            &["QedRoot"],
            None,
        );
        assert!(check_package_ordinary_coverage(&foreign_base, &target, observer).is_err());
        let (base, _) = package_reports(observer);
        let changed_root_order = fixture(
            observer,
            Mode::Module,
            "B",
            &[RootRole::Solution, RootRole::Toolchain],
            vec![init(1), row("A", 0, &["Init", "Init"], Some(&["a"]))],
            &["A", "A"],
            Some((0, &["b"])),
        );
        assert!(check_package_ordinary_coverage(&base, &changed_root_order, observer).is_err());
        assert!(check_package_ordinary_coverage(&base, &target, Observer::Lean4Lean).is_err());
    }

    /// Native Base.Core, Base.Unused fixture. QedRoot was generated by the pinned
    /// QedModcheck over both ordinary modules; each report is independently bound.
    #[test]
    #[ignore = "requires QED_PACKAGE_ORDINARY_COVERAGE_SAMPLE native observation fixture"]
    fn package_ordinary_coverage_native_base() {
        use crate::import_observation::{Root, bind_with, read};
        let dir = PathBuf::from(std::env::var_os("QED_PACKAGE_ORDINARY_COVERAGE_SAMPLE").unwrap());
        for (observer, prefix) in [(Observer::Lean, "lean"), (Observer::Lean4Lean, "lean4lean")] {
            let bound = |file: &str, mode: Mode, target: &str, roles: &[RootRole]| {
                let report = read(&dir.join(format!("{prefix}-{file}.json"))).unwrap();
                assert_eq!(report.roots.len(), roles.len());
                let roots = report
                    .roots
                    .iter()
                    .cloned()
                    .zip(roles)
                    .map(|(path, role)| Root { path, role: *role })
                    .collect::<Vec<_>>();
                bind_with(report, &roots, mode, target, observer).unwrap()
            };
            let base = bound(
                "fresh",
                Mode::Fresh,
                "QedRoot",
                &[RootRole::Toolchain, RootRole::Solution, RootRole::Synthetic],
            );
            let target = bound(
                "module",
                Mode::Module,
                "Base.Core",
                &[RootRole::Toolchain, RootRole::Solution],
            );
            check_package_ordinary_coverage(&base, &target, observer).unwrap();
            println!(
                "{prefix}: full rows {}, standalone import rows {}, covered loaded parts {}",
                base.observation.modules.len(),
                target.observation.modules.len(),
                target.parts.len()
            );
        }
    }

    /// Optional test with actual pinned native observers. The sample directory
    /// contains the ordinary A/B base and a relocated identical dependency
    /// root, a new C challenge and a fresh QedSubmission importing C and B.
    /// All actual loaded file identities are independently bound before the
    /// comparison (including the split toolchain's loaded IR).
    #[test]
    #[ignore = "requires QED_IMPORT_COVERAGE_SAMPLE native observation fixture"]
    fn actual_native_views_cover_calibration_challenge_and_submission() {
        use crate::import_observation::{Root, bind_with, read};
        let dir = PathBuf::from(std::env::var("QED_IMPORT_COVERAGE_SAMPLE").unwrap());
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let prefix = if observer == Observer::Lean {
                "lean"
            } else {
                "lean4lean"
            };
            let bound = |file: &str, mode: Mode, target: &str, roles: &[RootRole]| {
                let report = read(&dir.join(format!("{prefix}-{file}.json"))).unwrap();
                let roots = report
                    .roots
                    .iter()
                    .cloned()
                    .zip(roles)
                    .map(|(path, role)| Root { path, role: *role })
                    .collect::<Vec<_>>();
                assert_eq!(roots.len(), report.roots.len());
                bind_with(report, &roots, mode, target, observer).unwrap()
            };
            let base_roles = [
                RootRole::Toolchain,
                RootRole::Dependency,
                RootRole::Solution,
                RootRole::Synthetic,
            ];
            let trial_roles = [
                RootRole::Dependency,
                RootRole::Toolchain,
                RootRole::Challenge,
                RootRole::Solution,
            ];
            let base = bound("base", Mode::Fresh, "QedRoot", &base_roles);
            let calibration = bound("calibration", Mode::Module, "B", &base_roles);
            let challenge = bound("C", Mode::Module, "C", &trial_roles);
            let solution = bound("QedSubmission", Mode::Module, "QedSubmission", &trial_roles);
            check_covered_imports(&base, &calibration, None, observer).unwrap();
            check_covered_imports(&base, &challenge, None, observer).unwrap();
            check_covered_imports(&base, &solution, Some(&challenge), observer).unwrap();
        }
    }

    #[test]
    #[ignore = "requires QED_PLANNED_COVERAGE_SAMPLE exact ordinary pilot fixture"]
    fn planned_pilot_views_bind_both_full_and_incremental_inputs() {
        use crate::import_observation::{Root, bind_with, read};
        let dir = PathBuf::from(std::env::var("QED_PLANNED_COVERAGE_SAMPLE").unwrap());
        let base_roles = [
            RootRole::Toolchain,
            RootRole::Solution,
            RootRole::Dependency,
            RootRole::Synthetic,
        ];
        let trial_roles = [
            RootRole::Dependency,
            RootRole::Toolchain,
            RootRole::Solution,
            RootRole::Challenge,
        ];
        for observer in [Observer::Lean, Observer::Lean4Lean] {
            let prefix = if observer == Observer::Lean {
                "lean"
            } else {
                "lean4lean"
            };
            let bound = |case: &str, name: &str, mode: Mode, roles: &[RootRole]| {
                let observation = read(
                    &dir.join(case)
                        .join("reports")
                        .join(format!("{prefix}-{name}.json")),
                )
                .unwrap();
                let roots = observation
                    .roots
                    .iter()
                    .cloned()
                    .zip(roles)
                    .map(|(path, role)| Root { path, role: *role })
                    .collect::<Vec<_>>();
                assert_eq!(roots.len(), observation.roots.len());
                bind_with(observation, &roots, mode, name, observer).unwrap()
            };
            let base = bound("base", "QedRoot", Mode::Fresh, &base_roles);
            for name in ["QedRegistryBaseA20261208", "QedRegistryBaseB20261208"] {
                let calibration = bound("base", name, Mode::Module, &base_roles);
                check_covered_imports(&base, &calibration, None, observer).unwrap();
            }
            for revision in [1, 2] {
                let case = format!("fresh-{revision}");
                let target = format!("QedRegistryFresh{revision}20261208");
                let challenge = bound(&case, &target, Mode::Module, &trial_roles);
                let solution = bound(&case, "QedSubmission", Mode::Module, &trial_roles);
                check_covered_imports(&base, &challenge, None, observer).unwrap();
                check_covered_imports(&base, &solution, Some(&challenge), observer).unwrap();
            }
        }
    }

    #[test]
    fn challenge_must_be_fresh_exact_target_and_its_own_imports_covered() {
        let observer = Observer::Lean;
        let (base, _, challenge, solution) = reports(observer);
        assert!(check_covered_imports(&base, &solution, None, observer).is_err());
        let mut changed = challenge.clone();
        changed.observation.target_run_declared_names = Some(vec!["different".into()]);
        assert!(check_covered_imports(&base, &solution, Some(&changed), observer).is_err());
        let mut changed = challenge.clone();
        changed.parts.last_mut().unwrap().sha256 = "0".repeat(64);
        assert!(check_covered_imports(&base, &solution, Some(&changed), observer).is_err());
        let mut changed = challenge.clone();
        changed.observation.direct_imports.push(edge("B"));
        assert!(check_covered_imports(&base, &solution, Some(&changed), observer).is_err());
        let mut changed = challenge.clone();
        changed.observation.modules[0].needs_ir_trans = true;
        assert!(check_covered_imports(&base, &solution, Some(&changed), observer).is_err());
    }
}
