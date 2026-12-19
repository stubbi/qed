//! Held projection of the pinned Lean 4.33.1 ordinary module observation. The input must
//! come from `import_observation::bind` over the actual sealed files, with the caller's
//! independently selected toolchain inventory, local root and exact dependency manifest.
//! This projection names the measured view. It establishes neither admission nor checker
//! equivalence, actual replay coverage, source entitlement or a verdict.

use std::{
    collections::BTreeMap,
    io::{self, Write},
};

use anyhow::{Context as _, ensure};
use qed_core::package::{
    ArtifactRole, DEPENDENT_VIEW_SCHEMA, ImportOrigin, ImportPart, MODULE_KEY_SCHEMA,
    ModuleIdentity, ModuleImport, ModulePart, ModuleRecord, PackageVersion, PartKind,
    ToolchainModuleParts,
};
use serde::Serialize;

use crate::{
    import_coverage::View,
    import_observation::{
        BoundObservation, EffectiveModule, Import, Mode, Observer, Region, RootRole,
    },
};

const SCHEMA: &str = "qed.ordinary-package-import-view/v1";
const MAX_METADATA: usize = 32 << 20;
const MAX_TOOLCHAIN_MODULES: usize = 16_384;
const MAX_PART_BYTES: u64 = 32 << 20;
const MAX_BOUND_BYTES: u64 = 512 << 20;

/// The exact immutable manifest selected for the single supported dependency root. This
/// caller-supplied identity must have been independently authorized and mounted. The
/// projection compares all observed parts and direct imports from that root to the manifest.
#[derive(Debug, Clone, Copy)]
pub struct DependencyViewRoot<'a> {
    pub root_index: usize,
    pub manifest_sha256: &'a str,
    pub manifest: &'a PackageVersion,
}

/// The existing pinned ordinary observer distinguishes roots by role, so this held profile
/// supports one toolchain, one local root (observed as `Solution`), and optionally one
/// dependency root. Root ownership is supplied by the trusted caller, never inferred from
/// the observer's absolute paths. A multi-dependency observer needs a separately qualified
/// root-identity profile before it can use this projection.
#[derive(Debug, Clone, Copy)]
pub struct OrdinaryPackageViewBindings<'a> {
    pub toolchain_manifest_sha256: &'a str,
    pub toolchain_modules: &'a [ToolchainModuleParts],
    pub local_root_index: usize,
    pub dependency: Option<DependencyViewRoot<'a>>,
}

/// The separately qualified dependent profile binds every distinct immutable root,
/// including inherited pins, in the exact mounted search order (toolchain, own,
/// dependencies). Repeated Dependency roles do not collapse root identities.
#[derive(Debug, Clone, Copy)]
pub struct DependentPackageViewBindings<'a> {
    pub toolchain_manifest_sha256: &'a str,
    pub toolchain_modules: &'a [ToolchainModuleParts],
    pub dependencies: &'a [DependencyViewRoot<'a>],
}

struct ProjectionBindings<'a> {
    toolchain_manifest_sha256: &'a str,
    toolchain_modules: &'a [ToolchainModuleParts],
    local_root_index: usize,
    dependencies: &'a [DependencyViewRoot<'a>],
    dependent: bool,
}
impl<'a> From<&DependentPackageViewBindings<'a>> for ProjectionBindings<'a> {
    fn from(b: &DependentPackageViewBindings<'a>) -> Self {
        Self {
            toolchain_manifest_sha256: b.toolchain_manifest_sha256,
            toolchain_modules: b.toolchain_modules,
            local_root_index: 1,
            dependencies: b.dependencies,
            dependent: true,
        }
    }
}

/// One indivisible result of the bound observer projection. Its record and full normalized
/// measurement are derived together; callers may inspect them but cannot replace either.
///
/// ```compile_fail
/// # use qed_verify::package_view::OrdinaryModuleProjection;
/// fn clear_imports(mut projection: OrdinaryModuleProjection) {
///     projection.record.imports.clear();
/// }
/// ```
///
/// ```compile_fail
/// # use qed_verify::package_view::OrdinaryModuleProjection;
/// fn change_measurement(mut projection: OrdinaryModuleProjection) {
///     projection.normalized_view.clear();
/// }
/// ```
///
/// ```compile_fail
/// # use qed_core::package::ModuleRecord;
/// # use qed_verify::package_view::OrdinaryModuleProjection;
/// fn replace_record(projection: &OrdinaryModuleProjection, record: ModuleRecord) -> OrdinaryModuleProjection {
///     OrdinaryModuleProjection { record, normalized_view: projection.normalized_view().to_vec() }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdinaryModuleProjection {
    record: ModuleRecord,
    normalized_view: Vec<u8>,
}

impl OrdinaryModuleProjection {
    pub fn record(&self) -> &ModuleRecord {
        &self.record
    }

    /// Canonical complete measurement, with root slots named by immutable origins instead
    /// of ephemeral absolute paths. Retain these bytes with the record's closure digest.
    pub fn normalized_view(&self) -> &[u8] {
        &self.normalized_view
    }

    /// Only trusted in-crate assembly may consume the two identities together.
    pub(super) fn into_parts(self) -> (ModuleRecord, Vec<u8>) {
        (self.record, self.normalized_view)
    }
}

/// The exact loaded region slots in the pinned toolchain may share a data object. Preserve
/// every loaded part and every measured candidate index; do not choose one of those aliases.
#[derive(Serialize)]
struct NormalizedPart<'a> {
    region: &'a Region,
    sha256: &'a str,
}

#[derive(Serialize)]
struct NormalizedView<'a> {
    schema: &'static str,
    observer_schema: &'a str,
    lean_githash: &'a str,
    mode: Mode,
    target: &'a str,
    toolchain_manifest_sha256: &'a str,
    roots: &'a [ImportOrigin],
    toolchain_root_index: usize,
    effective_search_order: &'a [usize],
    global_level: &'a str,
    import_state: &'a str,
    finalizer: &'a str,
    load_ir_sig: bool,
    finalized_is_module: bool,
    trust_level: u64,
    direct_imports: &'a [Import],
    target_loaded_oleans: &'a [Region],
    target_replay_part_index: Option<usize>,
    target_run_declared_names: &'a Option<Vec<String>>,
    modules: &'a [EffectiveModule],
    finalized_regions: &'a [Region],
    ambiguous_loaded_data_choices: bool,
    ordinary_names_disjoint: bool,
    ordinary_selected_constants_match: bool,
    parts: Vec<NormalizedPart<'a>>,
}

#[derive(Default)]
struct MetadataBudget(usize);
impl Write for MetadataBudget {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(data.len());
        if self.0 > MAX_METADATA {
            return Err(io::Error::other(
                "ordinary package view exceeds metadata bound",
            ));
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn view_bytes(
    bound: &BoundObservation,
    roots: &[ImportOrigin],
    toolchain: &str,
    schema: &'static str,
) -> anyhow::Result<Vec<u8>> {
    let r = &bound.observation;
    let view = NormalizedView {
        schema,
        observer_schema: &r.schema,
        lean_githash: &r.lean_githash,
        mode: r.mode,
        target: &r.target,
        toolchain_manifest_sha256: toolchain,
        roots,
        toolchain_root_index: r.toolchain_root_index,
        effective_search_order: &r.effective_search_order,
        global_level: &r.global_level,
        import_state: &r.import_state,
        finalizer: &r.finalizer,
        load_ir_sig: r.load_ir_sig,
        finalized_is_module: r.finalized_is_module,
        trust_level: r.trust_level,
        direct_imports: &r.direct_imports,
        target_loaded_oleans: &r.target_loaded_oleans,
        target_replay_part_index: r.target_replay_part_index,
        target_run_declared_names: &r.target_run_declared_names,
        modules: &r.modules,
        finalized_regions: &r.finalized_regions,
        ambiguous_loaded_data_choices: r.ambiguous_loaded_data_choices,
        ordinary_names_disjoint: r.ordinary_names_disjoint,
        ordinary_selected_constants_match: r.ordinary_selected_constants_match,
        parts: bound
            .parts
            .iter()
            .map(|p| NormalizedPart {
                region: &p.region,
                sha256: &p.sha256,
            })
            .collect(),
    };
    serde_json::to_writer(MetadataBudget::default(), &view)?;
    let bytes = qed_core::canonical::to_vec_of(&view)?;
    ensure!(
        bytes.len() <= MAX_METADATA,
        "ordinary package view exceeds canonical metadata bound"
    );
    Ok(bytes)
}

fn part_identity(view: &View<'_>, module: &str, r: &Region) -> anyhow::Result<ImportPart> {
    let kind = match r.part.as_str() {
        "olean" => PartKind::Olean,
        "olean.server" => PartKind::OleanServer,
        "olean.private" => PartKind::OleanPrivate,
        "ir.sig" => PartKind::IrSig,
        "ir" => PartKind::Ir,
        _ => anyhow::bail!("unsupported ordinary package region part"),
    };
    ensure!(
        r.path == format!("{}.{}", module.replace('.', "/"), r.part)
            && (1..=MAX_PART_BYTES).contains(&r.bytes),
        "ordinary package region is not its exact module slot"
    );
    let part = view.part(r).map_err(anyhow::Error::msg)?;
    Ok(ImportPart {
        kind,
        sha256: part.sha256.clone(),
    })
}

fn check_candidates(m: &EffectiveModule, count: usize) -> anyhow::Result<bool> {
    let mut ambiguous = false;
    for candidates in [
        &m.main_data_candidates,
        m.ir_data_candidates
            .as_ref()
            .context("ordinary Lean IR candidates missing")?,
        m.server_data_candidates
            .as_ref()
            .context("ordinary Lean server candidates missing")?,
    ] {
        ensure!(
            !candidates.is_empty()
                && candidates.iter().all(|i| *i < count)
                && candidates.windows(2).all(|w| w[0] < w[1]),
            "ordinary package view contains invalid data candidates"
        );
        ambiguous |= candidates.len() > 1;
    }
    Ok(ambiguous)
}

struct ResolvedModule {
    origin: ImportOrigin,
    parts: Vec<ImportPart>,
}

fn resolved_imports(
    imports: &[Import],
    modules: &BTreeMap<&str, ResolvedModule>,
) -> anyhow::Result<Vec<ModuleImport>> {
    imports
        .iter()
        .map(|import| {
            let module = modules
                .get(import.module.as_str())
                .context("ordinary package declared import absent from measured closure")?;
            Ok(ModuleImport {
                module: import.module.clone(),
                origin: module.origin.clone(),
                // Versioned and injective: all three actual flags, including repeated edges.
                mode: format!(
                    "lean4331-a{}-e{}-m{}",
                    u8::from(import.import_all),
                    u8::from(import.is_exported),
                    u8::from(import.is_meta)
                ),
                parts: module.parts.clone(),
            })
        })
        .collect()
}

fn dependency_record<'a>(
    dep: &'a PackageVersion,
    module: &str,
    part: &ImportPart,
    region: &Region,
) -> anyhow::Result<&'a ModuleRecord> {
    let record = &dep.modules[dep
        .modules
        .binary_search_by(|m| m.identity.module.as_str().cmp(module))
        .map_err(|_| anyhow::anyhow!("observed dependency module absent from exact manifest"))?];
    let path = format!(".lake/build/lib/lean/{}", region.path);
    ensure!(
        record.parts.len() == 1
            && record.parts[0].kind == PartKind::Olean
            && record.parts[0].path == path
            && record.parts[0].sha256 == part.sha256,
        "observed dependency module differs from exact ordinary manifest part"
    );
    let file = &dep.files[dep
        .files
        .binary_search_by(|f| f.path.cmp(&path))
        .map_err(|_| anyhow::anyhow!("observed dependency file absent from exact manifest"))?];
    ensure!(
        file.role == ArtifactRole::Module
            && file.sha256 == part.sha256
            && file.size == region.bytes,
        "observed dependency file length or digest differs from exact manifest"
    );
    Ok(record)
}

/// Make a `ModuleRecord` for the caller-selected source and actual ordinary Lean module report.
/// Source SHA-256 must come from the separately measured frozen source tree. This projection
/// preserves complete measured toolchain data aliases, but never admits split or ambiguous
/// local/dependency modules. A non-toolchain split view requires a new measured profile.
pub fn project_ordinary_module(
    bound: &BoundObservation,
    target: &str,
    source_sha256: &str,
    bindings: &OrdinaryPackageViewBindings<'_>,
) -> anyhow::Result<OrdinaryModuleProjection> {
    project_module(
        bound,
        target,
        source_sha256,
        &ProjectionBindings {
            toolchain_manifest_sha256: bindings.toolchain_manifest_sha256,
            toolchain_modules: bindings.toolchain_modules,
            local_root_index: bindings.local_root_index,
            dependencies: bindings.dependency.as_slice(),
            dependent: false,
        },
    )
}

/// Project an own ordinary module in the separately qualified dependent profile.
pub fn project_dependent_package_module(
    bound: &BoundObservation,
    target: &str,
    source_sha256: &str,
    bindings: &DependentPackageViewBindings<'_>,
) -> anyhow::Result<OrdinaryModuleProjection> {
    project_module(
        bound,
        target,
        source_sha256,
        &ProjectionBindings::from(bindings),
    )
}

fn root_bindings(
    bound: &BoundObservation,
    mode: Mode,
    bindings: &ProjectionBindings<'_>,
) -> anyhow::Result<Vec<(ImportOrigin, RootRole)>> {
    let r = &bound.observation;
    ensure!(
        r.roots.len() == 2 + bindings.dependencies.len() + usize::from(mode == Mode::Fresh),
        "ordinary package view has unsupported root layout"
    );
    let mut roots = vec![None; 2 + bindings.dependencies.len()];
    let mut unique = std::collections::BTreeSet::new();
    for (index, origin, role) in [
        (
            r.toolchain_root_index,
            ImportOrigin::Toolchain,
            RootRole::Toolchain,
        ),
        (
            bindings.local_root_index,
            ImportOrigin::Local,
            RootRole::Solution,
        ),
    ] {
        let slot = roots
            .get_mut(index)
            .context("selected ordinary package root index absent")?;
        ensure!(
            slot.replace((origin, role)).is_none(),
            "selected ordinary package roots overlap"
        );
    }
    for (index, dep) in bindings.dependencies.iter().enumerate() {
        ensure!(
            (!bindings.dependent || dep.root_index == index + 2)
                && unique.insert(dep.manifest_sha256)
                && dep.manifest.digest()? == dep.manifest_sha256
                && dep.manifest.build.toolchain_manifest_sha256
                    == bindings.toolchain_manifest_sha256,
            "ordinary package dependency manifest or toolchain identity differs"
        );
        let slot = roots
            .get_mut(dep.root_index)
            .context("selected dependency root index absent")?;
        ensure!(
            slot.replace((
                ImportOrigin::Package {
                    manifest_sha256: dep.manifest_sha256.into()
                },
                RootRole::Dependency
            ))
            .is_none(),
            "selected ordinary package roots overlap"
        );
    }
    roots
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .context("unbound ordinary package root")
}

fn resolve_modules<'a>(
    bound: &'a BoundObservation,
    view: &View<'a>,
    roots: &[(ImportOrigin, RootRole)],
    mode: Mode,
    bindings: &ProjectionBindings<'_>,
) -> anyhow::Result<BTreeMap<&'a str, ResolvedModule>> {
    let r = &bound.observation;
    let mut total = 0u64;
    for part in &bound.parts {
        ensure!(
            roots
                .get(part.region.root_index)
                .is_some_and(|(_, role)| *role == part.role)
                || (mode == Mode::Fresh
                    && part.region.root_index == roots.len()
                    && part.role == RootRole::Synthetic),
            "observed part has a different root ownership"
        );
        ensure!(
            (1..=MAX_PART_BYTES).contains(&part.region.bytes),
            "ordinary package part exceeds byte bound"
        );
        total += part.region.bytes;
        ensure!(
            total <= MAX_BOUND_BYTES,
            "ordinary package view exceeds byte bound"
        );
    }
    ensure!(
        bindings.toolchain_modules.len() <= MAX_TOOLCHAIN_MODULES
            && bindings
                .toolchain_modules
                .windows(2)
                .all(|w| w[0].module < w[1].module),
        "toolchain module inventory exceeds bounds or is not strictly ordered"
    );
    let mut modules = BTreeMap::new();
    let mut dep_records = Vec::new();
    let mut ambiguity = false;
    for m in &r.modules {
        let first = m
            .oleans
            .first()
            .context("ordinary package imported module has no olean")?;
        let parts = m
            .oleans
            .iter()
            .chain(&m.ir_parts)
            .map(|part| part_identity(view, &m.module, part))
            .collect::<anyhow::Result<Vec<_>>>()?;
        ambiguity |= check_candidates(m, parts.len())?;
        if mode == Mode::Fresh && first.root_index == roots.len() {
            ensure!(
                m.module == crate::env::ROOT_MODULE,
                "unexpected synthetic package module"
            );
            continue;
        }
        let origin = &roots
            .get(first.root_index)
            .context("missing ordinary package root slot")?
            .0;
        match origin {
            ImportOrigin::Toolchain => {
                let kinds = || parts.iter().map(|part| part.kind);
                ensure!(
                    kinds().eq([PartKind::Olean])
                        || kinds().eq([
                            PartKind::Olean,
                            PartKind::OleanServer,
                            PartKind::OleanPrivate,
                            PartKind::IrSig,
                            PartKind::Ir,
                        ]),
                    "unsupported toolchain part group"
                );
                let i = bindings
                    .toolchain_modules
                    .binary_search_by(|t| t.module.cmp(&m.module))
                    .map_err(|_| {
                        anyhow::anyhow!("observed toolchain module absent from exact inventory")
                    })?;
                ensure!(
                    parts == bindings.toolchain_modules[i].parts,
                    "observed toolchain parts differ from exact inventory"
                );
            }
            ImportOrigin::Local => {
                ensure!(
                    parts.len() == 1 && parts[0].kind == PartKind::Olean,
                    "local package module is not ordinary"
                );
            }
            ImportOrigin::Package { manifest_sha256 } => {
                ensure!(
                    parts.len() == 1 && parts[0].kind == PartKind::Olean,
                    "dependency package module is not ordinary"
                );
                let dep = bindings
                    .dependencies
                    .iter()
                    .find(|dep| {
                        dep.root_index == first.root_index && dep.manifest_sha256 == manifest_sha256
                    })
                    .context("observed dependency has no selected manifest")?;
                dep_records.push((
                    m,
                    dependency_record(dep.manifest, &m.module, &parts[0], first)?,
                    manifest_sha256.as_str(),
                ));
            }
        }
        ensure!(
            modules
                .insert(
                    m.module.as_str(),
                    ResolvedModule {
                        origin: origin.clone(),
                        parts
                    }
                )
                .is_none(),
            "repeated ordinary package module"
        );
    }
    ensure!(
        ambiguity == r.ambiguous_loaded_data_choices,
        "ordinary package view ambiguity summary differs"
    );
    for (m, record, owner) in dep_records {
        let mut observed = resolved_imports(&m.declared_imports, &modules)?;
        for import in &mut observed {
            // The selected dependency owns this module; its local edges refer to the same
            // package now mounted as a dependency. Its edges must not refer to its consumer.
            match &import.origin {
                ImportOrigin::Local => {
                    anyhow::bail!("selected dependency imports its consumer's local module")
                }
                ImportOrigin::Package { manifest_sha256 } if manifest_sha256 == owner => {
                    import.origin = ImportOrigin::Local
                }
                ImportOrigin::Package { .. } | ImportOrigin::Toolchain => {}
            }
        }
        ensure!(
            observed == record.imports,
            "observed dependency imports differ from exact manifest"
        );
    }
    Ok(modules)
}

/// Check the full independently measured fresh roster, not merely modules imported
/// by own source. Each selected package must contribute every manifest module in
/// its exact immutable root slot, with ordered import modes/parts/identities.
pub fn check_dependent_package_fresh(
    bound: &BoundObservation,
    own: &[String],
    bindings: &DependentPackageViewBindings<'_>,
) -> anyhow::Result<()> {
    let bindings = ProjectionBindings::from(bindings);
    let view = View::new_package(
        bound,
        Mode::Fresh,
        Observer::Lean,
        bindings.dependencies.len(),
    )
    .map_err(anyhow::Error::msg)?;
    let roots = root_bindings(bound, Mode::Fresh, &bindings)?;
    let modules = resolve_modules(bound, &view, &roots, Mode::Fresh, &bindings)?;
    ensure!(
        modules
            .iter()
            .filter(|(_, m)| m.origin == ImportOrigin::Local)
            .map(|(name, _)| *name)
            .eq(own.iter().map(String::as_str)),
        "fresh own module roster differs"
    );
    for dep in bindings.dependencies {
        let origin = ImportOrigin::Package {
            manifest_sha256: dep.manifest_sha256.into(),
        };
        ensure!(
            modules
                .iter()
                .filter(|(_, m)| m.origin == origin)
                .map(|(name, _)| *name)
                .eq(dep
                    .manifest
                    .modules
                    .iter()
                    .map(|m| m.identity.module.as_str())),
            "fresh dependency module roster differs from exact manifest"
        );
    }
    Ok(())
}

fn project_module(
    bound: &BoundObservation,
    target: &str,
    source_sha256: &str,
    bindings: &ProjectionBindings<'_>,
) -> anyhow::Result<OrdinaryModuleProjection> {
    let r = &bound.observation;
    ensure!(
        r.target == target
            && qed_core::module::is_sha256(source_sha256)
            && qed_core::module::is_sha256(bindings.toolchain_manifest_sha256),
        "ordinary package target or source/toolchain identity differs"
    );
    let view = if bindings.dependent {
        View::new_package(
            bound,
            Mode::Module,
            Observer::Lean,
            bindings.dependencies.len(),
        )
    } else {
        View::new(bound, Mode::Module, Observer::Lean)
    }
    .map_err(anyhow::Error::msg)?;
    let target_part = view.target_part().map_err(anyhow::Error::msg)?;
    ensure!(
        target_part.role == RootRole::Solution
            && target_part.region.root_index == bindings.local_root_index,
        "ordinary package target is not in the selected local root"
    );
    let roots = root_bindings(bound, Mode::Module, bindings)?;
    let modules = resolve_modules(bound, &view, &roots, Mode::Module, bindings)?;
    let target_identity = part_identity(&view, target, &target_part.region)?;
    ensure!(
        target_identity.kind == PartKind::Olean,
        "ordinary package target is not one olean"
    );
    let imports = resolved_imports(&r.direct_imports, &modules)?;
    let origins: Vec<_> = roots.into_iter().map(|(origin, _)| origin).collect();
    let normalized_view = view_bytes(
        bound,
        &origins,
        bindings.toolchain_manifest_sha256,
        if bindings.dependent {
            DEPENDENT_VIEW_SCHEMA
        } else {
            SCHEMA
        },
    )?;
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: target.into(),
        source_sha256: source_sha256.into(),
        toolchain_manifest_sha256: bindings.toolchain_manifest_sha256.into(),
        closure_sha256: qed_core::sha256_hex(&normalized_view),
    };
    let record = ModuleRecord {
        key: identity.key()?,
        identity,
        parts: vec![ModulePart {
            kind: PartKind::Olean,
            path: format!(".lake/build/lib/lean/{}", target_part.region.path),
            sha256: target_identity.sha256,
        }],
        imports,
    };
    Ok(OrdinaryModuleProjection {
        record,
        normalized_view,
    })
}
