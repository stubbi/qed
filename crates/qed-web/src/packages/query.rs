//! Exact public package request coordinates, selectors and serialized admission records.

use qed_core::{
    db::package_admission::{PackageObserver, PublicArtifact, PublicPackageAdmission},
    module::is_sha256,
    project::{MAX_PROJECT_PATH, RepoId, project_directory},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{hex_len, invalid};
use crate::{api::ApiError, state::AppState};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvePackage {
    /// Canonical HTTPS repository key without a scheme, such as github.com/example/base.
    #[schemars(length(min = 1, max = 512))]
    pub repository: String,
    /// Exact lowercase 40-digit Git commit.
    #[schemars(regex(pattern = r"^[0-9a-f]{40}$"))]
    pub commit: String,
    /// Project directory inside the repository. An empty string means the root.
    #[serde(default)]
    #[schemars(length(max = 255))]
    pub subdirectory: String,
    /// Exact toolchain manifest SHA-256, including the platform.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub toolchain_manifest_sha256: String,
    /// Optional exact build profile SHA-256. Other profiles do not count toward the result limit.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub build_profile_sha256: Option<String>,
    /// Admissions to return, from 1 to 64. Defaults to 16.
    #[schemars(range(min = 1, max = 64))]
    pub limit: Option<i64>,
}
impl ResolvePackage {
    pub(super) fn validate(&self) -> Result<i64, ApiError> {
        let limit = self.limit.unwrap_or(16);
        if !(1..=64).contains(&limit)
            || self.repository.len() > 512
            || self.repository.is_empty()
            || !RepoId::parse(&format!("https://{}", self.repository))
                .is_ok_and(|r| r.key() == self.repository)
            || self.subdirectory.len() > MAX_PROJECT_PATH
            || (!self.subdirectory.is_empty()
                && !project_directory(&self.subdirectory)
                    .is_ok_and(|path| path == self.subdirectory))
            || !hex_len(&self.commit, 40)
            || !is_sha256(&self.toolchain_manifest_sha256)
            || self
                .build_profile_sha256
                .as_deref()
                .is_some_and(|p| !is_sha256(p))
        {
            return Err(invalid(
                "Repository, commit, project directory, toolchain manifest, build profile or limit is not an exact supported identity.",
            ));
        }
        Ok(limit)
    }
}

#[derive(Serialize, JsonSchema)]
pub struct ResolvePackageResponse {
    pub admissions: Vec<AdmissionResponse>,
    pub ambiguous: bool,
    pub has_more: bool,
}
#[derive(Serialize, JsonSchema)]
pub struct AdmissionResponse {
    pub build_key: String,
    pub build_profile_sha256: String,
    pub manifest_sha256: String,
    pub transport_sha256: String,
    pub verification_id: Uuid,
    pub run_id: Uuid,
    pub finished_at: String,
    pub status: &'static str,
    pub attestation_sha256: String,
    pub coverage_sha256: String,
    pub log_entry_seq: u64,
    pub log_entry_sha256: String,
    pub signed_head_seq: u64,
    pub signed_head_sha256: String,
    pub signing_key_sha256: String,
    pub verification_url: String,
    pub manifest_url: String,
    pub transport_url: String,
    pub toolchain_manifest_url: String,
    pub coverage_url: String,
    /// Base URL for the stock Lake revision endpoint. Use the package name as scope.
    pub revision_endpoint: String,
    /// Base URL for the stock Lake artifact endpoint. Use the same scope.
    pub artifact_endpoint: String,
}
impl AdmissionResponse {
    pub(super) fn new(st: &AppState, admission: PublicPackageAdmission) -> Self {
        let base = st.cfg.url(&format!(
            "/api/v1/packages/{}/{}",
            admission.manifest_sha256, admission.transport_sha256
        ));
        Self {
            verification_url: st.cfg.url(&format!(
                "/api/v1/verifications/{}",
                admission.verification_id
            )),
            manifest_url: format!("{base}/objects/manifest"),
            transport_url: format!("{base}/objects/transport"),
            toolchain_manifest_url: format!("{base}/objects/toolchain_manifest"),
            coverage_url: format!(
                "{base}/objects/coverage?verification_id={}&attestation_sha256={}",
                admission.verification_id, admission.attestation_sha256
            ),
            revision_endpoint: format!("{base}/lake/revisions"),
            artifact_endpoint: format!("{base}/lake/artifacts"),
            build_key: admission.build_key,
            build_profile_sha256: admission.build_profile_sha256,
            manifest_sha256: admission.manifest_sha256,
            transport_sha256: admission.transport_sha256,
            verification_id: admission.verification_id,
            run_id: admission.run_id,
            finished_at: admission.finished_at,
            status: "verified",
            attestation_sha256: admission.attestation_sha256,
            coverage_sha256: admission.coverage_sha256,
            log_entry_seq: admission.log_entry_seq,
            log_entry_sha256: admission.log_entry_sha256,
            signed_head_seq: admission.signed_head_seq,
            signed_head_sha256: admission.signed_head_sha256,
            signing_key_sha256: admission.signing_key_sha256,
        }
    }
}

pub(super) struct Coordinates {
    pub(super) manifest: String,
    pub(super) transport: String,
}
impl Coordinates {
    pub(super) fn new(manifest: String, transport: String) -> Result<Self, ApiError> {
        if !is_sha256(&manifest) || !is_sha256(&transport) {
            return Err(invalid(
                "Manifest and transport must be exact lowercase SHA-256 digests.",
            ));
        }
        Ok(Self {
            manifest,
            transport,
        })
    }
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObjectQuery {
    #[schemars(length(min = 1, max = 4096))]
    pub path: Option<String>,
    #[schemars(length(min = 1, max = 512))]
    pub module: Option<String>,
    #[schemars(regex(pattern = r"^[0-9a-f]{16}$"))]
    pub input_hash: Option<String>,
    #[schemars(regex(pattern = r"^[0-9a-f]{16}$"))]
    pub lake_hash: Option<String>,
    pub verification_id: Option<Uuid>,
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub attestation_sha256: Option<String>,
    #[schemars(extend("enum" = ["lean", "lean4lean"]))]
    pub observer: Option<String>,
    #[schemars(length(min = 1, max = 512))]
    pub target: Option<String>,
}
fn logical_path(s: &str) -> bool {
    s.len() <= 4096
        && !s.is_empty()
        && !s.chars().any(|c| c.is_control() || c == '\\')
        && s.split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && !p.starts_with(".wh."))
}
fn module_name(s: &str) -> bool {
    s.len() <= 512
        && !s.is_empty()
        && s.split('.').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_'".contains(&b))
        })
}
impl ObjectQuery {
    pub(super) fn selector(&self, kind: &str) -> Result<PublicArtifact<'_>, ApiError> {
        let count = [
            self.path.is_some(),
            self.module.is_some(),
            self.input_hash.is_some(),
            self.lake_hash.is_some(),
            self.verification_id.is_some(),
            self.attestation_sha256.is_some(),
            self.observer.is_some(),
            self.target.is_some(),
        ]
        .into_iter()
        .filter(|p| *p)
        .count();
        let evidence = self
            .verification_id
            .filter(|id| !id.is_nil())
            .zip(self.attestation_sha256.as_deref().filter(|s| is_sha256(s)));
        let error = || invalid("The object kind or its exact selector fields are invalid.");
        let artifact = match (kind, count) {
            ("manifest", 0) => PublicArtifact::Manifest,
            ("source_tree", 0) => PublicArtifact::SourceTree,
            ("toolchain_manifest", 0) => PublicArtifact::ToolchainManifest,
            ("build_profile", 0) => PublicArtifact::BuildProfile,
            ("transport", 0) => PublicArtifact::Transport,
            ("mapping", 0) => PublicArtifact::Mapping,
            ("file", 1) => PublicArtifact::File(
                self.path
                    .as_deref()
                    .filter(|s| logical_path(s))
                    .ok_or_else(error)?,
            ),
            ("module_view", 1) => PublicArtifact::ModuleView(
                self.module
                    .as_deref()
                    .filter(|s| module_name(s))
                    .ok_or_else(error)?,
            ),
            ("archive", 2) => PublicArtifact::Archive {
                input_hash: self
                    .input_hash
                    .as_deref()
                    .filter(|s| hex_len(s, 16))
                    .ok_or_else(error)?,
                lake_hash: self
                    .lake_hash
                    .as_deref()
                    .filter(|s| hex_len(s, 16))
                    .ok_or_else(error)?,
            },
            ("coverage", 2) => {
                let (verification_id, attestation_sha256) = evidence.ok_or_else(error)?;
                PublicArtifact::Coverage {
                    verification_id,
                    attestation_sha256,
                }
            }
            ("synthetic_root", 2) => {
                let (verification_id, attestation_sha256) = evidence.ok_or_else(error)?;
                PublicArtifact::SyntheticRoot {
                    verification_id,
                    attestation_sha256,
                }
            }
            ("coverage_view", 4) => {
                let (verification_id, attestation_sha256) = evidence.ok_or_else(error)?;
                let observer = match self.observer.as_deref() {
                    Some("lean") => PackageObserver::Lean,
                    Some("lean4lean") => PackageObserver::Lean4Lean,
                    _ => return Err(error()),
                };
                let target = self
                    .target
                    .as_deref()
                    .filter(|s| module_name(s))
                    .ok_or_else(error)?;
                PublicArtifact::CoverageView {
                    verification_id,
                    attestation_sha256,
                    observer,
                    target,
                }
            }
            _ => return Err(error()),
        };
        Ok(artifact)
    }
}
