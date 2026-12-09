//! Public, exact package discovery, evidence and stock Lake delivery.
//!
//! Only current signed admissions can select provider versions. A cache index, a
//! caller's digest, or a previously returned URL is never an entitlement.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use qed_core::{
    db::package_admission::{
        PublicArchiveSelection, PublicArtifact, PublicPackageDiscovery, PublicPackageReader,
    },
    package::{
        PackageVersion, RegistryPolicy, Scope,
        artifacts::allocated::{
            AllocationPort, AllocationVersion,
            s3::{
                MAX_SINGLE_PUT_BYTES, S3AllocationConfig, S3AllocationCredentials, S3AllocationPort,
            },
        },
    },
};
use sqlx::PgPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    api::{ApiError, ApiQuery},
    state::{AppState, Shared},
};

mod cache;
mod query;
use cache::ByteCache;
use query::Coordinates;
pub use query::{AdmissionResponse, ObjectQuery, ResolvePackage, ResolvePackageResponse};

const MAX_DOWNLOAD_BYTES: u64 = MAX_SINGLE_PUT_BYTES;
const DOWNLOAD_SLOTS: usize = 8;
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The configured process is a public, exact-version reader. Credentials and the
/// provider are private implementation details, not HTTP or MCP inputs.
pub struct RegistryServing {
    index: Box<dyn RegistryIndex>,
    provider: Arc<dyn AllocationPort>,
    slots: Arc<Semaphore>,
    byte_cache: ByteCache,
    // A bounded cache of immutable metadata, never an authorization cache.
    identities: Mutex<BTreeMap<String, (String, String)>>,
}

#[async_trait::async_trait]
trait RegistryIndex: Send + Sync {
    async fn discover(
        &self,
        query: &ResolvePackage,
        limit: i64,
    ) -> anyhow::Result<PublicPackageDiscovery>;
    async fn resolve(
        &self,
        coords: &Coordinates,
        object: PublicArtifact<'_>,
    ) -> anyhow::Result<Option<AllocationVersion>>;
    async fn archive(
        &self,
        coords: &Coordinates,
        hash: &str,
    ) -> anyhow::Result<Option<PublicArchiveSelection>>;
}

#[async_trait::async_trait]
impl RegistryIndex for PublicPackageReader {
    async fn discover(
        &self,
        query: &ResolvePackage,
        limit: i64,
    ) -> anyhow::Result<PublicPackageDiscovery> {
        self.discover_source_with_profile(
            &query.repository,
            &query.commit,
            &query.subdirectory,
            &query.toolchain_manifest_sha256,
            query.build_profile_sha256.as_deref(),
            limit,
        )
        .await
    }
    async fn resolve(
        &self,
        coords: &Coordinates,
        object: PublicArtifact<'_>,
    ) -> anyhow::Result<Option<AllocationVersion>> {
        self.resolve(&coords.manifest, &coords.transport, object)
            .await
    }
    async fn archive(
        &self,
        coords: &Coordinates,
        hash: &str,
    ) -> anyhow::Result<Option<PublicArchiveSelection>> {
        self.find_archive(&coords.manifest, &coords.transport, hash)
            .await
    }
}

impl RegistryServing {
    /// Absence of the registry policy keeps these routes disabled. Partial policy,
    /// an unpinned provider namespace or missing distinct read credentials fails startup.
    pub fn from_values(
        db: PgPool,
        var: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let Some(policy) = RegistryPolicy::from_values(var)? else {
            return Ok(None);
        };
        let required = |name: &str| {
            var(name)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("registry reader requires {name}"))
        };
        anyhow::ensure!(
            var("QED_ARTIFACTS_PREFIX").unwrap_or_default().is_empty(),
            "registry reader requires an unprefixed artifact namespace"
        );
        let credentials = S3AllocationCredentials {
            access_key_id: required("QED_REGISTRY_READ_ACCESS_KEY_ID")?,
            secret_access_key: required("QED_REGISTRY_READ_SECRET_ACCESS_KEY")?,
            session_token: var("QED_REGISTRY_READ_SESSION_TOKEN"),
        };
        anyhow::ensure!(
            var("AWS_ACCESS_KEY_ID").is_none_or(|key| key != credentials.access_key_id),
            "registry reader requires a distinct read-only credential"
        );
        let provider = S3AllocationPort::new(
            S3AllocationConfig {
                endpoint: required("QED_ARTIFACTS_ENDPOINT")?,
                region: var("QED_ARTIFACTS_REGION").unwrap_or_else(|| "nbg1".into()),
                bucket: required("QED_ARTIFACTS_BUCKET")?,
                scope: Scope::Public,
            },
            credentials,
        )?;
        let index = PublicPackageReader::new(db, &policy)?;
        anyhow::ensure!(
            provider.store_id() == index.store_id(),
            "registry reader store identity differs"
        );
        Ok(Some(Self {
            index: Box::new(index),
            provider: Arc::new(provider),
            slots: Arc::new(Semaphore::new(DOWNLOAD_SLOTS)),
            byte_cache: ByteCache::default(),
            identities: Mutex::new(BTreeMap::new()),
        }))
    }

    fn slot(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.slots.clone().try_acquire_owned().map_err(|_| {
            let mut error = ApiError::unavailable(
                "The package download slots are busy.",
                "Retry after a short delay.",
            );
            error.header("retry-after", "2".into());
            error
        })
    }

    async fn authorized(
        &self,
        coords: &Coordinates,
        artifact: PublicArtifact<'_>,
    ) -> Result<AllocationVersion, ApiError> {
        self.index
            .resolve(coords, artifact)
            .await
            .map_err(unavailable)?
            .ok_or_else(missing)
    }

    pub(crate) fn render_cache_metrics(&self, out: &mut String) {
        self.byte_cache.render_metrics(out);
    }

    async fn read(&self, selected: &AllocationVersion) -> Result<Bytes, ApiError> {
        if selected.key().scope() != Scope::Public
            || selected.store_id() != self.provider.store_id()
        {
            return Err(missing());
        }
        self.byte_cache
            .read(self.provider.as_ref(), selected)
            .await
            .map_err(unavailable)
    }

    async fn object(
        &self,
        coords: &Coordinates,
        artifact: PublicArtifact<'_>,
    ) -> Result<(Bytes, AllocationVersion), ApiError> {
        let before = self.authorized(coords, artifact).await?;
        let bytes = self.read(&before).await?;
        // Do not send after a known policy or scope change during the read or cache wait.
        if self.authorized(coords, artifact).await? != before {
            return Err(missing());
        }
        Ok((bytes, before))
    }

    async fn scope(
        &self,
        coords: &Coordinates,
        scope: &str,
        commit: Option<&str>,
        permit: OwnedSemaphorePermit,
    ) -> Result<OwnedSemaphorePermit, ApiError> {
        let cached = self
            .identities
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&coords.manifest)
            .cloned();
        let ((package, revision), permit) = if let Some(identity) = cached {
            (identity, permit)
        } else {
            let (bytes, selected) = self.object(coords, PublicArtifact::Manifest).await?;
            if selected.key().artifact().sha256() != coords.manifest {
                return Err(missing());
            }
            // A cancelled request must keep counting against the memory bound
            // until its blocking canonical descriptor parsing finishes.
            let (identity, permit) = tokio::task::spawn_blocking(move || {
                let manifest = PackageVersion::from_canonical(&bytes).map_err(unavailable)?;
                Ok::<_, ApiError>(((manifest.build.package, manifest.build.commit), permit))
            })
            .await
            .map_err(unavailable)??;
            let mut cache = self.identities.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= 256 {
                cache.clear();
            }
            cache.insert(coords.manifest.clone(), identity.clone());
            (identity, permit)
        };
        if package != scope || commit.is_some_and(|rev| rev != revision) {
            return Err(missing());
        }
        // Only the immutable name and revision are cached. The following
        // artifact lookup always checks the current signed admission and policy.
        Ok(permit)
    }

    async fn archive(
        &self,
        coords: &Coordinates,
        hash: &str,
    ) -> Result<(Bytes, AllocationVersion), ApiError> {
        let selection = self
            .index
            .archive(coords, hash)
            .await
            .map_err(unavailable)?
            .ok_or_else(missing)?;
        if selection.lake_hash != hash {
            return Err(missing());
        }
        // find_archive already performed the exact current selection. Read that
        // version (or its checked cached bytes), then recheck before sending.
        let bytes = self.read(&selection.artifact).await?;
        let version = self
            .authorized(
                coords,
                PublicArtifact::Archive {
                    input_hash: &selection.input_hash,
                    lake_hash: hash,
                },
            )
            .await?;
        if version != selection.artifact {
            return Err(missing());
        }
        Ok((bytes, version))
    }
}

fn missing() -> ApiError {
    ApiError::not_found(
        "QED has no current public package record for these exact coordinates.",
        "Resolve the exact source and toolchain again. Do not infer a dependency from a Lake hash alone.",
    )
}
fn unavailable(error: impl std::fmt::Display) -> ApiError {
    tracing::warn!(%error, "exact public package read failed");
    let mut e = ApiError::unavailable(
        "QED could not read the exact registered package bytes.",
        "Retry later or build the pinned dependency from source.",
    );
    e.header("retry-after", "10".into());
    e
}
fn serving(st: &AppState) -> Result<&RegistryServing, ApiError> {
    st.registry_packages.as_ref().ok_or_else(|| {
        ApiError::unavailable(
            "Public package delivery is not configured on this server.",
            "Build the pinned dependency from source.",
        )
    })
}
fn invalid(message: &'static str) -> ApiError {
    ApiError::bad_request(
        message,
        "Use the exact coordinates returned by GET /api/v1/packages/resolve.",
    )
}
fn hex_len(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub async fn resolve_json(
    st: &AppState,
    query: &ResolvePackage,
) -> Result<ResolvePackageResponse, ApiError> {
    let limit = query.validate()?;
    let page = serving(st)?
        .index
        .discover(query, limit)
        .await
        .map_err(unavailable)?;
    let ambiguous = page.is_ambiguous();
    Ok(ResolvePackageResponse {
        ambiguous,
        has_more: page.has_more,
        admissions: page
            .admissions
            .into_iter()
            .map(|a| AdmissionResponse::new(st, a))
            .collect(),
    })
}
pub async fn resolve(
    State(st): State<Shared>,
    ApiQuery(query): ApiQuery<ResolvePackage>,
) -> Result<Response, ApiError> {
    let mut response = Json(resolve_json(&st, &query).await?).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

struct HeldBytes {
    bytes: Bytes,
    _permit: OwnedSemaphorePermit,
}
impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
fn artifact_response(
    bytes: Bytes,
    selected: &AllocationVersion,
    permit: OwnedSemaphorePermit,
) -> Result<Response, ApiError> {
    let digest = selected.key().artifact();
    let mut response = Response::new(Body::from(Bytes::from_owner(HeldBytes {
        bytes,
        _permit: permit,
    })));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(digest.bytes()));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-qed-sha256",
        HeaderValue::from_str(digest.sha256()).map_err(unavailable)?,
    );
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", digest.sha256())).map_err(unavailable)?,
    );
    Ok(response)
}

pub async fn object(
    State(st): State<Shared>,
    Path((manifest, transport, kind)): Path<(String, String, String)>,
    ApiQuery(query): ApiQuery<ObjectQuery>,
) -> Result<Response, ApiError> {
    let coords = Coordinates::new(manifest, transport)?;
    let artifact = query.selector(&kind)?;
    let service = serving(&st)?;
    let permit = service.slot()?;
    let (bytes, selected) = service.object(&coords, artifact).await?;
    artifact_response(bytes, &selected, permit)
}
fn lake_rev(file: &str) -> Result<&str, ApiError> {
    file.strip_suffix(".jsonl")
        .filter(|v| hex_len(v, 40))
        .ok_or_else(|| {
            invalid("Lake revisions require the exact lowercase Git commit and .jsonl suffix.")
        })
}
fn lake_hash(file: &str) -> Result<&str, ApiError> {
    file.strip_suffix(".art").filter(|v| hex_len(v, 16)).ok_or_else(|| invalid("Lake artifacts require the exact sixteen lowercase hexadecimal digits and .art suffix."))
}
fn lake_scope(scope: &str) -> Result<(), ApiError> {
    if scope.len() <= 512
        && !scope.is_empty()
        && !scope.starts_with('.')
        && scope
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        Ok(())
    } else {
        Err(invalid("Lake scope must be the exact package name."))
    }
}
pub async fn revision(
    State(st): State<Shared>,
    Path((manifest, transport, scope, file)): Path<(String, String, String, String)>,
) -> Result<Response, ApiError> {
    let coords = Coordinates::new(manifest, transport)?;
    let revision = lake_rev(&file)?;
    lake_scope(&scope)?;
    let service = serving(&st)?;
    let permit = service.slot()?;
    let permit = service
        .scope(&coords, &scope, Some(revision), permit)
        .await?;
    let (bytes, selected) = service.object(&coords, PublicArtifact::Mapping).await?;
    artifact_response(bytes, &selected, permit)
}
pub async fn archive(
    State(st): State<Shared>,
    Path((manifest, transport, scope, file)): Path<(String, String, String, String)>,
) -> Result<Response, ApiError> {
    let coords = Coordinates::new(manifest, transport)?;
    let hash = lake_hash(&file)?;
    lake_scope(&scope)?;
    let service = serving(&st)?;
    let permit = service.slot()?;
    let permit = service.scope(&coords, &scope, None, permit).await?;
    let (bytes, selected) = service.archive(&coords, hash).await?;
    artifact_response(bytes, &selected, permit)
}

#[cfg(test)]
mod tests;
