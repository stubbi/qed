//! Held resolution of already selected immutable package descriptors. A plan names exact bytes;
//! it neither looks up records nor establishes source entitlement, admission or a proof verdict.

use super::{
    DependencyEdge, IdentityError, ImportOrigin, ImportPart, PackageVersion, PartKind, Platform,
    Scope, ScopedBuildKey, digest, module::ALL_PARTS, module_name, path, platform_token, token,
};
use crate::canonical;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
};

const MAX_PACKAGES: usize = 256;
const MAX_DEPTH: usize = 32;
const MAX_EDGES: usize = 4096;
const MAX_METADATA_BYTES: usize = 16 << 20;
const PLAN_SCHEMA: &str = "qed.package-closure-plan/v1";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClosureError {
    #[error("a selected manifest is unavailable or ineligible")]
    Unavailable,
    #[error("the selection is incompatible with the initial pure Lean profile")]
    Incompatible,
    #[error("the selection has conflicting or duplicate identities")]
    Conflict,
    #[error("the package dependency graph has a cycle")]
    Cycle,
    #[error("a selected imported module or part does not match its declared dependency")]
    ImportMismatch,
    #[error("closure budget exceeded: {0}")]
    Budget(&'static str),
    #[error("invalid immutable identity: {0}")]
    Identity(#[from] IdentityError),
}

type Result<T> = std::result::Result<T, ClosureError>;

/// Already pinned direct edges of a submission. Scope is the request's visibility, not a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosureRequest {
    pub scope: Scope,
    pub toolchain_manifest_sha256: String,
    pub build_profile_sha256: String,
    pub platform: Platform,
    pub layout_version: String,
    pub dependencies: Vec<DependencyEdge>,
}

/// Input from the trusted access/admission adapter, after it selected precisely this manifest.
/// It must establish current admission (including the measured import views) and redistribution
/// rights for every input/output, scoped to this request. A descriptor cannot prove either fact.
/// This initial resolver does not accept private stored packages or search another scope.
#[derive(Debug, Clone)]
pub struct SelectedPackage<'a> {
    pub manifest_sha256: &'a str,
    pub scoped_build: ScopedBuildKey,
    pub manifest: &'a PackageVersion,
    pub authorized_for: Scope,
    pub admitted_and_redistributable: bool,
}

/// The exact toolchain parts named by its independently qualified immutable manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolchainModuleParts {
    pub module: String,
    pub parts: Vec<ImportPart>,
}

/// Trusted input from the toolchain admission adapter, including its complete module/root
/// inventory. No toolchain discovery or re-verification is done here.
#[derive(Debug, Clone)]
pub struct ToolchainSelection<'a> {
    pub manifest_sha256: &'a str,
    pub platform: &'a Platform,
    pub roots: &'a [String],
    pub modules: &'a [ToolchainModuleParts],
    pub authorized_for: Scope,
    pub qualified: bool,
}

/// Held planning record, not ADR 0031's signed delivery grant. Private-request associations stay
/// private, even when every selected package was separately public. Only the resolver constructs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosurePlan {
    schema: &'static str,
    request: ClosureRequest,
    toolchain_roots: Vec<String>,
    toolchain_inventory_sha256: String,
    packages: Vec<PlannedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedPackage {
    manifest_sha256: String,
    build_key: String,
    dependency_edges: Vec<DependencyEdge>,
    module_roots: Vec<String>,
}

impl ClosurePlan {
    pub fn request(&self) -> &ClosureRequest {
        &self.request
    }

    pub fn toolchain_roots(&self) -> &[String] {
        &self.toolchain_roots
    }

    /// Digest of the exact module-part inventory supplied by the trusted toolchain adapter.
    /// This is not the full toolchain manifest digest, which remains pinned in the request.
    pub fn toolchain_inventory_sha256(&self) -> &str {
        &self.toolchain_inventory_sha256
    }

    /// Dependency-first order; ties by exact manifest digest. No candidate order is significant.
    pub fn packages(&self) -> &[PlannedPackage] {
        &self.packages
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        canonical::to_vec_of(self)
            .map_err(IdentityError::from)
            .map_err(ClosureError::from)
    }

    pub fn digest(&self) -> Result<String> {
        Ok(crate::sha256_hex(&self.canonical_bytes()?))
    }
}

impl PlannedPackage {
    pub fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }

    pub fn build_key(&self) -> &str {
        &self.build_key
    }

    pub fn dependency_edges(&self) -> &[DependencyEdge] {
        &self.dependency_edges
    }

    pub fn module_roots(&self) -> &[String] {
        &self.module_roots
    }
}

/// Compact descriptor byte budget before allocating canonical JSON for validation. The accepted
/// profile has only integers and strings. Count the full descriptors, including file records,
/// rather than just their digest strings. Input data is already typed by the trusted caller.
#[derive(Default)]
pub(super) struct MetadataBudget(usize);

impl Write for MetadataBudget {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(data.len());
        if self.0 > MAX_METADATA_BYTES {
            return Err(io::Error::other("closure metadata budget"));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MetadataBudget {
    pub(super) fn add(&mut self, value: &(impl Serialize + ?Sized)) -> Result<()> {
        serde_json::to_writer(&mut *self, value).map_err(|_| ClosureError::Budget("metadata bytes"))
    }
}

fn valid_scope(scope: Scope) -> bool {
    match scope {
        Scope::Public => true,
        Scope::Owner { owner_id } => !owner_id.is_nil(),
    }
}

fn validate_edges(edges: &[DependencyEdge], total: &mut usize) -> Result<()> {
    *total = total.saturating_add(edges.len());
    if edges.len() > MAX_PACKAGES || *total > MAX_EDGES {
        return Err(ClosureError::Budget("dependency edges"));
    }
    let mut names = BTreeSet::new();
    let mut manifests = BTreeSet::new();
    for edge in edges {
        if edge.role != "lean" || !edge.options.is_empty() || !path(&edge.name) {
            return Err(ClosureError::Incompatible);
        }
        digest(&edge.manifest_sha256, "dependency_edges.manifest_sha256")?;
        digest(&edge.build_key, "dependency_edges.build_key")?;
        if !names.insert(edge.name.as_str()) || !manifests.insert(&edge.manifest_sha256) {
            return Err(ClosureError::Conflict);
        }
    }
    for name in &names {
        if name
            .match_indices('/')
            .any(|(i, _)| names.contains(&name[..i]))
        {
            return Err(ClosureError::Conflict);
        }
    }
    Ok(())
}

fn validate_toolchain(request: &ClosureRequest, tc: &ToolchainSelection<'_>) -> Result<()> {
    if !tc.qualified
        || tc.authorized_for != request.scope
        || tc.manifest_sha256 != request.toolchain_manifest_sha256
    {
        return Err(ClosureError::Unavailable);
    }
    if tc.platform != &request.platform {
        return Err(ClosureError::Incompatible);
    }
    if tc.roots.is_empty()
        || tc.roots.windows(2).any(|p| p[0] >= p[1])
        || tc
            .roots
            .iter()
            .any(|r| !module_name(r) || r.contains('.') || r == "QedRoot")
        || tc.modules.windows(2).any(|p| p[0].module >= p[1].module)
    {
        return Err(ClosureError::Conflict);
    }
    let mut observed = BTreeSet::new();
    for module in tc.modules {
        if !module_name(&module.module)
            || !(module.parts.iter().map(|p| p.kind).eq([PartKind::Olean])
                || module.parts.iter().map(|p| p.kind).eq(ALL_PARTS))
        {
            return Err(ClosureError::ImportMismatch);
        }
        for part in &module.parts {
            digest(&part.sha256, "toolchain.parts.sha256")?;
        }
        observed.insert(root_of(&module.module));
    }
    if !observed
        .iter()
        .copied()
        .eq(tc.roots.iter().map(String::as_str))
    {
        return Err(ClosureError::Conflict);
    }
    Ok(())
}

fn root_of(module: &str) -> &str {
    module.split('.').next().unwrap_or_default()
}

fn edge_targets(
    edges: &[DependencyEdge],
    by_digest: &BTreeMap<&str, usize>,
    selected: &[SelectedPackage<'_>],
) -> Result<Vec<usize>> {
    edges
        .iter()
        .map(|edge| {
            let i = *by_digest
                .get(edge.manifest_sha256.as_str())
                .ok_or(ClosureError::Unavailable)?;
            if selected[i].scoped_build.key() != edge.build_key {
                return Err(ClosureError::Unavailable);
            }
            Ok(i)
        })
        .collect()
}

/// Kahn's algorithm with a deterministic ready set. Longest dependency path bounds depth even
/// if a deeply nested package was first visited through a shorter path in a diamond.
fn topological(names: &[&str], edges: &[Vec<usize>]) -> Result<Vec<usize>> {
    let mut dependents = vec![Vec::new(); names.len()];
    let mut waits = Vec::new();
    let mut ready = BTreeSet::new();
    let mut depth = vec![1; names.len()];
    for (i, deps) in edges.iter().enumerate() {
        waits.push(deps.len());
        if deps.is_empty() {
            ready.insert((names[i], i));
        }
        for &d in deps {
            dependents[d].push(i);
        }
    }
    let mut order = Vec::new();
    while let Some((_, i)) = ready.pop_first() {
        if depth[i] > MAX_DEPTH {
            return Err(ClosureError::Budget("dependency depth"));
        }
        order.push(i);
        for &parent in &dependents[i] {
            depth[parent] = depth[parent].max(depth[i] + 1);
            waits[parent] -= 1;
            if waits[parent] == 0 {
                ready.insert((names[parent], parent));
            }
        }
    }
    if order.len() != names.len() {
        return Err(ClosureError::Cycle);
    }
    Ok(order)
}

/// Resolve only exact, caller-authorized public selections. No mutable "latest", implicit
/// dependency, artifact read, request-side permission decision, or fallback to another version.
/// Import modes are opaque measured labels. The admission adapter establishes completeness for
/// that mode; this resolver compares each selected part to its pinned module record.
pub fn resolve_closure(
    request: &ClosureRequest,
    tc: &ToolchainSelection<'_>,
    selected: &[SelectedPackage<'_>],
) -> Result<ClosurePlan> {
    if !valid_scope(request.scope)
        || !token(&request.layout_version)
        || !platform_token(&request.platform.os)
        || !platform_token(&request.platform.architecture)
        || (!request.platform.variant.is_empty() && !platform_token(&request.platform.variant))
    {
        return Err(ClosureError::Incompatible);
    }
    digest(
        &request.toolchain_manifest_sha256,
        "toolchain_manifest_sha256",
    )?;
    digest(&request.build_profile_sha256, "build_profile_sha256")?;
    if selected.len() > MAX_PACKAGES {
        return Err(ClosureError::Budget("packages"));
    }
    let mut total = 0;
    validate_edges(&request.dependencies, &mut total)?;
    // Refuse unauthorized rows before inspecting their descriptors. The caller must supply only
    // entitled rows, even when a private request reuses an independently public package.
    for item in selected {
        if !item.admitted_and_redistributable
            || item.authorized_for != request.scope
            || item.scoped_build.scope() != Scope::Public
        {
            return Err(ClosureError::Unavailable);
        }
    }
    if !tc.qualified
        || tc.authorized_for != request.scope
        || tc.manifest_sha256 != request.toolchain_manifest_sha256
    {
        return Err(ClosureError::Unavailable);
    }
    let mut metadata = MetadataBudget::default();
    metadata.add(request)?;
    metadata.add(tc.roots)?;
    metadata.add(tc.modules)?;
    validate_toolchain(request, tc)?;
    let mut by_digest = BTreeMap::new();
    let mut builds = BTreeSet::new();
    for (i, item) in selected.iter().enumerate() {
        digest(item.manifest_sha256, "manifest_sha256")?;
        if by_digest.insert(item.manifest_sha256, i).is_some()
            || !builds.insert(item.scoped_build.key())
        {
            return Err(ClosureError::Conflict);
        }
        let manifest = item.manifest;
        if !manifest.build.declared_inputs.is_empty() {
            return Err(ClosureError::Incompatible);
        }
        validate_edges(&manifest.build.dependency_edges, &mut total)?;
        // Edge options were already refused, so there is no arbitrary JSON nesting to serialize.
        metadata.add(&item.manifest_sha256)?;
        metadata.add(&item.scoped_build)?;
        metadata.add(manifest)?;
        if manifest.build.toolchain_manifest_sha256 != request.toolchain_manifest_sha256
            || manifest.build.platform != request.platform
            || manifest.build.build_profile_sha256 != request.build_profile_sha256
            || manifest.mount_layout.version != request.layout_version
        {
            return Err(ClosureError::Incompatible);
        }
        if manifest.build_key != item.scoped_build.key() {
            return Err(ClosureError::Unavailable);
        }
    }
    let roots = edge_targets(&request.dependencies, &by_digest, selected)?;
    let edges = selected
        .iter()
        .map(|item| edge_targets(&item.manifest.build.dependency_edges, &by_digest, selected))
        .collect::<Result<Vec<_>>>()?;
    let mut reachable = BTreeSet::new();
    let mut pending = roots;
    while let Some(i) = pending.pop() {
        if reachable.insert(i) {
            pending.extend(&edges[i]);
        }
    }
    if reachable.len() != selected.len() {
        return Err(ClosureError::Conflict);
    }
    let names: Vec<_> = selected.iter().map(|s| s.manifest_sha256).collect();
    let order = topological(&names, &edges)?;
    let mut module_roots: BTreeSet<_> = tc.roots.iter().map(String::as_str).collect();
    // QED emits this root for fresh kernel replay; a package may not supply its own copy.
    module_roots.insert("QedRoot");
    let mut package_names = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut transitive = vec![BTreeSet::new(); selected.len()];
    let mut packages = Vec::new();
    for i in order {
        let item = &selected[i];
        let manifest = item.manifest;
        if manifest.digest()? != item.manifest_sha256 {
            return Err(ClosureError::Unavailable);
        }
        if !package_names.insert(manifest.build.package.as_str())
            || !sources.insert((
                manifest.build.repository.as_str(),
                manifest.build.subdirectory.as_str(),
            ))
        {
            return Err(ClosureError::Conflict);
        }
        let present: BTreeSet<_> = manifest
            .modules
            .iter()
            .map(|m| root_of(&m.identity.module))
            .collect();
        if !present.iter().copied().eq(manifest
            .mount_layout
            .module_roots
            .iter()
            .map(String::as_str))
        {
            return Err(ClosureError::Conflict);
        }
        for root in &manifest.mount_layout.module_roots {
            if !module_roots.insert(root) {
                return Err(ClosureError::Conflict);
            }
        }
        let mut deps = BTreeSet::new();
        for &d in &edges[i] {
            deps.insert(d);
            deps.extend(&transitive[d]);
        }
        check_imports(manifest, &deps, &by_digest, selected, tc)?;
        transitive[i] = deps;
        packages.push(PlannedPackage {
            manifest_sha256: item.manifest_sha256.into(),
            build_key: item.scoped_build.key().into(),
            dependency_edges: manifest.build.dependency_edges.clone(),
            module_roots: manifest.mount_layout.module_roots.clone(),
        });
    }
    let plan = ClosurePlan {
        schema: PLAN_SCHEMA,
        request: request.clone(),
        toolchain_roots: tc.roots.to_vec(),
        toolchain_inventory_sha256: canonical::sha256_of_serializable(&tc.modules)
            .map_err(IdentityError::from)?,
        packages,
    };
    MetadataBudget::default().add(&plan)?;
    Ok(plan)
}

fn check_imports(
    manifest: &PackageVersion,
    deps: &BTreeSet<usize>,
    by_digest: &BTreeMap<&str, usize>,
    selected: &[SelectedPackage<'_>],
    tc: &ToolchainSelection<'_>,
) -> Result<()> {
    for module in &manifest.modules {
        // A real Lean header may contain repeated module names with distinct import
        // modes (for example Init runtime and meta). Preserve each ordered edge;
        // the qualified measured view establishes the complete mode and part selection.
        for import in &module.imports {
            match &import.origin {
                // PackageVersion::validate has already checked local part identity and cycles.
                ImportOrigin::Local => {}
                ImportOrigin::Toolchain => {
                    let i = tc
                        .modules
                        .binary_search_by(|m| m.module.cmp(&import.module))
                        .map_err(|_| ClosureError::ImportMismatch)?;
                    if !import.parts.iter().all(|p| tc.modules[i].parts.contains(p)) {
                        return Err(ClosureError::ImportMismatch);
                    }
                }
                ImportOrigin::Package { manifest_sha256 } => {
                    let i = *by_digest
                        .get(manifest_sha256.as_str())
                        .filter(|i| deps.contains(i))
                        .ok_or(ClosureError::ImportMismatch)?;
                    let modules = &selected[i].manifest.modules;
                    let m = modules
                        .binary_search_by(|m| m.identity.module.cmp(&import.module))
                        .map_err(|_| ClosureError::ImportMismatch)?;
                    if !import.parts.iter().all(|p| {
                        modules[m]
                            .parts
                            .iter()
                            .any(|actual| actual.kind == p.kind && actual.sha256 == p.sha256)
                    }) {
                        return Err(ClosureError::ImportMismatch);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets_bound_edges_and_metadata() {
        let mut count = MAX_EDGES;
        let edge = DependencyEdge {
            name: "fixture".into(),
            build_key: "a".repeat(64),
            manifest_sha256: "b".repeat(64),
            role: "lean".into(),
            options: BTreeMap::new(),
        };
        assert_eq!(
            validate_edges(&[edge], &mut count),
            Err(ClosureError::Budget("dependency edges"))
        );
        let mut budget = MetadataBudget(MAX_METADATA_BYTES - 3);
        assert!(budget.add("a").is_ok());
        assert_eq!(budget.add("a"), Err(ClosureError::Budget("metadata bytes")));
    }

    #[test]
    fn topology_rejects_cycles_and_longest_path_not_first_visit() {
        assert_eq!(
            topological(&["a", "b"], &[vec![1], vec![0]]),
            Err(ClosureError::Cycle)
        );
        let names: Vec<_> = (0..MAX_DEPTH + 1).map(|_| "fixture").collect();
        let edges: Vec<_> = (0..names.len())
            .map(|i| {
                if i == 0 {
                    vec![]
                } else {
                    vec![i - 1, 0]
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                }
            })
            .collect();
        assert_eq!(
            topological(&names, &edges),
            Err(ClosureError::Budget("dependency depth"))
        );
        assert_eq!(
            topological(&["z", "a", "parent"], &[vec![], vec![], vec![0, 1]]).unwrap(),
            vec![1, 0, 2]
        );
    }
}
