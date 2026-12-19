//! Exact per-run coordinates of independently admitted public dependencies.
//! Validation here proves equality of immutable descriptor graphs and lock pins, not
//! current authorization, a signature, entitlement, or a proof verdict. The caller must
//! independently establish those properties for each selected admission.

use super::{ArtifactRole, LakeGitPin, LakeSourcePins, PackageVersion, Result, digest, require};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

// The current consumer stages at most eight separate public package selections. A later
// dependent capture profile may impose a smaller limit, never weaken this validation.
pub const MAX_REGISTRY_DEPENDENCIES: usize = 8;
/// Own package, toolchain, and synthetic root consume three of the eight observer slots.
pub const MAX_REGISTRY_CAPTURE_DEPENDENCIES: usize = 5;

/// The precise admission used for one flattened lock pin. This per-run coordinate is
/// intentionally stricter than the content identity (`DependencyEdge`): readmission of
/// identical manifest bytes does not replace the original selected admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDependencyEvidence {
    pub pin: LakeGitPin,
    pub build_key: String,
    pub manifest_sha256: String,
    pub transport_sha256: String,
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub log_entry_seq: u64,
    pub log_entry_sha256: String,
    pub signed_head_seq: u64,
    pub signed_head_sha256: String,
    pub signing_key_sha256: String,
}

impl RegistryDependencyEvidence {
    fn validate(&self) -> Result<()> {
        for (value, field) in [
            (&self.build_key, "lineage.build_key"),
            (&self.manifest_sha256, "lineage.manifest_sha256"),
            (&self.transport_sha256, "lineage.transport_sha256"),
            (&self.attestation_sha256, "lineage.attestation_sha256"),
            (&self.log_entry_sha256, "lineage.log_entry_sha256"),
            (&self.signed_head_sha256, "lineage.signed_head_sha256"),
            (&self.signing_key_sha256, "lineage.signing_key_sha256"),
        ] {
            digest(value, field)?;
        }
        require(
            !self.verification_id.is_nil()
                && self.log_entry_seq > 0
                && self.signed_head_seq >= self.log_entry_seq
                && self.signed_head_seq <= i64::MAX as u64,
            "lineage.inclusion",
            "invalid verification or log coordinate",
        )
    }

    /// A child's lock may describe the same pin as direct while its parent's lock names it
    /// inherited. Scope/ref syntax is likewise local to that lock. Exact source and every
    /// admission coordinate must agree; the complete individual pins are separately checked
    /// against each original lockfile in its own order.
    fn same_admission(&self, other: &Self) -> bool {
        self.pin.name == other.pin.name
            && self.pin.repository == other.pin.repository
            && self.pin.commit == other.pin.commit
            && self.pin.subdirectory == other.pin.subdirectory
            && self.build_key == other.build_key
            && self.manifest_sha256 == other.manifest_sha256
            && self.transport_sha256 == other.transport_sha256
            && self.verification_id == other.verification_id
            && self.attestation_sha256 == other.attestation_sha256
            && self.log_entry_seq == other.log_entry_seq
            && self.log_entry_sha256 == other.log_entry_sha256
            && self.signed_head_seq == other.signed_head_seq
            && self.signed_head_sha256 == other.signed_head_sha256
            && self.signing_key_sha256 == other.signing_key_sha256
    }
}

pub const DEPENDENT_COVERAGE_SCHEMA: &str = "qed.registry-package-coverage/v3";
pub const DEPENDENT_VIEW_SCHEMA: &str = "qed.ordinary-package-import-view/v2";
/// Exact helper location in the pinned v4.33.1-core production image.
pub const REGISTRY_DEPENDENT_MODCHECK: &str = "/opt/qed-export/v4.33.1/bin/qed-modcheck";

/// Explicit root slots of the dependent package's full fresh replay. These are
/// immutable origins, not the observation's ephemeral filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RegistryCoverageRoot {
    Toolchain { manifest_sha256: String },
    Local { source_tree_sha256: String },
    Dependency { manifest_sha256: String },
    Synthetic { olean_sha256: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDependentCoverage {
    pub dependencies: Vec<RegistryDependencyEvidence>,
    pub closure_sha256: String,
    pub override_sha256: String,
    pub own_modules: Vec<String>,
    pub replay_modules: Vec<String>,
    pub roots: Vec<RegistryCoverageRoot>,
}

/// A selection with its own frozen lock and committed (independently authenticated)
/// flattened roster. A leaf has an empty roster. No embedded recursive objects are needed.
pub struct SelectedDependencyLineage<'a> {
    pub manifest: &'a PackageVersion,
    pub evidence: &'a RegistryDependencyEvidence,
    pub source_pins: &'a LakeSourcePins,
    pub dependencies: &'a [RegistryDependencyEvidence],
}

/// Check the complete flattened selections against the root's lock and each selected
/// manifest's own graph and authenticated roster. Work is bounded by eight pins, and
/// edges always descend to earlier log entries. `resolve_closure` and the Lake override
/// projection must still check the complete import closure and root build identity.
pub fn validate_registry_lineage(
    root: &LakeSourcePins,
    selected: &[SelectedDependencyLineage<'_>],
) -> Result<()> {
    require(
        selected.len() == root.pins().len() && selected.len() <= MAX_REGISTRY_DEPENDENCIES,
        "lineage.selection",
        "selection count differs from the bounded root lock",
    )?;
    let mut by_name = BTreeMap::new();
    let mut manifests = BTreeSet::new();
    let mut verifications = BTreeSet::new();
    for (pin, selection) in root.pins().iter().zip(selected) {
        let evidence = selection.evidence;
        evidence.validate()?;
        let manifest = selection.manifest;
        require(
            &evidence.pin == pin
                && pin.name == manifest.build.package
                && pin.repository == manifest.build.repository
                && pin.commit == manifest.build.commit
                && pin.subdirectory == manifest.build.subdirectory
                && evidence.build_key == manifest.build_key
                && evidence.manifest_sha256 == manifest.digest()?,
            "lineage.identity",
            "selected package differs from its exact lock pin or manifest",
        )?;
        require(
            by_name.insert(pin.name.as_str(), selection).is_none()
                && manifests.insert(evidence.manifest_sha256.as_str())
                && verifications.insert(evidence.verification_id),
            "lineage.selection",
            "duplicate package, manifest or verification selection",
        )?;
        let lock = selection.source_pins;
        require(
            lock.package() == pin.name
                && lock.pins().len() == selection.dependencies.len()
                && lock.pins().len() < MAX_REGISTRY_DEPENDENCIES
                && manifest.files.iter().any(|f| {
                    f.path == "lake-manifest.json"
                        && f.role == ArtifactRole::Source
                        && f.sha256 == lock.sha256()
                        && f.size == lock.bytes()
                }),
            "lineage.source_lock",
            "selected package lock or roster differs from its manifest",
        )?;
        for (child_pin, child) in lock.pins().iter().zip(selection.dependencies) {
            child.validate()?;
            require(
                child_pin == &child.pin,
                "lineage.source_lock",
                "committed child roster differs from its original lock order",
            )?;
        }
    }
    // Validate all direct edges against exact selected identities before following them.
    for selection in selected {
        let direct = &selection.manifest.build.dependency_edges;
        require(
            direct.iter().map(|edge| edge.name.as_str()).eq(selection
                .source_pins
                .direct_pins()
                .map(|pin| pin.name.as_str())),
            "lineage.edges",
            "committed direct edge order differs from selected package lock",
        )?;
        require(
            direct.len() <= selected.len(),
            "lineage.edges",
            "too many direct edges",
        )?;
        for edge in direct {
            require(
                by_name.get(edge.name.as_str()).is_some_and(|child| {
                    edge.build_key == child.evidence.build_key
                        && edge.manifest_sha256 == child.evidence.manifest_sha256
                        && child.evidence.signed_head_seq < selection.evidence.log_entry_seq
                }),
                "lineage.edges",
                "edge differs from selected admission or is not earlier in the log",
            )?;
        }
    }
    let descend = |starts: Vec<String>| {
        let mut seen = BTreeSet::new();
        let mut next = starts;
        while let Some(name) = next.pop() {
            if seen.insert(name.clone()) {
                // All roots come from the validated root lock; all edges were checked above.
                if let Some(selection) = by_name.get(name.as_str()) {
                    next.extend(
                        selection
                            .manifest
                            .build
                            .dependency_edges
                            .iter()
                            .map(|edge| edge.name.clone()),
                    );
                }
            }
        }
        seen
    };
    require(
        descend(root.direct_pins().map(|pin| pin.name.clone()).collect()).len() == selected.len(),
        "lineage.edges",
        "root lock includes an unreachable inherited pin",
    )?;
    for selection in selected {
        let direct: BTreeSet<_> = selection
            .manifest
            .build
            .dependency_edges
            .iter()
            .map(|edge| edge.name.as_str())
            .collect();
        let closure = descend(direct.iter().map(|name| (*name).to_owned()).collect());
        require(
            closure.len() == selection.dependencies.len()
                && !closure.contains(selection.evidence.pin.name.as_str()),
            "lineage.roster",
            "committed child roster is not its complete reachable closure",
        )?;
        for child in selection.dependencies {
            require(
                closure.contains(child.pin.name.as_str())
                    && child.pin.inherited != direct.contains(child.pin.name.as_str())
                    && by_name
                        .get(child.pin.name.as_str())
                        .is_some_and(|current| child.same_admission(current.evidence)),
                "lineage.roster",
                "committed child pin or exact admission differs from root selection",
            )?;
        }
    }
    Ok(())
}
