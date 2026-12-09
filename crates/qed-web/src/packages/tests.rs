use super::*;
use qed_core::db::package_admission::PublicPackageAdmission;
use qed_core::package::artifacts::{ArtifactDigest, StoreId, Version, allocated::AllocationKey};
use uuid::Uuid;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REV: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const LAKE: &str = "0123456789abcdef";

#[test]
fn exact_request_coordinates_and_kind_selectors() {
    let source = ResolvePackage {
        repository: "github.com/example/base".into(),
        commit: REV.into(),
        subdirectory: "registry-base".into(),
        toolchain_manifest_sha256: SHA.into(),
        build_profile_sha256: Some(SHA.into()),
        limit: Some(64),
    };
    assert!(source.validate().is_ok());
    assert!(
        ResolvePackage {
            build_profile_sha256: Some("latest".into()),
            ..source.clone()
        }
        .validate()
        .is_err()
    );
    assert!(
        ResolvePackage {
            commit: "main".into(),
            ..source.clone()
        }
        .validate()
        .is_err()
    );
    assert!(
        ResolvePackage {
            repository: "https://github.com/example/base".into(),
            ..source.clone()
        }
        .validate()
        .is_err()
    );
    assert!(
        ResolvePackage {
            limit: Some(65),
            ..source
        }
        .validate()
        .is_err()
    );
    assert!(Coordinates::new(SHA.into(), SHA.into()).is_ok());
    assert!(Coordinates::new("LATEST".into(), SHA.into()).is_err());
    assert!(matches!(
        ObjectQuery::default().selector("manifest").unwrap(),
        PublicArtifact::Manifest
    ));
    assert!(
        ObjectQuery {
            module: Some("Base.Core".into()),
            ..Default::default()
        }
        .selector("manifest")
        .is_err()
    );
    assert!(ObjectQuery::default().selector("archive").is_err());
    assert!(matches!(
        ObjectQuery {
            input_hash: Some(LAKE.into()),
            lake_hash: Some(LAKE.into()),
            ..Default::default()
        }
        .selector("archive")
        .unwrap(),
        PublicArtifact::Archive { .. }
    ));
    assert!(
        ObjectQuery {
            path: Some("../source.lean".into()),
            ..Default::default()
        }
        .selector("file")
        .is_err()
    );
    assert!(
        ObjectQuery {
            verification_id: Some(Uuid::new_v4()),
            ..Default::default()
        }
        .selector("coverage")
        .is_err()
    );
    assert!(
        ObjectQuery {
            verification_id: Some(Uuid::new_v4()),
            attestation_sha256: Some(SHA.into()),
            observer: Some("lean4lean".into()),
            target: Some("Base.Core".into()),
            ..Default::default()
        }
        .selector("coverage_view")
        .is_ok()
    );
    assert_eq!(lake_rev(&format!("{REV}.jsonl")).unwrap(), REV);
    assert_eq!(lake_hash(&format!("{LAKE}.art")).unwrap(), LAKE);
    assert!(lake_rev(&format!("{REV}.json")).is_err());
    assert!(lake_hash(&format!("{LAKE}.ltar")).is_err());
}

#[tokio::test]
async fn explicit_reader_configuration_cannot_fall_back_to_writer() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://qed@localhost/qed")
        .unwrap();
    assert!(
        RegistryServing::from_values(pool.clone(), &|_| None)
            .unwrap()
            .is_none()
    );
    let mut vars = BTreeMap::from([
        ("QED_REGISTRY_STORE_SHA256", SHA.to_string()),
        ("QED_REGISTRY_PUBLIC_SOURCES", "[]".to_string()),
        (
            "QED_REGISTRY_LOG_KEY_HEX",
            hex::encode(
                ed25519_dalek::SigningKey::from_bytes(&[9; 32])
                    .verifying_key()
                    .as_bytes(),
            ),
        ),
        ("QED_ARTIFACTS_BUCKET", "test-bucket".to_string()),
        (
            "QED_ARTIFACTS_ENDPOINT",
            "https://nbg1.your-objectstorage.com".to_string(),
        ),
        ("AWS_ACCESS_KEY_ID", "not-a-reader".to_string()),
        ("AWS_SECRET_ACCESS_KEY", "writer".to_string()),
    ]);
    assert!(RegistryServing::from_values(pool.clone(), &|k| vars.get(k).cloned()).is_err());
    vars.insert("QED_REGISTRY_READ_ACCESS_KEY_ID", "read-key".into());
    vars.insert("QED_REGISTRY_READ_SECRET_ACCESS_KEY", "read-secret".into());
    // Still refuse a store which does not match the configured identity.
    assert!(RegistryServing::from_values(pool.clone(), &|k| vars.get(k).cloned()).is_err());
    let identity = S3AllocationPort::new(
        S3AllocationConfig {
            endpoint: vars["QED_ARTIFACTS_ENDPOINT"].clone(),
            region: "nbg1".into(),
            bucket: vars["QED_ARTIFACTS_BUCKET"].clone(),
            scope: Scope::Public,
        },
        S3AllocationCredentials {
            access_key_id: "read-key".into(),
            secret_access_key: "read-secret".into(),
            session_token: None,
        },
    )
    .unwrap();
    vars.insert(
        "QED_REGISTRY_STORE_SHA256",
        identity.store_id().digest().into(),
    );
    assert!(
        RegistryServing::from_values(pool.clone(), &|k| vars.get(k).cloned())
            .unwrap()
            .is_some()
    );
    vars.insert("QED_ARTIFACTS_PREFIX", "other".into());
    assert!(RegistryServing::from_values(pool, &|k| vars.get(k).cloned()).is_err());
}

#[tokio::test]
async fn verified_response_holds_slot_until_body_dropped() {
    let raw = b"immutable".to_vec();
    let selected = Version::new(
        StoreId::new(SHA.into()).unwrap(),
        AllocationKey::new(
            Scope::Public,
            Uuid::new_v4(),
            ArtifactDigest::new(qed_core::sha256_hex(&raw), raw.len() as u64).unwrap(),
        )
        .unwrap(),
        "exact".into(),
    )
    .unwrap();
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let permit = slots.clone().try_acquire_owned().unwrap();
    let reply = artifact_response(raw.into(), &selected, permit).unwrap();
    assert_eq!(
        reply.headers()["x-qed-sha256"],
        selected.key().artifact().sha256()
    );
    assert_eq!(reply.headers()["content-length"], "9");
    assert_eq!(reply.headers()["cache-control"], "no-store");
    assert!(slots.clone().try_acquire_owned().is_err());
    drop(reply);
    assert!(slots.try_acquire_owned().is_ok());
}

use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, Layout, MODULE_KEY_SCHEMA, ModuleIdentity, ModulePart,
    ModuleRecord, PACKAGE_BUILD_SCHEMA, PACKAGE_VERSION_SCHEMA, PartKind, Platform,
    REGISTRY_LAYOUT_V1,
    artifacts::{ArtifactError, ArtifactResult, ArtifactStream, ExactRead, allocated::WritePermit},
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tower::ServiceExt;

struct TestIndex {
    coords: (String, String),
    enabled: Arc<AtomicBool>,
    admission: PublicPackageAdmission,
    objects: Arc<Mutex<BTreeMap<String, AllocationVersion>>>,
    resolves: Arc<AtomicUsize>,
    deny_at: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl RegistryIndex for TestIndex {
    async fn discover(
        &self,
        query: &ResolvePackage,
        _: i64,
    ) -> anyhow::Result<PublicPackageDiscovery> {
        let allowed = self.enabled.load(Ordering::SeqCst)
            && query.repository == "github.com/example/base"
            && query.commit == REV
            && query.subdirectory.is_empty()
            && query.toolchain_manifest_sha256 == SHA
            && query
                .build_profile_sha256
                .as_deref()
                .is_none_or(|p| p == self.admission.build_profile_sha256);
        Ok(PublicPackageDiscovery {
            admissions: if allowed {
                vec![self.admission.clone()]
            } else {
                vec![]
            },
            has_more: false,
        })
    }
    async fn resolve(
        &self,
        coords: &Coordinates,
        artifact: PublicArtifact<'_>,
    ) -> anyhow::Result<Option<AllocationVersion>> {
        let call = self.resolves.fetch_add(1, Ordering::SeqCst) + 1;
        if call == self.deny_at.load(Ordering::SeqCst) {
            self.enabled.store(false, Ordering::SeqCst);
        }
        if !self.enabled.load(Ordering::SeqCst)
            || coords.manifest != self.coords.0
            || coords.transport != self.coords.1
        {
            return Ok(None);
        }
        let name = match artifact {
            PublicArtifact::Manifest => "manifest",
            PublicArtifact::Mapping => "mapping",
            PublicArtifact::Archive {
                input_hash,
                lake_hash,
            } if input_hash == "fedcba9876543210" && lake_hash == LAKE => "archive",
            _ => return Ok(None),
        };
        Ok(self.objects.lock().unwrap().get(name).cloned())
    }
    async fn archive(
        &self,
        coords: &Coordinates,
        hash: &str,
    ) -> anyhow::Result<Option<PublicArchiveSelection>> {
        if hash != LAKE {
            return Ok(None);
        }
        Ok(self
            .resolve(
                coords,
                PublicArtifact::Archive {
                    input_hash: "fedcba9876543210",
                    lake_hash: hash,
                },
            )
            .await?
            .map(|artifact| PublicArchiveSelection {
                input_hash: "fedcba9876543210".into(),
                lake_hash: hash.into(),
                artifact,
            }))
    }
}

struct TestPort {
    store: StoreId,
    bytes: BTreeMap<String, Vec<u8>>,
    enabled: Arc<AtomicBool>,
    corrupt: AtomicBool,
    revoke: AtomicBool,
    reads: AtomicUsize,
    delay_ms: AtomicU64,
    gate: Mutex<Option<Arc<ReadGate>>>,
}
struct ReadGate {
    started: Semaphore,
    release: Semaphore,
}
impl ReadGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Semaphore::new(0),
            release: Semaphore::new(0),
        })
    }
    async fn wait_started(&self) {
        tokio::time::timeout(Duration::from_secs(2), self.started.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
    }
}
#[async_trait::async_trait]
impl AllocationPort for TestPort {
    fn store_id(&self) -> &StoreId {
        &self.store
    }
    async fn write_once(
        &self,
        _: WritePermit,
        _: ArtifactStream,
    ) -> ArtifactResult<AllocationVersion> {
        panic!("web delivery must never write")
    }
    async fn read_exact(
        &self,
        selected: &AllocationVersion,
    ) -> ArtifactResult<ExactRead<AllocationVersion>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.started.add_permits(1);
            gate.release.acquire().await.unwrap().forget();
        }
        let delay = self.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let mut raw = self
            .bytes
            .get(selected.key().artifact().sha256())
            .cloned()
            .ok_or(ArtifactError::StoreFailure)?;
        if self.corrupt.load(Ordering::SeqCst) {
            raw[0] ^= 1;
        }
        if self.revoke.load(Ordering::SeqCst) {
            self.enabled.store(false, Ordering::SeqCst);
        }
        let chunks: Vec<_> = raw.chunks(1 << 20).map(|b| Ok(b.to_vec())).collect();
        Ok(ExactRead {
            version: selected.clone(),
            chunks: Box::pin(futures::stream::iter(chunks)),
        })
    }
}
fn fixture_manifest() -> Vec<u8> {
    let source = b"theorem t : True := True.intro";
    let olean = b"ordinary fixture";
    let build = BuildInputs {
        schema: PACKAGE_BUILD_SCHEMA.into(),
        package: "base".into(),
        repository: "github.com/example/base".into(),
        commit: REV.into(),
        subdirectory: String::new(),
        source_tree_sha256: SHA.into(),
        toolchain_manifest_sha256: SHA.into(),
        platform: Platform {
            os: "linux".into(),
            architecture: "amd64".into(),
            variant: String::new(),
        },
        build_profile_sha256: SHA.into(),
        dependency_edges: vec![],
        declared_inputs: vec![],
    };
    let part = Artifact {
        path: ".lake/build/lib/lean/Base.olean".into(),
        mode: 0o644,
        size: olean.len() as u64,
        sha256: qed_core::sha256_hex(olean),
        lake_hash: Some(LAKE.into()),
        role: ArtifactRole::Module,
    };
    let identity = ModuleIdentity {
        schema: MODULE_KEY_SCHEMA.into(),
        module: "Base".into(),
        source_sha256: qed_core::sha256_hex(source),
        toolchain_manifest_sha256: SHA.into(),
        closure_sha256: SHA.into(),
    };
    PackageVersion {
        schema: PACKAGE_VERSION_SCHEMA.into(),
        build_key: build.key().unwrap(),
        build,
        mount_layout: Layout {
            version: REGISTRY_LAYOUT_V1.into(),
            module_roots: vec!["Base".into()],
        },
        files: vec![
            part.clone(),
            Artifact {
                path: "Base.lean".into(),
                mode: 0o644,
                size: source.len() as u64,
                sha256: qed_core::sha256_hex(source),
                lake_hash: None,
                role: ArtifactRole::Source,
            },
        ],
        modules: vec![ModuleRecord {
            key: identity.key().unwrap(),
            identity,
            parts: vec![ModulePart {
                kind: PartKind::Olean,
                path: part.path,
                sha256: part.sha256,
            }],
            imports: vec![],
        }],
    }
    .canonical_bytes()
    .unwrap()
}
struct Fixture {
    router: axum::Router,
    port: Arc<TestPort>,
    state: Arc<AppState>,
    base: String,
    manifest: Vec<u8>,
    map: Vec<u8>,
    archive: Vec<u8>,
    selections: Arc<Mutex<BTreeMap<String, AllocationVersion>>>,
    resolves: Arc<AtomicUsize>,
    deny_at: Arc<AtomicUsize>,
}
fn fixture() -> Fixture {
    fixture_with_archive(b"versioned Lake archive fixture".to_vec())
}
fn fixture_with_archive(archive: Vec<u8>) -> Fixture {
    let manifest = fixture_manifest();
    let map = b"\"2026-03-17\"\n[\"fedcba9876543210\",\"0123456789abcdef.ltar\"]\n".to_vec();
    let manifest_sha = qed_core::sha256_hex(&manifest);
    let transport_sha = "d".repeat(64);
    let store = StoreId::new("e".repeat(64)).unwrap();
    let enabled = Arc::new(AtomicBool::new(true));
    let mut objects = BTreeMap::new();
    let mut bytes = BTreeMap::new();
    for (name, raw) in [
        ("manifest", &manifest),
        ("mapping", &map),
        ("archive", &archive),
    ] {
        let digest = ArtifactDigest::new(qed_core::sha256_hex(raw), raw.len() as u64).unwrap();
        bytes.insert(digest.sha256().into(), raw.clone());
        objects.insert(
            name.into(),
            Version::new(
                store.clone(),
                AllocationKey::new(Scope::Public, Uuid::new_v4(), digest).unwrap(),
                "pinned-version".into(),
            )
            .unwrap(),
        );
    }
    let admission = PublicPackageAdmission {
        build_key: PackageVersion::from_canonical(&manifest).unwrap().build_key,
        build_profile_sha256: PackageVersion::from_canonical(&manifest)
            .unwrap()
            .build
            .build_profile_sha256,
        manifest_sha256: manifest_sha.clone(),
        transport_sha256: transport_sha.clone(),
        verification_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
        finished_at: "2026-12-08T00:00:00Z".into(),
        attestation_sha256: SHA.into(),
        coverage_sha256: SHA.into(),
        log_entry_seq: 7,
        log_entry_sha256: SHA.into(),
        signed_head_seq: 8,
        signed_head_sha256: SHA.into(),
        signing_key_sha256: SHA.into(),
    };
    let selections = Arc::new(Mutex::new(objects));
    let resolves = Arc::new(AtomicUsize::new(0));
    let deny_at = Arc::new(AtomicUsize::new(0));
    let index = TestIndex {
        coords: (manifest_sha.clone(), transport_sha.clone()),
        enabled: enabled.clone(),
        admission,
        objects: selections.clone(),
        resolves: resolves.clone(),
        deny_at: deny_at.clone(),
    };
    let port = Arc::new(TestPort {
        store,
        bytes,
        enabled,
        corrupt: AtomicBool::new(false),
        revoke: AtomicBool::new(false),
        reads: AtomicUsize::new(0),
        delay_ms: AtomicU64::new(0),
        gate: Mutex::new(None),
    });
    let db = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://qed@localhost/qed")
        .unwrap();
    let mut st = AppState::new(
        db,
        crate::config::Config::for_tests("postgres://qed@localhost/qed"),
    );
    st.registry_packages = Some(RegistryServing {
        index: Box::new(index),
        provider: port.clone(),
        slots: Arc::new(Semaphore::new(2)),
        byte_cache: ByteCache::default(),
        identities: Mutex::new(BTreeMap::new()),
    });
    let state = Arc::new(st);
    Fixture {
        router: crate::app(state.clone()),
        state,
        port,
        base: format!("/api/v1/packages/{manifest_sha}/{transport_sha}"),
        manifest,
        map,
        archive,
        selections,
        resolves,
        deny_at,
    }
}
async fn get(router: &axum::Router, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header("host", "qedsquare.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        body.collect().await.unwrap().to_bytes().to_vec(),
    )
}
#[tokio::test]
async fn exact_http_discovery_stock_lake_and_recheck_policy() {
    let f = fixture();
    let query = format!(
        "/api/v1/packages/resolve?repository=github.com%2Fexample%2Fbase&commit={REV}&toolchain_manifest_sha256={SHA}"
    );
    let (status, _, raw) = get(&f.router, &query).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&raw));
    let discovery: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(discovery["admissions"].as_array().unwrap().len(), 1);
    assert_eq!(discovery["admissions"][0]["status"], "verified");
    let profile = discovery["admissions"][0]["build_profile_sha256"]
        .as_str()
        .unwrap();
    assert_eq!(
        profile,
        PackageVersion::from_canonical(&f.manifest)
            .unwrap()
            .build
            .build_profile_sha256
    );
    let (status, _, same) = get(
        &f.router,
        &format!("{query}&build_profile_sha256={profile}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&same).unwrap(),
        discovery
    );
    let (status, _, miss) = get(
        &f.router,
        &format!("{query}&build_profile_sha256={}", "9".repeat(64)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&miss).unwrap()["admissions"],
        serde_json::json!([])
    );
    let (status, _, _) = get(&f.router, &format!("{query}&build_profile_sha256=latest")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        discovery["admissions"][0]["finished_at"],
        "2026-12-08T00:00:00Z"
    );
    assert_eq!(
        discovery["admissions"][0]["revision_endpoint"],
        format!("https://qedsquare.com{}/lake/revisions", f.base)
    );
    assert!(!String::from_utf8_lossy(&raw).contains("pinned-version"));
    let schema = crate::openapi::document("https://qedsquare.com");
    let reply_schema = &schema["paths"]["/api/v1/packages/resolve"]["get"]["responses"]["200"]["content"]
        ["application/json"]["schema"];
    assert!(
        crate::schema_check::check(
            &discovery,
            reply_schema,
            &schema,
            crate::schema_check::Mode::Strict
        )
        .is_empty()
    );

    let (status, headers, raw) = get(&f.router, &format!("{}/objects/manifest", f.base)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, f.manifest);
    assert_eq!(headers["x-qed-sha256"], qed_core::sha256_hex(&raw));
    let revision = format!("{}/lake/revisions/base/{REV}.jsonl", f.base);
    let artifact = format!("{}/lake/artifacts/base/{LAKE}.art", f.base);
    let (status, _, raw) = get(&f.router, &revision).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, f.map);
    let old_reads = f.port.reads.load(Ordering::SeqCst);
    let (status, _, raw) = get(&f.router, &artifact).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, f.archive);
    assert_eq!(
        f.port.reads.load(Ordering::SeqCst),
        old_reads + 1,
        "repeat stock lookup should not fetch the manifest again"
    );

    for path in [
        format!("{}/lake/revisions/wrong/{REV}.jsonl", f.base),
        format!("{}/lake/revisions/base/{}.jsonl", f.base, "c".repeat(40)),
        format!("{}/lake/artifacts/wrong/{LAKE}.art", f.base),
        format!("{}/lake/artifacts/base/1111111111111111.art", f.base),
    ] {
        assert_eq!(get(&f.router, &path).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        get(
            &f.router,
            &format!("{}/objects/manifest?path=Base.lean", f.base)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // Corruption and a revoked current admission both stop before any artifact bytes.
    // Use a fresh exact allocation rather than changing a previously checked provider version.
    let f = fixture();
    let artifact = format!(
        "{}/objects/archive?input_hash=fedcba9876543210&lake_hash={LAKE}",
        f.base
    );
    let revision = format!("{}/lake/revisions/base/{REV}.jsonl", f.base);
    f.port.corrupt.store(true, Ordering::SeqCst);
    let (status, _, raw) = get(&f.router, &artifact).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["error"].is_object());
    f.port.corrupt.store(false, Ordering::SeqCst);
    f.port.revoke.store(true, Ordering::SeqCst);
    assert_eq!(get(&f.router, &artifact).await.0, StatusCode::NOT_FOUND);
    let (status, _, raw) = get(&f.router, &query).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["admissions"],
        serde_json::json!([])
    );
    assert_eq!(get(&f.router, &revision).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn nonpublic_or_overbudget_selection_never_reaches_provider() {
    let f = fixture();
    let service = f.state.registry_packages.as_ref().unwrap();
    for (scope, store, len, status) in [
        (
            Scope::Owner {
                owner_id: Uuid::new_v4(),
            },
            f.port.store.clone(),
            1,
            StatusCode::NOT_FOUND,
        ),
        (
            Scope::Public,
            StoreId::new("f".repeat(64)).unwrap(),
            1,
            StatusCode::NOT_FOUND,
        ),
        (
            Scope::Public,
            f.port.store.clone(),
            MAX_DOWNLOAD_BYTES + 1,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let selected = Version::new(
            store,
            AllocationKey::new(
                scope,
                Uuid::new_v4(),
                ArtifactDigest::new(SHA.into(), len).unwrap(),
            )
            .unwrap(),
            "exact".into(),
        )
        .unwrap();
        assert_eq!(service.read(&selected).await.unwrap_err().status, status);
    }
    assert_eq!(f.port.reads.load(Ordering::SeqCst), 0);
}

#[path = "cache_route_tests.rs"]
mod cache_routes;
