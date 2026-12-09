use super::*;
use crate::{
    canonical,
    db::package_admission::{
        AdmissionInput, CurrentSourcePolicy, PackageObserver, PendingCaptureInput,
        PendingCaptureState, PendingObject, PendingPackageIndex, PublicArtifact,
        PublicPackageIndex, PublicSourceEntitlement, RedistributionLicense,
    },
    package::{
        artifacts::{ArtifactDigest, StoreId},
        *,
    },
    sha256_hex,
};
use std::{collections::BTreeMap, time::Duration};

struct PackageFixture {
    version: PackageVersion,
    tree: SourceTree,
    toolchain: ToolchainManifest,
    profile: RegistryBuildProfile,
    coverage_inputs: Vec<Vec<u8>>,
    raw_map: Vec<u8>,
    transport: LakeTransport,
    views: BTreeMap<String, Vec<u8>>,
    coverage: Vec<u8>,
    proof: ProjectFixture,
    store: StoreId,
    review: String,
}
fn hash(b: &[u8]) -> String {
    sha256_hex(b)
}
fn artifact(path: &str, raw: &[u8], role: ArtifactRole) -> Artifact {
    Artifact {
        path: path.into(),
        mode: 0o644,
        size: raw.len() as u64,
        sha256: hash(raw),
        lake_hash: (role != ArtifactRole::Source).then(|| "1234567890abcdef".into()),
        role,
    }
}
impl PackageFixture {
    async fn new(pool: &PgPool) -> anyhow::Result<Self> {
        Self::with_options(pool, true, true).await
    }
    async fn with_registry_build(pool: &PgPool, registry_build: bool) -> anyhow::Result<Self> {
        Self::with_options(pool, registry_build, true).await
    }
    async fn with_options(
        pool: &PgPool,
        registry_build: bool,
        signed: bool,
    ) -> anyhow::Result<Self> {
        Self::with_profile(pool, registry_build, signed, &"a".repeat(64)).await
    }
    async fn with_profile(
        pool: &PgPool,
        registry_build: bool,
        signed: bool,
        image_digest: &str,
    ) -> anyhow::Result<Self> {
        Self::with_label(
            pool,
            registry_build,
            signed,
            image_digest,
            "registry-base",
            &"6".repeat(64),
        )
        .await
    }
    async fn with_label(
        pool: &PgPool,
        registry_build: bool,
        signed: bool,
        image_digest: &str,
        label: &str,
        review: &str,
    ) -> anyhow::Result<Self> {
        let source = b"theorem t : True := True.intro\n";
        let lock = b"{\"lock\":\"fixture\"}";
        let tree = SourceTree::new(vec![
            SourceTreeEntry::Directory {
                path: "Base".into(),
                mode: 0o755,
            },
            SourceTreeEntry::File {
                path: "Base/Core.lean".into(),
                mode: 0o644,
                bytes: source.len() as u64,
                sha256: hash(source),
            },
            SourceTreeEntry::File {
                path: "lake-manifest.json".into(),
                mode: 0o644,
                bytes: lock.len() as u64,
                sha256: hash(lock),
            },
        ])?;
        let views = BTreeMap::from([("Base.Core".into(), b"{\"fixture_view\":true}".to_vec())]);
        let platform = Platform {
            os: "linux".into(),
            architecture: "amd64".into(),
            variant: String::new(),
        };
        let toolchain = ToolchainManifest::new(
            "leanprover/lean4:v4.33.1".into(),
            platform.clone(),
            "2".repeat(64),
            "3".repeat(64),
            "4".repeat(64),
            vec![ToolchainModuleParts {
                module: "Init".into(),
                parts: vec![ImportPart {
                    kind: PartKind::Olean,
                    sha256: hash(b"fixture init"),
                }],
            }],
        )?;
        let profile = RegistryBuildProfile::new(toolchain.release(), image_digest)?;
        let build = BuildInputs {
            schema: PACKAGE_BUILD_SCHEMA.into(),
            package: if label == "registry-base" {
                "base"
            } else {
                label
            }
            .into(),
            repository: format!("github.com/example/{label}"),
            commit: "a".repeat(40),
            subdirectory: String::new(),
            source_tree_sha256: tree.digest()?,
            toolchain_manifest_sha256: toolchain.digest()?,
            platform,
            build_profile_sha256: profile.digest()?,
            dependency_edges: vec![],
            declared_inputs: vec![],
        };
        let part = artifact(
            ".lake/build/lib/lean/Base/Core.olean",
            b"ordinary",
            ArtifactRole::Module,
        );
        let identity = ModuleIdentity {
            schema: MODULE_KEY_SCHEMA.into(),
            module: "Base.Core".into(),
            source_sha256: hash(source),
            toolchain_manifest_sha256: build.toolchain_manifest_sha256.clone(),
            closure_sha256: hash(&views["Base.Core"]),
        };
        let version = PackageVersion {
            schema: PACKAGE_VERSION_SCHEMA.into(),
            build_key: build.key()?,
            build,
            mount_layout: Layout {
                version: REGISTRY_LAYOUT_V1.into(),
                module_roots: vec!["Base".into()],
            },
            files: vec![
                artifact(".lake/build/ir/Base/Core.c", b"C", ArtifactRole::Lake),
                artifact(
                    ".lake/build/lib/lean/Base/Core.ilean",
                    b"editor",
                    ArtifactRole::Lake,
                ),
                part.clone(),
                artifact(
                    ".lake/build/lib/lean/Base/Core.trace",
                    b"producer trace",
                    ArtifactRole::Lake,
                ),
                artifact("Base/Core.lean", source, ArtifactRole::Source),
                artifact("lake-manifest.json", lock, ArtifactRole::Source),
            ],
            modules: vec![ModuleRecord {
                key: identity.key()?,
                identity,
                parts: vec![ModulePart {
                    kind: PartKind::Olean,
                    path: part.path,
                    sha256: part.sha256,
                }],
                imports: vec![],
            }],
        };
        let digest = version.digest()?;
        let raw_map =
            b"\"2026-03-17\"\n[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n".to_vec();
        let mapping = LakeMapping::parse(&raw_map)?;
        let transport = LakeTransport::new(
            &digest,
            &mapping,
            vec![LakeArchive {
                input_hash: "801e5b1d352b3449".into(),
                lake_hash: "f3895c3972c02ecd".into(),
                sha256: hash(b"archive"),
                bytes: 7,
            }],
        )?;
        let transport_sha = transport.digest(&digest, &mapping)?;
        let archive_readback = ArchiveReadback {
            schema: ARCHIVE_READBACK_SCHEMA.into(),
            records: vec![ArchiveReadbackRecord {
                module: "Base.Core".into(),
                input_hash: transport.archives[0].input_hash.clone(),
                lake_hash: transport.archives[0].lake_hash.clone(),
                archive_sha256: transport.archives[0].sha256.clone(),
                archive_bytes: transport.archives[0].bytes,
                files: version.files.iter().filter(|f| f.role != ArtifactRole::Source && !f.path.ends_with(".trace")).map(|f| RestoredFile {
                    path: f.path.clone(), sha256: f.sha256.clone(), bytes: f.size,
                }).collect(),
                trace_json: serde_json::json!({"schemaVersion":"2025-09-10","depHash":transport.archives[0].input_hash,"outputs":{"m":false,"o":["1234567890abcdef.olean"],"i":"1234567890abcdef.ilean","c":"1234567890abcdef.c"}}).to_string(),
            }],
        };
        archive_readback.validate(&version, &transport)?;
        let mut coverage = Vec::new();
        let coverage_inputs: Vec<Vec<u8>> = [
            b"synthetic root".as_slice(),
            b"lean standalone",
            b"lean fresh",
            b"lean4lean standalone",
            b"lean4lean fresh",
        ]
        .map(|b| b.to_vec())
        .to_vec();
        let proof=project_fixture_for_candidate(pool,label,&Uuid::new_v4().to_string(),None,Some(toolchain.release()),|att| {
            let image=format!("ghcr.io/stubbi/qed-verify@sha256:{image_digest}");
            att.environment.images.insert("verify".into(),image.clone());
            att.environment.lean_githash="819816b2e0a3bf405af45ae5c7af2491d8f5bee6".into();att.environment.kernel_profile="v4.33-fresh+v4.36-advisory".into();
            let Subject::Project(subject)=&mut att.subject else { panic!() };subject.manifest_sha256=hash(lock);
            att.steps[0].outputs.insert("manifest_sha256".into(),serde_json::json!(hash(lock)));
            let strict = serde_json::json!({"attempts":[{"job_elapsed_ms":1,"job_exit_code":0,"job_signal":null,"job_timed_out":false,"pod_timing":{"strict_dependency_readback":{
                "schema":StrictDependencyReadback::SCHEMA,
                "submitted_job_spec_sha256":"1".repeat(64),"admitted_job_spec_sha256":"1".repeat(64),"final_job_spec_sha256":"1".repeat(64),
                "pod_spec_sha256":"2".repeat(64),"pod_labels_sha256":"2".repeat(64),"job_uid_sha256":"3".repeat(64),"pod_uid_sha256":"4".repeat(64),
                "terminal_status_sha256":"5".repeat(64),"image":image,"image_id":image,"exit_code":0,"signal":null
            }}}]});
            let mut build_step=att.steps[1].clone(); build_step.idx=1; build_step.kind=StepKind::Build;build_step.name=if registry_build{"build:registry-project"}else{"build:project"}.into();build_step.counts=true;build_step.verdict=StepVerdict::Ok;build_step.image=image.clone();build_step.sandbox="job:gvisor-qed".into();
            build_step.outputs=BTreeMap::from([("registry_build_key".into(),serde_json::json!(version.build_key)),("registry_source_tree_sha256".into(),serde_json::json!(version.build.source_tree_sha256)),("registry_source_lock_sha256".into(),serde_json::json!(hash(lock))),("registry_closure_sha256".into(),serde_json::json!("4".repeat(64))),("registry_override_sha256".into(),serde_json::Value::Null)]);
            build_step.outputs.insert("kubernetes_timing".into(),strict.clone());
            att.steps.truncate(1);att.steps.push(build_step);
            let mut check=att.steps[1].clone();check.idx=2;check.name="check:modules".into();check.kind=StepKind::Analyze;check.outputs=BTreeMap::from([("root_imports".into(),serde_json::json!(["Base.Core"])),("root_olean_sha256".into(),serde_json::json!(hash(&coverage_inputs[0]))),("root_olean_bytes".into(),serde_json::json!(coverage_inputs[0].len()))]);check.outputs.insert("kubernetes_timing".into(),strict.clone());att.steps.push(check);
            let mut export=att.steps[2].clone();export.idx=3;export.name="export:project".into();export.kind=StepKind::Export;export.counts=true;att.steps.push(export);
            let mut analyze=att.steps[2].clone();analyze.idx=4;analyze.name="analyze".into();analyze.sandbox="trusted".into();analyze.outputs=BTreeMap::from([("project_export_sha256".into(),serde_json::json!("7".repeat(64)))]);att.steps.push(analyze);
            att.claim.kernels.clear();
            for (kernel, fresh) in [("lean-4.33.1",true),("lean4lean-4.33.1",true),("lean-default-4.36",false),("lean-paranoid-4.36",false),("nanoda-4.36",false),("con-leche-4.36",false),("con-ron-4.36",false)] {
                let mut s=att.steps[2].clone();s.idx=att.steps.len() as u32;s.name=format!("kernel:{kernel}");s.kind=StepKind::Kernel;s.counts=fresh;
                s.outputs=BTreeMap::from([("kubernetes_timing".into(),strict.clone()),("input".into(),serde_json::json!(if fresh {"fresh"} else {"export"})),("binary_sha256".into(),serde_json::json!("8".repeat(64)))]);
                if fresh { s.command=vec![kernel.into(),"--fresh".into(),"QedRoot".into()]; }
                else { s.outputs.insert("export_sha256".into(),serde_json::json!("7".repeat(64))); }
                att.claim.kernels.insert(s.name.clone(),StepVerdict::Ok);att.steps.push(s);
            }
            let mut entries=Vec::new();
            for (n,(observer,label)) in [("lean","lean"),("lean4_lean","lean4lean")].into_iter().enumerate(){
                let mut observe=att.steps[2].clone();let observe_idx=att.steps.len() as u32;observe.idx=observe_idx;observe.name=format!("observe:registry-package:{label}");observe.counts=false;observe.outputs=BTreeMap::from([("modules".into(),serde_json::json!(["Base.Core"])),("binary_sha256".into(),serde_json::json!("8".repeat(64)))]);observe.outputs.insert("kubernetes_timing".into(),strict.clone());att.steps.push(observe);
                for (index,target) in ["Base.Core","QedRoot"].into_iter().enumerate(){let bytes=&coverage_inputs[1+n*2+index];entries.push(serde_json::json!({"target":target,"mode":if index==0{"module"}else{"fresh"},"observer":observer,"step":observe_idx,"file":{"path":format!("registry-capture/evidence/{label}-{index}.json"),"sha256":hash(bytes),"bytes":bytes.len()}}));}
            }
            let mut stock=att.steps[2].clone();stock.idx=att.steps.len() as u32;stock.name="measure:registry-lake-file-hashes".into();stock.counts=false;stock.outputs=BTreeMap::from([("kubernetes_timing".into(),strict.clone())]);att.steps.push(stock);
            let mut restore=att.steps[2].clone();restore.idx=att.steps.len() as u32;restore.name="measure:registry-lake-archive-readback".into();restore.counts=false;restore.outputs=BTreeMap::from([("kubernetes_timing".into(),strict.clone()),("archive_readback_sha256".into(),serde_json::json!(archive_readback.digest().unwrap())),("binary_sha256".into(),serde_json::json!("9".repeat(64)))]);att.steps.push(restore);
            let prefix:Vec<_>=att.steps.iter().map(|s|canonical::sha256_of_serializable(s).unwrap()).collect();
            coverage=canonical::to_vec_of(&serde_json::json!({"schema":"qed.registry-package-coverage/v2","package_manifest_sha256":digest,"lake_transport_sha256":transport_sha,"build_key":version.build_key,"source_lock_sha256":hash(lock),"toolchain_manifest_sha256":version.build.toolchain_manifest_sha256,"build_profile_sha256":version.build.build_profile_sha256,"run_id":att.run.run_id,"image":att.environment.images.get("verify").cloned().unwrap_or_default(),"preceding_step_sha256":prefix,"root_olean_sha256":hash(&coverage_inputs[0]),"root_olean_bytes":coverage_inputs[0].len(),"views":entries,"archive_readback":archive_readback,"axioms":{"export_sha256":"7".repeat(64),"modules":[{"module":"Base.Core","declarations":[]}]}})).unwrap();
            let mut capture=att.steps[1].clone();capture.idx=att.steps.len() as u32;capture.name="capture:registry-package".into();capture.kind=StepKind::Analyze;capture.counts=false;capture.sandbox="trusted".into();capture.outputs=BTreeMap::from([("package_manifest_sha256".into(),serde_json::json!(digest)),("coverage_sha256".into(),serde_json::json!(hash(&coverage))),("coverage_bytes".into(),serde_json::json!(coverage.len())),("lake_transport_sha256".into(),serde_json::json!(transport_sha))]);att.steps.push(capture);
            let mut seal=att.steps[att.steps.len()-1].clone();seal.idx=att.steps.len() as u32;seal.name="seal".into();seal.kind=StepKind::Seal;seal.counts=true;seal.outputs=BTreeMap::new();att.steps.push(seal);
        }).await?;
        if signed {
            let (signer, _) = signer(1);
            insert_head(
                pool,
                &signer.sign_head(proof.entry.seq, &proof.entry.entry_sha256),
            )
            .await?;
        }
        Ok(Self {
            version,
            tree,
            toolchain,
            profile,
            coverage_inputs,
            raw_map,
            transport,
            views,
            coverage,
            proof,
            store: StoreId::new("d".repeat(64))?,
            review: review.into(),
        })
    }
    fn entitlement(&self) -> PublicSourceEntitlement<'_> {
        PublicSourceEntitlement {
            repository: &self.version.build.repository,
            commit: &self.version.build.commit,
            subdirectory: &self.version.build.subdirectory,
            source_tree_sha256: &self.version.build.source_tree_sha256,
            license: RedistributionLicense::Mit,
            policy_sha256: "5555555555555555555555555555555555555555555555555555555555555555",
            review_evidence_sha256: &self.review,
        }
    }
    fn input<'a>(&'a self, evidence: &'a PublicProjectLogEvidence) -> AdmissionInput<'a> {
        AdmissionInput {
            evidence,
            version: &self.version,
            source_tree: &self.tree,
            toolchain_manifest: &self.toolchain,
            build_profile: &self.profile,
            transport: &self.transport,
            raw_mapping: &self.raw_map,
            coverage: &self.coverage,
            module_views: &self.views,
            entitlement: self.entitlement(),
        }
    }
    fn policy(&self) -> CurrentSourcePolicy {
        CurrentSourcePolicy::new(
            self.entitlement().policy_sha256.into(),
            vec![self.entitlement().review_evidence_sha256.into()],
        )
        .unwrap()
    }
    fn pending_input(&self) -> PendingCaptureInput<'_> {
        PendingCaptureInput {
            verification_id: self.proof.verification,
            attestation: &self.proof.attestation,
            version: &self.version,
            source_tree: &self.tree,
            toolchain_manifest: &self.toolchain,
            build_profile: &self.profile,
            transport: &self.transport,
            raw_mapping: &self.raw_map,
            coverage: &self.coverage,
            module_views: &self.views,
            entitlement: self.entitlement(),
        }
    }
    fn digests(&self) -> anyhow::Result<Vec<ArtifactDigest>> {
        let raw_version = self.version.canonical_bytes()?;
        let raw_tree = self.tree.canonical_bytes()?;
        let raw_transport = self
            .transport
            .canonical_bytes(&self.version.digest()?, &LakeMapping::parse(&self.raw_map)?)?;
        let mut out = vec![
            raw_version,
            raw_tree,
            raw_transport,
            self.raw_map.clone(),
            self.coverage.clone(),
            b"archive".to_vec(),
        ];
        out.extend(self.views.values().cloned());
        out.extend(self.coverage_inputs.iter().cloned());
        out.push(self.toolchain.canonical_bytes()?);
        out.push(self.profile.canonical_bytes()?);
        let mut d = out
            .iter()
            .map(|raw| ArtifactDigest::new(hash(raw), raw.len() as u64))
            .collect::<Result<Vec<_>, _>>()?;
        for f in &self.version.files {
            d.push(ArtifactDigest::new(f.sha256.clone(), f.size)?);
        }
        Ok(d)
    }
    async fn select_all(&self, pool: &PgPool, skip: Option<&str>) -> anyhow::Result<()> {
        use crate::db::package_artifacts::PgAllocationRecords;
        let db = PgAllocationRecords::new(pool.clone(), Scope::Public, self.store.clone())?;
        let writer = db
            .acquire_writer(Uuid::new_v4(), Duration::from_secs(60))
            .await?;
        for artifact in self.digests()? {
            if skip == Some(artifact.sha256()) {
                continue;
            }
            let generation = Uuid::new_v4();
            let object_key = format!("allocations/{generation}/{}", artifact.sha256());
            sqlx::query("insert into registry_artifact_allocations(generation,scope_id,store_id,sha256,bytes,object_key,writer_run,writer_fence) values($1,$2,$3,$4,$5,$6,$7,$8)").bind(generation).bind(Uuid::nil()).bind(self.store.digest()).bind(artifact.sha256()).bind(artifact.bytes() as i64).bind(object_key).bind(writer.run_id()).bind(writer.fence() as i64).execute(pool).await?;
            sqlx::query("insert into registry_artifact_receipts(generation,version_id,writer_fence) values($1,'fixture-version',$2)").bind(generation).bind(writer.fence() as i64).execute(pool).await?;
            sqlx::query("insert into registry_artifact_byte_checks(generation,version_id,sha256,bytes,writer_fence) values($1,'fixture-version',$2,$3,$4)").bind(generation).bind(artifact.sha256()).bind(artifact.bytes() as i64).bind(writer.fence() as i64).execute(pool).await?;
            sqlx::query("insert into registry_artifact_selections(scope_id,sha256,bytes,store_id,generation,version_id) values($1,$2,$3,$4,$5,'fixture-version') on conflict do nothing").bind(Uuid::nil()).bind(artifact.sha256()).bind(artifact.bytes() as i64).bind(self.store.digest()).bind(generation).execute(pool).await?;
        }
        Ok(())
    }
}
#[tokio::test]
async fn exact_public_package_admission_and_delivery() -> anyhow::Result<()> {
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::new(&admin).await?;
    let (_, key) = signer(1);
    let evidence = read_project(&admin, &f.proof, &key).await?.unwrap();
    f.select_all(&admin, None).await?;
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let index = PublicPackageIndex::new(worker, f.store.clone(), f.policy())?;
    let admission = index.admit(f.input(&evidence)).await?;
    let version = f.version.digest()?;
    let transport = f
        .transport
        .digest(&version, &LakeMapping::parse(&f.raw_map)?)?;
    assert_eq!(admission.manifest_sha256, version);
    assert_eq!(admission.transport_sha256, transport);
    assert_eq!(index.admit(f.input(&evidence)).await?, admission);
    let selected = index
        .resolve(
            &version,
            &transport,
            PublicArtifact::File(".lake/build/lib/lean/Base/Core.olean"),
        )
        .await?
        .unwrap();
    assert_eq!(selected.key().artifact().sha256(), hash(b"ordinary"));
    assert!(
        index
            .resolve(
                &version,
                &transport,
                PublicArtifact::Archive {
                    input_hash: "801e5b1d352b3449",
                    lake_hash: "f3895c3972c02ecd"
                }
            )
            .await?
            .is_some()
    );
    assert!(
        index
            .resolve(
                &version,
                &transport,
                PublicArtifact::Archive {
                    input_hash: "801e5b1d352b3449",
                    lake_hash: "aaaaaaaaaaaaaaaa"
                }
            )
            .await?
            .is_none()
    );
    assert!(
        index
            .resolve(
                &version,
                &transport,
                PublicArtifact::ModuleView("Base.Core")
            )
            .await?
            .is_some()
    );
    assert!(
        index
            .resolve(&version, &"9".repeat(64), PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    assert!(
        index
            .contains_exact(&f.version.build_key, &version, &transport)
            .await?
    );
    assert!(
        index
            .resolve(&version, &transport, PublicArtifact::ToolchainManifest)
            .await?
            .is_some()
    );
    assert!(
        index
            .resolve(&version, &transport, PublicArtifact::BuildProfile)
            .await?
            .is_some()
    );
    assert!(
        index
            .resolve(&version, &transport, PublicArtifact::SourceTree)
            .await?
            .is_some()
    );
    let root = index
        .resolve(
            &version,
            &transport,
            PublicArtifact::SyntheticRoot {
                verification_id: admission.verification_id,
                attestation_sha256: &admission.attestation_sha256,
            },
        )
        .await?
        .unwrap();
    assert_eq!(root.key().artifact().sha256(), hash(&f.coverage_inputs[0]));
    let observed = index
        .resolve(
            &version,
            &transport,
            PublicArtifact::CoverageView {
                verification_id: admission.verification_id,
                attestation_sha256: &admission.attestation_sha256,
                observer: PackageObserver::Lean4Lean,
                target: "Base.Core",
            },
        )
        .await?
        .unwrap();
    assert_eq!(
        observed.key().artifact().sha256(),
        hash(&f.coverage_inputs[3])
    );
    let stale = PublicPackageIndex::new(
        admin.clone(),
        f.store.clone(),
        CurrentSourcePolicy::new("9".repeat(64), vec![])?,
    )?;
    assert!(
        !stale
            .contains_exact(&f.version.build_key, &version, &transport)
            .await?
    );
    assert!(
        stale
            .resolve(&version, &transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let late=sqlx::query("insert into registry_package_files(scope_id,manifest_sha256,path,sha256,bytes) values($1,$2,'unlisted.lean',$3,$4)").bind(Uuid::nil()).bind(&version).bind(hash(b"ordinary")).bind(8i64).execute(&worker).await;
    assert!(
        late.is_err(),
        "admitted manifest index must refuse late links"
    );
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
    assert!(
        sqlx::query("select * from registry_package_files")
            .execute(&web)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("update registry_package_admissions set spdx_id='BSD-2-Clause'")
            .execute(&worker)
            .await
            .is_err()
    );
    sqlx::query("update projects set visibility='private' where id=$1")
        .bind(f.proof.project)
        .execute(&admin)
        .await?;
    assert!(
        index
            .resolve(&version, &transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    assert!(index.admit(f.input(&evidence)).await.is_err());
    Ok(())
}
#[tokio::test]
async fn missing_selection_or_inexact_policy_never_admits() -> anyhow::Result<()> {
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::new(&admin).await?;
    let (_, key) = signer(1);
    let evidence = read_project(&admin, &f.proof, &key).await?.unwrap();
    f.select_all(&admin, Some(&hash(b"archive"))).await?;
    let index = PublicPackageIndex::new(admin.clone(), f.store.clone(), f.policy())?;
    assert!(index.admit(f.input(&evidence)).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from registry_package_admissions")
            .fetch_one(&admin)
            .await?,
        0
    );
    f.select_all(&admin, None).await?;
    let mut input = f.input(&evidence);
    input.entitlement.commit = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert!(index.admit(input).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from registry_package_admissions")
            .fetch_one(&admin)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn missing_raw_view_root_or_descriptor_refuses_public_admission() -> anyhow::Result<()> {
    for which in 0..3 {
        let Some(admin) = testdb::pool().await else {
            return Ok(());
        };
        let f = PackageFixture::new(&admin).await?;
        let (_, key) = signer(1);
        let evidence = read_project(&admin, &f.proof, &key).await?.unwrap();
        let omit = match which {
            0 => hash(&f.coverage_inputs[4]),
            1 => hash(&f.coverage_inputs[0]),
            _ => f.toolchain.digest()?,
        };
        f.select_all(&admin, Some(&omit)).await?;
        let index = PublicPackageIndex::new(admin.clone(), f.store.clone(), f.policy())?;
        assert!(index.admit(f.input(&evidence)).await.is_err());
        let version = f.version.digest()?;
        let transport = f
            .transport
            .digest(&version, &LakeMapping::parse(&f.raw_map)?)?;
        assert!(
            index
                .resolve(&version, &transport, PublicArtifact::Manifest)
                .await?
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_build_does_not_entitle_registry_capture_admission() -> anyhow::Result<()> {
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::with_registry_build(&admin, false).await?;
    let (_, key) = signer(1);
    let evidence = read_project(&admin, &f.proof, &key).await?.unwrap();
    f.select_all(&admin, None).await?;
    let index = PublicPackageIndex::new(admin.clone(), f.store.clone(), f.policy())?;
    assert!(index.admit(f.input(&evidence)).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from registry_package_admissions")
            .fetch_one(&admin)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn pending_capture_waits_for_exact_signed_admission_and_never_delivers() -> anyhow::Result<()>
{
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::with_options(&admin, true, false).await?;
    f.select_all(&admin, None).await?;
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let policy = f.policy();
    let pending = PendingPackageIndex::new(worker.clone(), f.store.clone(), policy.clone())?;
    let public = PublicPackageIndex::new(worker, f.store.clone(), policy)?;
    let key = pending.record(f.pending_input()).await?;
    assert_eq!(pending.record(f.pending_input()).await?, key);
    let waiting = pending.fetch(&key).await?.unwrap();
    assert_eq!(waiting.state, PendingCaptureState::AwaitingSignedHead);
    assert!(waiting.objects().is_none());
    assert!(pending.ready(10).await?.is_empty());
    let manifest = f.version.digest()?;
    let transport = f
        .transport
        .digest(&manifest, &LakeMapping::parse(&f.raw_map)?)?;
    assert!(
        public
            .resolve(&manifest, &transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    let (signer, verify) = signer(1);
    insert_head(
        &admin,
        &signer.sign_head(f.proof.entry.seq, &f.proof.entry.entry_sha256),
    )
    .await?;
    assert_eq!(
        pending.ready(10).await?.as_slice(),
        std::slice::from_ref(&key)
    );
    assert_eq!(
        pending.ready_after(10, None).await?.as_slice(),
        std::slice::from_ref(&key)
    );
    assert!(pending.ready_after(10, Some(&key)).await?.is_empty());
    assert!(pending.ready(129).await.is_err());
    let wrong = crate::db::package_admission::PendingCaptureKey {
        verification_id: key.verification_id,
        attestation_sha256: "9".repeat(64),
    };
    assert!(pending.fetch(&wrong).await?.is_none());
    assert!(pending.ready_after(10, Some(&wrong)).await.is_err());
    let ready = pending.fetch(&key).await?.unwrap();
    assert_eq!(ready.state, PendingCaptureState::ReadyForSignedCheck);
    assert_eq!(
        ready
            .artifact(&PendingObject::Manifest)
            .unwrap()
            .key()
            .artifact()
            .sha256(),
        manifest
    );
    assert_eq!(
        ready
            .artifact(&PendingObject::ModuleView("Base.Core".into()))
            .unwrap()
            .key()
            .artifact()
            .sha256(),
        hash(&f.views["Base.Core"])
    );
    assert_eq!(
        ready.entitlement().unwrap().policy_sha256,
        f.entitlement().policy_sha256
    );
    assert!(
        public
            .resolve(&manifest, &transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    let evidence = read_project(&admin, &f.proof, &verify).await?.unwrap();
    public.admit(f.input(&evidence)).await?;
    let admitted = pending.fetch(&key).await?.unwrap();
    assert_eq!(admitted.state, PendingCaptureState::Admitted);
    assert!(admitted.objects().is_none());
    assert!(pending.ready(10).await?.is_empty());
    assert!(
        public
            .resolve(&manifest, &transport, PublicArtifact::Manifest)
            .await?
            .is_some()
    );

    let expected_policy = f.entitlement().policy_sha256;
    let extended_policy = CurrentSourcePolicy::new(
        expected_policy.into(),
        vec![
            "7".repeat(64),
            f.entitlement().review_evidence_sha256.into(),
        ],
    )?;
    let extended =
        PublicPackageIndex::new(admin.clone(), f.store.clone(), extended_policy.clone())?;
    let extended_pending =
        PendingPackageIndex::new(admin.clone(), f.store.clone(), extended_policy)?;
    assert_eq!(
        extended_pending.fetch(&key).await?.unwrap().state,
        PendingCaptureState::Admitted
    );
    assert!(
        extended
            .resolve(&manifest, &transport, PublicArtifact::Manifest)
            .await?
            .is_some()
    );
    let removed_policy = CurrentSourcePolicy::new(expected_policy.into(), vec!["7".repeat(64)])?;
    let removed = PublicPackageIndex::new(admin.clone(), f.store.clone(), removed_policy.clone())?;
    let removed_pending = PendingPackageIndex::new(admin.clone(), f.store.clone(), removed_policy)?;
    assert_eq!(
        removed_pending.fetch(&key).await?.unwrap().state,
        PendingCaptureState::PolicyChanged
    );
    assert!(removed_pending.ready(10).await?.is_empty());
    assert!(
        removed
            .resolve(&manifest, &transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    assert!(removed_pending.record(f.pending_input()).await.is_err());
    assert!(removed.admit(f.input(&evidence)).await.is_err());
    let stale = PendingPackageIndex::new(
        admin.clone(),
        f.store.clone(),
        CurrentSourcePolicy::new("9".repeat(64), vec![])?,
    )?;
    assert_eq!(
        stale.fetch(&key).await?.unwrap().state,
        PendingCaptureState::PolicyChanged
    );
    assert!(stale.ready(10).await?.is_empty());
    sqlx::query("update projects set visibility='private' where id=$1")
        .bind(f.proof.project)
        .execute(&admin)
        .await?;
    assert_eq!(
        pending.fetch(&key).await?.unwrap().state,
        PendingCaptureState::Ineligible
    );
    Ok(())
}

#[tokio::test]
async fn pending_missing_selection_or_late_link_is_refused() -> anyhow::Result<()> {
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::with_options(&admin, true, false).await?;
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let pending = PendingPackageIndex::new(worker.clone(), f.store.clone(), f.policy())?;
    f.select_all(&admin, Some(&hash(&f.coverage_inputs[4])))
        .await?;
    assert!(pending.record(f.pending_input()).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from registry_package_pending")
            .fetch_one(&admin)
            .await?,
        0
    );
    f.select_all(&admin, None).await?;
    let key = pending.record(f.pending_input()).await?;
    assert!(sqlx::query("insert into registry_package_pending_objects(scope_id,verification_id,attestation_sha256,kind,slot,qualifier,sha256,bytes) values($1,$2,$3,'file','late.lean','',$4,$5)").bind(Uuid::nil()).bind(key.verification_id).bind(&key.attestation_sha256).bind(hash(b"ordinary")).bind(8_i64).execute(&worker).await.is_err());
    assert!(
        sqlx::query("update registry_package_pending set source_policy_sha256=$1")
            .bind("9".repeat(64))
            .execute(&worker)
            .await
            .is_err()
    );
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
    assert!(
        sqlx::query("select * from registry_package_pending_objects")
            .execute(&web)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn discover_exact_source_and_archive_requires_current_signed_admission() -> anyhow::Result<()>
{
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::new(&admin).await?;
    f.select_all(&admin, None).await?;
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let index = PublicPackageIndex::new(worker, f.store.clone(), f.policy())?;
    let query = &f.version.build;
    let manifest = f.version.digest()?;
    let transport = f
        .transport
        .digest(&manifest, &LakeMapping::parse(&f.raw_map)?)?;
    let lake_hash = "f3895c3972c02ecd";
    assert!(
        index
            .discover_source(
                &query.repository,
                &query.commit,
                "",
                &query.toolchain_manifest_sha256,
                10
            )
            .await?
            .admissions
            .is_empty()
    );
    assert!(
        index
            .find_archive(&manifest, &transport, lake_hash)
            .await?
            .is_none()
    );
    let (_, verify) = signer(1);
    let evidence = read_project(&admin, &f.proof, &verify).await?.unwrap();
    let first = index.admit(f.input(&evidence)).await?;
    let found = index
        .discover_source(
            &query.repository,
            &query.commit,
            "",
            &query.toolchain_manifest_sha256,
            10,
        )
        .await?;
    assert_eq!(found.admissions.as_slice(), std::slice::from_ref(&first));
    assert!(!found.has_more && !found.is_ambiguous());
    for (repository, commit, subdirectory, toolchain) in [
        (
            "github.com/example/not-base".to_string(),
            query.commit.clone(),
            "",
            query.toolchain_manifest_sha256.clone(),
        ),
        (
            query.repository.clone(),
            "b".repeat(40),
            "",
            query.toolchain_manifest_sha256.clone(),
        ),
        (
            query.repository.clone(),
            query.commit.clone(),
            "Subproject",
            query.toolchain_manifest_sha256.clone(),
        ),
        (
            query.repository.clone(),
            query.commit.clone(),
            "",
            "c".repeat(64),
        ),
    ] {
        assert!(
            index
                .discover_source(&repository, &commit, subdirectory, &toolchain, 10)
                .await?
                .admissions
                .is_empty()
        );
    }
    assert!(
        index
            .discover_source(
                &query.repository,
                &query.commit[..12],
                "",
                &query.toolchain_manifest_sha256,
                10
            )
            .await
            .is_err()
    );
    assert!(
        index
            .discover_source(
                "https://github.com/example/registry-base",
                &query.commit,
                "",
                &query.toolchain_manifest_sha256,
                10
            )
            .await
            .is_err()
    );
    assert!(
        index
            .discover_source(
                &query.repository,
                &query.commit,
                "",
                &query.toolchain_manifest_sha256,
                65
            )
            .await
            .is_err()
    );
    let archive = index
        .find_archive(&manifest, &transport, lake_hash)
        .await?
        .unwrap();
    assert_eq!(archive.input_hash, "801e5b1d352b3449");
    assert_eq!(archive.lake_hash, lake_hash);
    assert_eq!(archive.artifact.key().artifact().sha256(), hash(b"archive"));
    assert!(
        index
            .find_archive(&manifest, &"9".repeat(64), lake_hash)
            .await?
            .is_none()
    );
    assert!(
        index
            .find_archive(&"9".repeat(64), &transport, lake_hash)
            .await?
            .is_none()
    );
    assert!(
        index
            .find_archive(&manifest, &transport, "0000000000000000")
            .await?
            .is_none()
    );
    let other = PackageFixture::new(&admin).await?;
    other.select_all(&admin, None).await?;
    let other_evidence = read_project(&admin, &other.proof, &verify).await?.unwrap();
    let second = index.admit(other.input(&other_evidence)).await?;
    assert_ne!(second.verification_id, first.verification_id);
    let full = index
        .discover_source(
            &query.repository,
            &query.commit,
            "",
            &query.toolchain_manifest_sha256,
            10,
        )
        .await?;
    let mut expected = vec![first, second];
    expected.sort_by_key(|a| a.verification_id);
    assert_eq!(full.admissions, expected);
    assert!(full.is_ambiguous() && !full.has_more);
    let limited = index
        .discover_source(
            &query.repository,
            &query.commit,
            "",
            &query.toolchain_manifest_sha256,
            1,
        )
        .await?;
    assert_eq!(limited.admissions, expected[..1]);
    assert!(limited.is_ambiguous() && limited.has_more);
    let removed = PublicPackageIndex::new(
        admin.clone(),
        f.store.clone(),
        CurrentSourcePolicy::new(f.entitlement().policy_sha256.into(), vec![])?,
    )?;
    assert!(
        removed
            .discover_source(
                &query.repository,
                &query.commit,
                "",
                &query.toolchain_manifest_sha256,
                10
            )
            .await?
            .admissions
            .is_empty()
    );
    assert!(
        removed
            .find_archive(&manifest, &transport, lake_hash)
            .await?
            .is_none()
    );
    sqlx::query("update projects set visibility='private' where id=$1")
        .bind(f.proof.project)
        .execute(&admin)
        .await?;
    assert!(
        index
            .discover_source(
                &query.repository,
                &query.commit,
                "",
                &query.toolchain_manifest_sha256,
                10
            )
            .await?
            .admissions
            .is_empty()
    );
    assert!(
        index
            .find_archive(&manifest, &transport, lake_hash)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn public_reader_role_requires_current_database_and_process_policy() -> anyhow::Result<()> {
    use crate::db::package_admission::{PublicPackageReader, reconcile_public_package_policy};
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::new(&admin).await?;
    f.select_all(&admin, None).await?;
    let (_, key) = signer(1);
    let evidence = read_project(&admin, &f.proof, &key).await?.unwrap();
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
    let signer_pool = crate::db::roles::as_role(&admin, "qed_signer_access").await;
    let writer = PublicPackageIndex::new(worker.clone(), f.store.clone(), f.policy())?;
    let admission = writer.admit(f.input(&evidence)).await?;
    let policy = crate::package::RegistryPolicy {
        store_sha256: f.store.digest().into(),
        policy_sha256: f.entitlement().policy_sha256.into(),
        review_digests: vec![f.entitlement().review_evidence_sha256.into()],
        log_key: key,
        sources: vec![],
    };
    let reader = PublicPackageReader::new(web.clone(), &policy)?;
    let manifest = &admission.manifest_sha256;
    let transport = &admission.transport_sha256;
    let build = &f.version.build;
    async fn find(
        reader: &PublicPackageReader,
        build: &BuildInputs,
    ) -> anyhow::Result<crate::db::package_admission::PublicPackageDiscovery> {
        reader
            .discover_source(
                &build.repository,
                &build.commit,
                "",
                &build.toolchain_manifest_sha256,
                10,
            )
            .await
    }
    assert!(
        reader
            .resolve(manifest, transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    assert!(find(&reader, build).await?.admissions.is_empty());
    assert!(
        reconcile_public_package_policy(&web, Some(&policy))
            .await
            .is_err()
    );
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    assert_eq!(
        find(&reader, build).await?.admissions.as_slice(),
        std::slice::from_ref(&admission)
    );
    assert!(
        reader
            .contains_exact(&admission.build_key, manifest, transport)
            .await?
    );
    assert_eq!(
        reader
            .resolve(manifest, transport, PublicArtifact::Mapping)
            .await?
            .unwrap()
            .key()
            .artifact()
            .sha256(),
        hash(&f.raw_map)
    );
    assert_eq!(
        reader
            .find_archive(manifest, transport, "f3895c3972c02ecd")
            .await?
            .unwrap()
            .artifact
            .key()
            .artifact()
            .sha256(),
        hash(b"archive")
    );
    assert!(
        reader
            .resolve(
                manifest,
                transport,
                PublicArtifact::Coverage {
                    verification_id: admission.verification_id,
                    attestation_sha256: &admission.attestation_sha256
                }
            )
            .await?
            .is_some()
    );
    assert!(
        sqlx::query("select * from registry_package_pending_objects")
            .execute(&web)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("select * from registry_package_versions")
            .execute(&web)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("select * from registry_artifact_selections")
            .execute(&web)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("select * from registry_package_active_policy")
            .execute(&web)
            .await
            .is_err()
    );
    let wrong_store = crate::package::RegistryPolicy {
        store_sha256: "8".repeat(64),
        ..policy.clone()
    };
    let wrong_store_reader = PublicPackageReader::new(web.clone(), &wrong_store)?;
    assert!(
        find(&wrong_store_reader, build)
            .await?
            .admissions
            .is_empty()
    );
    assert!(
        wrong_store_reader
            .resolve(manifest, transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    let (_, different_key) = signer(2);
    let wrong_key = crate::package::RegistryPolicy {
        log_key: different_key,
        ..policy.clone()
    };
    let wrong_key_reader = PublicPackageReader::new(web.clone(), &wrong_key)?;
    assert!(find(&wrong_key_reader, build).await?.admissions.is_empty());
    assert!(
        wrong_key_reader
            .find_archive(manifest, transport, "f3895c3972c02ecd")
            .await?
            .is_none()
    );
    let signer_reader = PublicPackageReader::new(signer_pool, &policy)?;
    assert!(find(&signer_reader, build).await.is_err());
    let removed = crate::package::RegistryPolicy {
        review_digests: vec![],
        ..policy.clone()
    };
    let stale_process = PublicPackageReader::new(web.clone(), &removed)?;
    assert!(find(&stale_process, build).await?.admissions.is_empty());
    reconcile_public_package_policy(&worker, Some(&removed)).await?;
    assert!(find(&reader, build).await?.admissions.is_empty());
    assert!(
        reader
            .resolve(manifest, transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    assert!(
        reader
            .find_archive(manifest, transport, "f3895c3972c02ecd")
            .await?
            .is_none()
    );
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    assert!(
        reader
            .contains_exact(&admission.build_key, manifest, transport)
            .await?
    );
    reconcile_public_package_policy(&worker, None).await?;
    assert!(
        !reader
            .contains_exact(&admission.build_key, manifest, transport)
            .await?
    );
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    sqlx::query("update projects set visibility='private' where id=$1")
        .bind(f.proof.project)
        .execute(&admin)
        .await?;
    assert!(find(&reader, build).await?.admissions.is_empty());
    assert!(
        reader
            .resolve(manifest, transport, PublicArtifact::Manifest)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn archive_readback_requires_exact_files_trace_and_actual_terminal_evidence()
-> anyhow::Result<()> {
    let Some(pool) = testdb::pool().await else {
        return Ok(());
    };
    let fixture = PackageFixture::new(&pool).await?;
    let coverage: serde_json::Value = serde_json::from_slice(&fixture.coverage)?;
    let measured: ArchiveReadback = serde_json::from_value(coverage["archive_readback"].clone())?;
    measured.validate(&fixture.version, &fixture.transport)?;
    let mut wrong = measured.clone();
    wrong.records[0].files[0].sha256 = "9".repeat(64);
    assert!(
        wrong
            .validate(&fixture.version, &fixture.transport)
            .is_err()
    );
    let mut wrong = measured.clone();
    wrong.records[0].files.pop();
    assert!(
        wrong
            .validate(&fixture.version, &fixture.transport)
            .is_err()
    );
    let mut wrong = measured.clone();
    wrong.records[0].trace_json = wrong.records[0]
        .trace_json
        .replace("801e5b1d352b3449", "0000000000000000");
    assert!(
        wrong
            .validate(&fixture.version, &fixture.transport)
            .is_err()
    );
    let mut wrong = measured.clone();
    wrong.records[0].archive_sha256 = "0".repeat(64);
    assert!(
        wrong
            .validate(&fixture.version, &fixture.transport)
            .is_err()
    );
    let mut step = fixture
        .proof
        .attestation
        .steps
        .iter()
        .find(|s| s.name == "measure:registry-lake-archive-readback")
        .unwrap()
        .clone();
    let image = step.image.clone();
    sealed_strict_execution(&step, &image)?;
    step.outputs.remove("kubernetes_timing");
    assert!(sealed_strict_execution(&step, &image).is_err());
    Ok(())
}

#[tokio::test]
async fn durable_pending_capture_recovers_interrupted_marker_without_rebuild() -> anyhow::Result<()>
{
    use crate::db::package_capture_retry::{self as retry, CaptureAttempt, RetryProfile};
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let f = PackageFixture::with_options(&admin, true, false).await?;
    sqlx::query("update projects set licence='MIT' where id=$1")
        .bind(f.proof.project)
        .execute(&admin)
        .await?;
    let rule = RegistrySourceRule {
        repository: f.version.build.repository.clone(),
        commit: f.version.build.commit.clone(),
        subdirectory: f.version.build.subdirectory.clone(),
        licence: "MIT".into(),
        licence_sha256: "b".repeat(64),
    };
    let policy = RegistryPolicy::from_values(&|name| match name {
        "QED_REGISTRY_STORE_SHA256" => Some(f.store.digest().into()),
        "QED_REGISTRY_PUBLIC_SOURCES" => Some(serde_json::to_string(&[&rule]).unwrap()),
        "QED_REGISTRY_LOG_KEY_HEX" => Some(hex::encode(signer(1).1.as_bytes())),
        _ => None,
    })?
    .unwrap();
    crate::db::package_admission::reconcile_public_package_policy(&admin, Some(&policy)).await?;
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let profile = RetryProfile {
        policy: &policy,
        profile_sha256: &f.profile.digest()?,
    };
    let mut conn = worker.acquire().await?;
    let marker = retry::record_attempt(
        &mut conn,
        profile,
        CaptureAttempt {
            input: CandidateInput::initial(f.proof.candidate),
            verification_id: f.proof.verification,
            job_id: f.proof.job,
            environment: "test-public",
            rule: &rule,
            materializing: true,
        },
    )
    .await?
    .unwrap();
    drop(conn);
    // The independently validated capture has reached the durable queue, then
    // the uploader stopped before acknowledging completion of the marker.
    f.select_all(&admin, None).await?;
    let pending = PendingPackageIndex::new(
        worker.clone(),
        f.store.clone(),
        CurrentSourcePolicy::new(policy.policy_sha256.clone(), policy.review_digests.clone())?,
    )?;
    let mut input = f.pending_input();
    input.entitlement.policy_sha256 = &policy.policy_sha256;
    input.entitlement.review_evidence_sha256 = &policy.review_digests[0];
    pending.record(input).await?;
    sqlx::query(
        "update registry_package_capture_retries set due_at=now()-interval '1 minute' where id=$1",
    )
    .bind(marker)
    .execute(&admin)
    .await?;
    assert_eq!(
        retry::schedule(&worker, profile).await?,
        retry::RetryTick {
            recovered: 1,
            ..Default::default()
        }
    );
    let ledger: (String, i32, Option<Uuid>) = sqlx::query_as(
        "select state,retries,retry_job_id from registry_package_capture_retries where id=$1",
    )
    .bind(marker)
    .fetch_one(&admin)
    .await?;
    assert_eq!(ledger, ("captured".into(), 0, None));
    Ok(())
}

#[tokio::test]
async fn exact_public_profile_filters_before_limit() -> anyhow::Result<()> {
    use crate::db::package_admission::{PublicPackageReader, reconcile_public_package_policy};
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let first = PackageFixture::new(&admin).await?;
    let second = PackageFixture::with_profile(&admin, true, true, &"b".repeat(64)).await?;
    first.select_all(&admin, None).await?;
    second.select_all(&admin, None).await?;
    let (_, key) = signer(1);
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
    let writer = PublicPackageIndex::new(worker.clone(), first.store.clone(), first.policy())?;
    let a = writer
        .admit(first.input(&read_project(&admin, &first.proof, &key).await?.unwrap()))
        .await?;
    let b = writer
        .admit(second.input(&read_project(&admin, &second.proof, &key).await?.unwrap()))
        .await?;
    let x = &first.version.build;
    let y = &second.version.build;
    assert_ne!(x.build_profile_sha256, y.build_profile_sha256);
    assert_eq!(x.repository, y.repository);
    assert_eq!(x.commit, y.commit);
    assert_eq!(x.toolchain_manifest_sha256, y.toolchain_manifest_sha256);
    let policy = crate::package::RegistryPolicy {
        store_sha256: first.store.digest().into(),
        policy_sha256: first.entitlement().policy_sha256.into(),
        review_digests: vec![first.entitlement().review_evidence_sha256.into()],
        log_key: key,
        sources: vec![],
    };
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    let reader = PublicPackageReader::new(web.clone(), &policy)?;
    assert!(
        reader
            .discover_source(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                1
            )
            .await?
            .is_ambiguous()
    );
    // SQL executes as the actual restricted web role before any LIMIT is applied.
    let project =
        crate::project::ProjectClaim::repository_at(&format!("https://{}", x.repository), None)?;
    let key_sha = crate::sha256_hex(key.as_bytes());
    for (profile, wanted) in [(&x.build_profile_sha256, &a), (&y.build_profile_sha256, &b)] {
        let rows: Vec<String> = sqlx::query_scalar("select manifest_sha256 from registry_package_read_source_profile($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(project.key().unwrap()).bind(&x.commit).bind(&x.toolchain_manifest_sha256).bind(profile)
            .bind(&policy.policy_sha256).bind(&policy.review_digests).bind(&policy.store_sha256).bind(&key_sha).bind(2_i64)
            .fetch_all(&web).await?;
        assert_eq!(rows, vec![wanted.manifest_sha256.clone()]);
        let found = reader
            .discover_source_with_profile(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                Some(profile),
                1,
            )
            .await?;
        assert_eq!(found.admissions.as_slice(), std::slice::from_ref(wanted));
        assert_eq!(&found.admissions[0].build_profile_sha256, profile);
        assert!(!found.is_ambiguous());
    }
    assert!(
        reader
            .discover_source_with_profile(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                Some(&"9".repeat(64)),
                1
            )
            .await?
            .admissions
            .is_empty()
    );
    assert!(
        reader
            .discover_source_with_profile(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                Some("latest"),
                1
            )
            .await
            .is_err()
    );
    let repeated = PackageFixture::new(&admin).await?;
    repeated.select_all(&admin, None).await?;
    let repeated_evidence = read_project(&admin, &repeated.proof, &key).await?.unwrap();
    writer.admit(repeated.input(&repeated_evidence)).await?;
    let same_profile = reader
        .discover_source_with_profile(
            &x.repository,
            &x.commit,
            "",
            &x.toolchain_manifest_sha256,
            Some(&x.build_profile_sha256),
            1,
        )
        .await?;
    assert!(same_profile.is_ambiguous() && same_profile.has_more);
    assert_eq!(
        same_profile.admissions[0].build_profile_sha256,
        x.build_profile_sha256
    );
    let signer_pool = crate::db::roles::as_role(&admin, "qed_signer_access").await;
    let signer_reader = PublicPackageReader::new(signer_pool, &policy)?;
    assert!(
        signer_reader
            .discover_source_with_profile(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                Some(&x.build_profile_sha256),
                1
            )
            .await
            .is_err()
    );
    reconcile_public_package_policy(&worker, None).await?;
    assert!(
        reader
            .discover_source_with_profile(
                &x.repository,
                &x.commit,
                "",
                &x.toolchain_manifest_sha256,
                Some(&x.build_profile_sha256),
                1
            )
            .await?
            .admissions
            .is_empty()
    );
    Ok(())
}

// Database-only signed fixtures of the flattened index. The isolated fixture stores
// fake export/view bytes, as the existing v2 tests do. These do not qualify executable
// dependent capture or create a production path that bypasses Rust validation.
async fn fixture_with_lineage(
    admin: &PgPool,
    worker: &PgPool,
    label: &str,
    review: &str,
    children: &[RegistryDependencyEvidence],
    policy: &RegistryPolicy,
) -> anyhow::Result<(PackageFixture, RegistryDependencyEvidence)> {
    let mut f =
        PackageFixture::with_label(admin, true, true, &"a".repeat(64), label, review).await?;
    f.select_all(admin, None).await?;
    let (signer, key) = signer(1);
    let index = PublicPackageIndex::new(worker.clone(), f.store.clone(), f.policy())?;
    let evidence = read_project(admin, &f.proof, &key).await?.unwrap();
    let pending = PendingPackageIndex::new(worker.clone(), f.store.clone(), f.policy())?;
    pending.record(f.pending_input()).await?;
    let mut admission = index.admit(f.input(&evidence)).await?;
    if !children.is_empty() {
        let template = &f.proof;
        let proof = project_fixture_for_candidate(
            admin,
            label,
            &Uuid::new_v4().to_string(),
            None,
            Some(f.toolchain.release()),
            |att| {
                att.environment = template.attestation.environment.clone();
                att.steps = template.attestation.steps.clone();
                att.claim = template.attestation.claim.clone();
                let Subject::Project(subject) = &mut att.subject else {
                    panic!()
                };
                let Subject::Project(old) = &template.attestation.subject else {
                    panic!()
                };
                subject.manifest_sha256 = old.manifest_sha256.clone();
                att.steps[1]
                    .outputs
                    .insert("registry_dependencies".into(), serde_json::json!(children));
            },
        )
        .await?;
        let head = signer.sign_head(proof.entry.seq, &proof.entry.entry_sha256);
        insert_head(admin, &head).await?;
        let checked = read_project(admin, &proof, &key).await?.unwrap();
        // v2 Rust admission deliberately rejects this fixture shape. Once actual dependent
        // v3 coverage is implemented, it must pass its own complete independent tests.
        assert!(index.admit(f.input(&checked)).await.is_err());
        let manifest = &admission.manifest_sha256;
        let transport = &admission.transport_sha256;
        let mut tx = worker.begin().await?;
        for (ordinal, child) in children.iter().enumerate() {
            sqlx::query("insert into registry_package_pending_dependencies(scope_id,verification_id,attestation_sha256,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence) values($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(Uuid::nil()).bind(proof.verification).bind(&proof.attestation.attestation_sha256).bind(ordinal as i32).bind(&child.manifest_sha256).bind(&child.transport_sha256).bind(child.verification_id).bind(serde_json::to_value(child)?).execute(&mut *tx).await?;
            sqlx::query("insert into registry_package_admission_dependencies(scope_id,manifest_sha256,transport_sha256,verification_id,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence) values($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                .bind(Uuid::nil()).bind(manifest).bind(transport).bind(proof.verification).bind(ordinal as i32).bind(&child.manifest_sha256).bind(&child.transport_sha256).bind(child.verification_id).bind(serde_json::to_value(child)?).execute(&mut *tx).await?;
        }
        sqlx::query("insert into registry_package_pending_objects(scope_id,verification_id,attestation_sha256,kind,slot,qualifier,sha256,bytes) select scope_id,$1,$2,kind,slot,qualifier,sha256,bytes from registry_package_pending_objects where verification_id=$3")
            .bind(proof.verification).bind(&proof.attestation.attestation_sha256).bind(template.verification).execute(&mut *tx).await?;
        sqlx::query("insert into registry_package_pending(scope_id,verification_id,run_id,attestation_sha256,log_entry_seq,log_entry_sha256,store_id,build_key,manifest_sha256,manifest_bytes,transport_sha256,transport_bytes,source_tree_sha256,source_tree_bytes,toolchain_manifest_sha256,toolchain_manifest_bytes,build_profile_sha256,build_profile_bytes,mapping_sha256,mapping_bytes,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,repository,subdirectory,project_key,commit,toolchain,source_lock_sha256,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,file_count,module_count,dependency_count) select scope_id,$1,$2,$3,$4,$5,store_id,build_key,manifest_sha256,manifest_bytes,transport_sha256,transport_bytes,source_tree_sha256,source_tree_bytes,toolchain_manifest_sha256,toolchain_manifest_bytes,build_profile_sha256,build_profile_bytes,mapping_sha256,mapping_bytes,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,repository,subdirectory,project_key,commit,toolchain,source_lock_sha256,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,file_count,module_count,$6 from registry_package_pending where verification_id=$7")
            .bind(proof.verification).bind(Uuid::parse_str(&proof.attestation.run.run_id)?).bind(&proof.attestation.attestation_sha256).bind(proof.entry.seq as i64).bind(&proof.entry.entry_sha256).bind(children.len() as i32).bind(template.verification).execute(&mut *tx).await?;
        sqlx::query("insert into registry_package_coverage_views(scope_id,manifest_sha256,transport_sha256,verification_id,observer,target,sha256,bytes) select scope_id,manifest_sha256,transport_sha256,$1,observer,target,sha256,bytes from registry_package_coverage_views where verification_id=$2")
            .bind(proof.verification).bind(template.verification).execute(&mut *tx).await?;
        sqlx::query("insert into registry_package_admissions(scope_id,manifest_sha256,transport_sha256,verification_id,run_id,attestation_sha256,log_entry_seq,log_entry_sha256,signed_head_seq,signed_head_sha256,signing_key_sha256,head_key_id,head_signature,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,dependency_count) select scope_id,manifest_sha256,transport_sha256,$1,$2,$3,$4,$5,$6,$7,signing_key_sha256,$8,$9,coverage_sha256,coverage_bytes,root_olean_sha256,root_olean_bytes,closure_sha256,spdx_id,source_policy_sha256,source_review_sha256,$10 from registry_package_admissions where verification_id=$11")
            .bind(proof.verification).bind(Uuid::parse_str(&proof.attestation.run.run_id)?).bind(&proof.attestation.attestation_sha256).bind(proof.entry.seq as i64).bind(&proof.entry.entry_sha256).bind(head.seq as i64).bind(&head.head).bind(&head.key_id).bind(&head.signature).bind(children.len() as i32).bind(template.verification).execute(&mut *tx).await?;
        tx.commit().await?;
        // Only the linked signed run can now authorize this particular output and transport.
        sqlx::query("update candidates set visibility='private' where id=$1")
            .bind(template.candidate)
            .execute(admin)
            .await?;
        f.proof = proof;
        let current =
            crate::db::package_admission::PublicPackageReader::new(worker.clone(), policy)?;
        let b = &f.version.build;
        let rows = current
            .discover_source(
                &b.repository,
                &b.commit,
                "",
                &b.toolchain_manifest_sha256,
                2,
            )
            .await?;
        assert_eq!(rows.admissions.len(), 1);
        admission = rows.admissions.into_iter().next().unwrap();
        assert_eq!(admission.verification_id, f.proof.verification);
    }
    let dep = RegistryDependencyEvidence {
        pin: LakeGitPin {
            name: f.version.build.package.clone(),
            scope: String::new(),
            repository: f.version.build.repository.clone(),
            commit: f.version.build.commit.clone(),
            subdirectory: String::new(),
            input_revision: None,
            inherited: false,
        },
        build_key: admission.build_key,
        manifest_sha256: admission.manifest_sha256,
        transport_sha256: admission.transport_sha256,
        verification_id: admission.verification_id,
        attestation_sha256: admission.attestation_sha256,
        log_entry_seq: admission.log_entry_seq,
        log_entry_sha256: admission.log_entry_sha256,
        signed_head_seq: admission.signed_head_seq,
        signed_head_sha256: admission.signed_head_sha256,
        signing_key_sha256: admission.signing_key_sha256,
    };
    Ok((f, dep))
}

#[tokio::test]
async fn exact_flattened_lineage_revokes_every_descendant_delivery() -> anyhow::Result<()> {
    use crate::db::package_admission::{PublicPackageReader, reconcile_public_package_policy};
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
    let signer_pool = crate::db::roles::as_role(&admin, "qed_signer_access").await;
    let (_, key) = signer(1);
    let policy = RegistryPolicy {
        store_sha256: "d".repeat(64),
        policy_sha256: "5".repeat(64),
        review_digests: vec![
            "6".repeat(64),
            "7".repeat(64),
            "8".repeat(64),
            "9".repeat(64),
        ],
        log_key: key,
        sources: vec![],
    };
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    let (base, a) = fixture_with_lineage(
        &admin,
        &worker,
        "registry-base",
        &"6".repeat(64),
        &[],
        &policy,
    )
    .await?;
    let (_, alt) = fixture_with_lineage(
        &admin,
        &worker,
        "registry-alt",
        &"7".repeat(64),
        &[],
        &policy,
    )
    .await?;
    let (mid, b) = fixture_with_lineage(
        &admin,
        &worker,
        "registry-mid",
        &"8".repeat(64),
        std::slice::from_ref(&a),
        &policy,
    )
    .await?;
    let mut inherited = a.clone();
    inherited.pin.inherited = true;
    let (final_pkg, c) = fixture_with_lineage(
        &admin,
        &worker,
        "registry-final",
        &"9".repeat(64),
        &[alt.clone(), b.clone(), inherited],
        &policy,
    )
    .await?;
    // The schema rejects a signed fixture whose flattened roster omits Mid's Base.
    let missing = fixture_with_lineage(
        &admin,
        &worker,
        "registry-missing",
        &"9".repeat(64),
        std::slice::from_ref(&b),
        &policy,
    )
    .await;
    assert!(missing.is_err_and(|e| {
        format!("{e:#}").contains("registry flattened dependency identities differ")
    }));
    let mut changed = a.clone();
    changed.attestation_sha256 = "0".repeat(64);
    let changed = fixture_with_lineage(
        &admin,
        &worker,
        "registry-changed",
        &"9".repeat(64),
        &[changed],
        &policy,
    )
    .await;
    assert!(changed.is_err_and(|e| {
        format!("{e:#}").contains("registry flattened dependency identities differ")
    }));
    let late=sqlx::query("insert into registry_package_admission_dependencies(scope_id,manifest_sha256,transport_sha256,verification_id,ordinal,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence) select scope_id,manifest_sha256,transport_sha256,verification_id,4,child_manifest_sha256,child_transport_sha256,child_verification_id,evidence from registry_package_admission_dependencies where verification_id=$1 and ordinal=0").bind(c.verification_id).execute(&worker).await;
    assert!(late.is_err_and(|e| {
        format!("{e:#}").contains("registry package admission dependency roster is sealed")
    }));
    let reader = PublicPackageReader::new(web.clone(), &policy)?;
    let minus_base = RegistryPolicy {
        review_digests: policy.review_digests[1..].to_vec(),
        ..policy.clone()
    };
    let process_reader = PublicPackageReader::new(web.clone(), &minus_base)?;
    async fn check(
        reader: &PublicPackageReader,
        f: &PackageFixture,
        d: &RegistryDependencyEvidence,
        allowed: bool,
    ) -> anyhow::Result<()> {
        let m = &d.manifest_sha256;
        let t = &d.transport_sha256;
        for artifact in [
            PublicArtifact::Manifest,
            PublicArtifact::SourceTree,
            PublicArtifact::ToolchainManifest,
            PublicArtifact::BuildProfile,
            PublicArtifact::File(".lake/build/lib/lean/Base/Core.olean"),
            PublicArtifact::ModuleView("Base.Core"),
            PublicArtifact::Transport,
            PublicArtifact::Mapping,
            PublicArtifact::Archive {
                input_hash: "801e5b1d352b3449",
                lake_hash: "f3895c3972c02ecd",
            },
            PublicArtifact::Coverage {
                verification_id: d.verification_id,
                attestation_sha256: &d.attestation_sha256,
            },
            PublicArtifact::SyntheticRoot {
                verification_id: d.verification_id,
                attestation_sha256: &d.attestation_sha256,
            },
            PublicArtifact::CoverageView {
                verification_id: d.verification_id,
                attestation_sha256: &d.attestation_sha256,
                observer: PackageObserver::Lean4Lean,
                target: "QedRoot",
            },
        ] {
            assert_eq!(
                reader.resolve(m, t, artifact).await?.is_some(),
                allowed,
                "{artifact:?}"
            );
        }
        assert_eq!(
            reader
                .find_archive(m, t, "f3895c3972c02ecd")
                .await?
                .is_some(),
            allowed
        );
        assert_eq!(reader.contains_exact(&d.build_key, m, t).await?, allowed);
        let b = &f.version.build;
        assert_eq!(
            !reader
                .discover_source_with_profile(
                    &b.repository,
                    &b.commit,
                    "",
                    &b.toolchain_manifest_sha256,
                    Some(&b.build_profile_sha256),
                    2
                )
                .await?
                .admissions
                .is_empty(),
            allowed
        );
        Ok(())
    }
    for (f, d) in [(&mid, &b), (&final_pkg, &c)] {
        check(&reader, f, d, true).await?;
        check(&process_reader, f, d, false).await?;
    }
    // A rolling older web binary uses the pre-profile selector. It must also deny.
    for (f, d) in [(&mid, &b), (&final_pkg, &c)] {
        let key_sha = sha256_hex(policy.log_key.as_bytes());
        for (configured, expected) in [(&policy, 1_usize), (&minus_base, 0_usize)] {
            let rows: Vec<Uuid> = sqlx::query_scalar(
                "select verification_id from registry_package_read_source($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(&f.version.build.repository)
            .bind(&f.version.build.commit)
            .bind(&f.version.build.toolchain_manifest_sha256)
            .bind(&configured.policy_sha256)
            .bind(&configured.review_digests)
            .bind(&configured.store_sha256)
            .bind(&key_sha)
            .bind(2_i64)
            .fetch_all(&web)
            .await?;
            assert_eq!(rows.len(), expected);
            if expected == 1 {
                assert_eq!(rows[0], d.verification_id);
            }
        }
    }
    for role in [&web, &signer_pool] {
        assert!(
            sqlx::query("select * from registry_package_admission_dependencies")
                .execute(role)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("select * from registry_package_pending_dependencies")
                .execute(role)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("select * from registry_package_base_current_admissions")
                .execute(role)
                .await
                .is_err()
        );
    }
    let internal = PublicPackageIndex::new(
        worker.clone(),
        base.store.clone(),
        CurrentSourcePolicy::new(
            policy.policy_sha256.clone(),
            minus_base.review_digests.clone(),
        )?,
    )?;
    assert!(
        !internal
            .contains_exact(&c.build_key, &c.manifest_sha256, &c.transport_sha256)
            .await?
    );
    assert!(
        internal
            .resolve(
                &c.manifest_sha256,
                &c.transport_sha256,
                PublicArtifact::Manifest
            )
            .await?
            .is_none()
    );
    let pending = PendingPackageIndex::new(
        worker.clone(),
        base.store.clone(),
        CurrentSourcePolicy::new(
            policy.policy_sha256.clone(),
            minus_base.review_digests.clone(),
        )?,
    )?;
    let capture = pending
        .fetch(&crate::db::package_admission::PendingCaptureKey {
            verification_id: c.verification_id,
            attestation_sha256: c.attestation_sha256.clone(),
        })
        .await?
        .unwrap();
    assert_eq!(capture.state, PendingCaptureState::Ineligible);
    reconcile_public_package_policy(&worker, Some(&minus_base)).await?;
    for (f, d) in [(&mid, &b), (&final_pkg, &c)] {
        check(&reader, f, d, false).await?;
    }
    assert!(
        reader
            .contains_exact(&alt.build_key, &alt.manifest_sha256, &alt.transport_sha256)
            .await?
    );
    reconcile_public_package_policy(&worker, Some(&policy)).await?;
    sqlx::query("update projects set visibility='private' where id=$1")
        .bind(base.proof.project)
        .execute(&admin)
        .await?;
    for (f, d) in [(&mid, &b), (&final_pkg, &c)] {
        check(&reader, f, d, false).await?;
    }
    assert!(
        reader
            .contains_exact(&alt.build_key, &alt.manifest_sha256, &alt.transport_sha256)
            .await?
    );
    assert!(
        sqlx::query("update registry_package_admission_dependencies set ordinal=ordinal")
            .execute(&worker)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("delete from registry_package_pending_dependencies")
            .execute(&worker)
            .await
            .is_err()
    );
    Ok(())
}
