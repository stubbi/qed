use super::*;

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

/// Synthetic signed DB capture fixture exercising the real v3 writer and pending recovery.
/// The native test separately qualifies real Lean/Lean4Lean import-mode observations.
async fn v3_fixture(
    admin: &PgPool,
    label: &str,
    root: &str,
    review: &str,
    children: &[crate::db::package_admission::RegistryAdmissionDependency],
) -> anyhow::Result<PackageFixture> {
    v3_fixture_mutated(admin, label, root, review, children, |_| {}, |_| {}, false).await
}

#[allow(clippy::too_many_arguments)]
async fn v3_fixture_mutated(
    admin: &PgPool,
    label: &str,
    root: &str,
    review: &str,
    children: &[crate::db::package_admission::RegistryAdmissionDependency],
    mutate: impl FnOnce(&mut serde_json::Value),
    mutate_view: impl FnOnce(&mut serde_json::Value),
    wrong_checker: bool,
) -> anyhow::Result<PackageFixture> {
    let mut f =
        PackageFixture::with_label(admin, true, false, &"a".repeat(64), label, review).await?;
    let rename = |s: &str| s.replace("Base", root);
    let module = format!("{root}.Core");
    let selected = children
        .iter()
        .map(|c| c.evidence.clone())
        .collect::<Vec<_>>();
    let pins=selected.iter().map(|c|serde_json::json!({"type":"git","url":format!("https://{}",c.pin.repository),"name":c.pin.name,"scope":c.pin.scope,"inherited":c.pin.inherited,"rev":c.pin.commit,"inputRev":c.pin.input_revision,"subDir":null,"manifestFile":"lake-manifest.json","configFile":"lakefile.toml"})).collect::<Vec<_>>();
    f.raw_lock = serde_json::to_vec(
        &serde_json::json!({"version":"1.2.0","packagesDir":".lake/packages","packages":pins,"name":f.version.build.package,"lakeDir":".lake","fixedToolchain":false}),
    )?;
    let lock_sha = hash(&f.raw_lock);
    for e in &mut f.tree.entries {
        match e {
            SourceTreeEntry::Directory { path, .. } => *path = rename(path),
            SourceTreeEntry::File {
                path,
                bytes,
                sha256,
                ..
            } => {
                *path = rename(path);
                if path == "lake-manifest.json" {
                    *bytes = f.raw_lock.len() as u64;
                    *sha256 = lock_sha.clone();
                }
            }
        }
    }
    f.tree = SourceTree::new(f.tree.entries.clone())?;
    for file in &mut f.version.files {
        file.path = rename(&file.path);
        if file.path == "lake-manifest.json" {
            file.sha256 = lock_sha.clone();
            file.size = f.raw_lock.len() as u64;
        }
    }
    f.version.build.source_tree_sha256 = f.tree.digest()?;
    f.version.build.dependency_edges = selected
        .iter()
        .filter(|e| !e.pin.inherited)
        .map(|e| DependencyEdge {
            name: e.pin.name.clone(),
            build_key: e.build_key.clone(),
            manifest_sha256: e.manifest_sha256.clone(),
            role: "lean".into(),
            options: BTreeMap::new(),
        })
        .collect();
    f.version.build_key = f.version.build.key()?;
    f.version.mount_layout.module_roots = vec![root.into()];
    let m = &mut f.version.modules[0];
    m.identity.module = module.clone();
    m.parts[0].path = rename(&m.parts[0].path);
    let own_part = serde_json::json!({"root_index":1,"path":format!("{root}/Core.olean"),"part":"olean","bytes":8});
    let roots = std::iter::once(ImportOrigin::Toolchain)
        .chain(std::iter::once(ImportOrigin::Local))
        .chain(selected.iter().map(|e| ImportOrigin::Package {
            manifest_sha256: e.manifest_sha256.clone(),
        }))
        .collect::<Vec<_>>();
    let mut view_parts = vec![serde_json::json!({"region":own_part,"sha256":m.parts[0].sha256})];
    let mut view_modules = Vec::new();
    let mut view_imports = Vec::new();
    for (i, child) in children.iter().enumerate() {
        let imported = &child.version.modules[0];
        let fpath = &imported.parts[0].path;
        let part = child
            .version
            .files
            .iter()
            .find(|f| f.path == *fpath)
            .unwrap();
        let region = serde_json::json!({"root_index":i+2,"path":fpath.strip_prefix(".lake/build/lib/lean/").unwrap(),"part":"olean","bytes":part.size});
        view_parts.push(serde_json::json!({"region":region,"sha256":part.sha256}));
        view_modules.push(
            serde_json::json!({"module":imported.identity.module,"oleans":[region],"ir_parts":[]}),
        );
        view_imports.push(serde_json::json!({"module":imported.identity.module,"import_all":false,"is_exported":true,"is_meta":false}));
        m.imports.push(ModuleImport {
            module: imported.identity.module.clone(),
            origin: ImportOrigin::Package {
                manifest_sha256: child.evidence.manifest_sha256.clone(),
            },
            mode: "lean4331-a0-e1-m0".into(),
            parts: vec![ImportPart {
                kind: PartKind::Olean,
                sha256: part.sha256.clone(),
            }],
        });
    }
    let raw_view = if children.is_empty() {
        b"{\"fixture_view\":true}".to_vec()
    } else {
        let mut view = serde_json::json!({"schema":DEPENDENT_VIEW_SCHEMA,"observer_schema":"qed.module-import-observation/v2","lean_githash":"819816b2e0a3bf405af45ae5c7af2491d8f5bee6","global_level":"private","import_state":"isolated-core","finalizer":"Lean.Environment.finalizeImport","load_ir_sig":false,"finalized_is_module":true,"trust_level":0,"ordinary_names_disjoint":true,"ordinary_selected_constants_match":true,"target":module,"mode":"module","toolchain_manifest_sha256":f.version.build.toolchain_manifest_sha256,"roots":roots,"toolchain_root_index":0,"effective_search_order":(0..roots.len()).chain([0]).collect::<Vec<_>>(),"direct_imports":view_imports,"modules":view_modules,"parts":view_parts,"target_loaded_oleans":[own_part]});
        mutate_view(&mut view);
        canonical::to_vec(&view)?
    };
    m.identity.closure_sha256 = hash(&raw_view);
    m.key = m.identity.key()?;
    f.views = BTreeMap::from([(module.clone(), raw_view)]);
    let manifest_sha = f.version.digest()?;
    let mapping = LakeMapping::parse(&f.raw_map)?;
    f.transport = LakeTransport::new(&manifest_sha, &mapping, f.transport.archives.clone())?;
    let transport_sha = f.transport.digest(&manifest_sha, &mapping)?;
    let request = ClosureRequest {
        scope: Scope::Public,
        toolchain_manifest_sha256: f.version.build.toolchain_manifest_sha256.clone(),
        build_profile_sha256: f.version.build.build_profile_sha256.clone(),
        platform: f.version.build.platform.clone(),
        layout_version: REGISTRY_LAYOUT_V1.into(),
        dependencies: f.version.build.dependency_edges.clone(),
    };
    let tc_roots = f
        .toolchain
        .roots()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let cs = children
        .iter()
        .map(|c| {
            Ok(SelectedPackage {
                manifest_sha256: &c.evidence.manifest_sha256,
                scoped_build: c.version.build.scoped(Scope::Public)?,
                manifest: &c.version,
                authorized_for: Scope::Public,
                admitted_and_redistributable: true,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let plan = resolve_closure(
        &request,
        &ToolchainSelection {
            manifest_sha256: &request.toolchain_manifest_sha256,
            platform: f.toolchain.platform(),
            roots: &tc_roots,
            modules: f.toolchain.modules(),
            authorized_for: Scope::Public,
            qualified: true,
        },
        &cs,
    )?;
    let projection = project_lake_overrides(
        &LakeSourcePins::parse(&f.raw_lock)?,
        &plan,
        &children.iter().map(|c| &c.version).collect::<Vec<_>>(),
        f.profile.override_version(),
    )?;
    let mut replay = vec![module.clone()];
    for c in children {
        replay.extend(c.version.modules.iter().map(|m| m.identity.module.clone()));
    }
    replay.sort();
    let mut report: serde_json::Value = serde_json::from_slice(&f.coverage)?;
    let mut archive: ArchiveReadback = serde_json::from_value(report["archive_readback"].clone())?;
    archive.records[0].module = module.clone();
    for file in &mut archive.records[0].files {
        file.path = rename(&file.path);
    }
    archive.validate(&f.version, &f.transport)?;
    let root_sha = report["root_olean_sha256"].as_str().unwrap().to_owned();
    let mut coverage_roots = vec![
        RegistryCoverageRoot::Toolchain {
            manifest_sha256: f.version.build.toolchain_manifest_sha256.clone(),
        },
        RegistryCoverageRoot::Local {
            source_tree_sha256: f.version.build.source_tree_sha256.clone(),
        },
    ];
    coverage_roots.extend(selected.iter().map(|e| RegistryCoverageRoot::Dependency {
        manifest_sha256: e.manifest_sha256.clone(),
    }));
    coverage_roots.push(RegistryCoverageRoot::Synthetic {
        olean_sha256: root_sha,
    });
    if !children.is_empty() {
        report["schema"] = serde_json::json!(DEPENDENT_COVERAGE_SCHEMA);
        report["dependent"] = serde_json::to_value(RegistryDependentCoverage {
            dependencies: selected.clone(),
            closure_sha256: plan.digest()?,
            override_sha256: projection.stock_json_sha256().into(),
            own_modules: vec![module.clone()],
            replay_modules: replay.clone(),
            roots: coverage_roots,
        })?;
    }
    report["package_manifest_sha256"] = serde_json::json!(manifest_sha);
    report["lake_transport_sha256"] = serde_json::json!(transport_sha);
    report["build_key"] = serde_json::json!(f.version.build_key);
    report["source_lock_sha256"] = serde_json::json!(lock_sha);
    report["archive_readback"] = serde_json::to_value(&archive)?;
    report["axioms"]["modules"] = serde_json::json!(
        replay
            .iter()
            .map(|name| serde_json::json!({"module":name,"declarations":[]}))
            .collect::<Vec<_>>()
    );
    for view in report["views"].as_array_mut().unwrap() {
        if view["target"] == "Base.Core" {
            view["target"] = serde_json::json!(module);
        }
    }
    let mut coverage = Vec::new();
    let template = &f.proof.attestation;
    let proof = project_fixture_for_candidate(
        admin,
        label,
        &Uuid::new_v4().to_string(),
        None,
        Some(f.toolchain.release()),
        |att| {
            att.environment = template.environment.clone();
            att.steps = template.steps.clone();
            att.claim = template.claim.clone();
            let Subject::Project(subject) = &mut att.subject else {
                panic!()
            };
            subject.manifest_sha256 = lock_sha.clone();
            att.steps[0]
                .outputs
                .insert("manifest_sha256".into(), serde_json::json!(lock_sha));
            let build = &mut att.steps[1].outputs;
            build.insert(
                "registry_build_key".into(),
                serde_json::json!(f.version.build_key),
            );
            build.insert(
                "registry_source_tree_sha256".into(),
                serde_json::json!(f.version.build.source_tree_sha256),
            );
            build.insert(
                "registry_source_lock_sha256".into(),
                serde_json::json!(lock_sha),
            );
            build.insert(
                "registry_closure_sha256".into(),
                serde_json::json!(plan.digest().unwrap()),
            );
            build.insert(
                "registry_override_sha256".into(),
                if children.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(projection.stock_json_sha256())
                },
            );
            build.insert("registry_dependencies".into(), serde_json::json!(selected));
            att.steps[2]
                .outputs
                .insert("root_imports".into(), serde_json::json!(replay));
            att.steps[2].command = vec![
                if wrong_checker {
                    "/tmp/qed-modcheck"
                } else {
                    REGISTRY_DEPENDENT_MODCHECK
                }
                .into(),
                "--root".into(),
                "/work/root/QedRoot.olean".into(),
            ];
            att.steps[2].command.extend(replay.iter().cloned());
            for s in &mut att.steps {
                if s.name.starts_with("observe:registry-package:") {
                    s.outputs
                        .insert("modules".into(), serde_json::json!([module]));
                }
                if s.name == "measure:registry-lake-archive-readback" {
                    s.outputs.insert(
                        "archive_readback_sha256".into(),
                        serde_json::json!(archive.digest().unwrap()),
                    );
                }
            }
            let cap = att
                .steps
                .iter()
                .position(|s| s.name == "capture:registry-package")
                .unwrap();
            report["run_id"] = serde_json::json!(att.run.run_id);
            report["preceding_step_sha256"] = serde_json::json!(
                att.steps[..cap]
                    .iter()
                    .map(|s| canonical::sha256_of_serializable(s).unwrap())
                    .collect::<Vec<_>>()
            );
            mutate(&mut report);
            coverage = canonical::to_vec(&report).unwrap();
            att.steps[cap].outputs = BTreeMap::from([
                (
                    "package_manifest_sha256".into(),
                    serde_json::json!(manifest_sha),
                ),
                (
                    "lake_transport_sha256".into(),
                    serde_json::json!(transport_sha),
                ),
                ("coverage_sha256".into(), serde_json::json!(hash(&coverage))),
                ("coverage_bytes".into(), serde_json::json!(coverage.len())),
            ]);
        },
    )
    .await?;
    f.proof = proof;
    f.coverage = coverage;
    Ok(f)
}

async fn v3_admit_fixture(
    admin: &PgPool,
    worker: &PgPool,
    f: &PackageFixture,
    children: &[crate::db::package_admission::RegistryAdmissionDependency],
    policy: &RegistryPolicy,
) -> anyhow::Result<crate::db::package_admission::RegistryAdmissionDependency> {
    use crate::db::package_admission::{DependentAdmissionInput, RegistryAdmissionDependency};
    let allowed =
        CurrentSourcePolicy::new(policy.policy_sha256.clone(), policy.review_digests.clone())?;
    let pending = PendingPackageIndex::new(worker.clone(), f.store.clone(), allowed.clone())?;
    f.select_all(admin, None).await?;
    let dep = (!children.is_empty()).then_some(DependentAdmissionInput {
        raw_lock: &f.raw_lock,
        children,
    });
    let mut input = f.pending_input();
    input.dependent = dep;
    let id = pending.record(input).await?;
    let mut input = f.pending_input();
    input.dependent = dep;
    assert_eq!(pending.record(input).await?, id);
    assert_eq!(
        pending.fetch(&id).await?.unwrap().state,
        PendingCaptureState::AwaitingSignedHead
    );
    if let Some(child) = children.first() {
        let review: String = sqlx::query_scalar(
            "select source_review_sha256 from registry_package_admissions where verification_id=$1",
        )
        .bind(child.evidence.verification_id)
        .fetch_one(worker)
        .await?;
        let withdrawn = RegistryPolicy {
            review_digests: policy
                .review_digests
                .iter()
                .filter(|d| **d != review)
                .cloned()
                .collect(),
            ..policy.clone()
        };
        crate::db::package_admission::reconcile_public_package_policy(worker, Some(&withdrawn))
            .await?;
        assert_eq!(
            pending.fetch(&id).await?.unwrap().state,
            PendingCaptureState::Ineligible
        );
        let mut input = f.pending_input();
        input.dependent = dep;
        assert!(pending.record(input).await.is_err());
        crate::db::package_admission::reconcile_public_package_policy(worker, Some(policy)).await?;
        assert_eq!(
            pending.fetch(&id).await?.unwrap().state,
            PendingCaptureState::AwaitingSignedHead
        );
    }
    let (signer, key) = signer(1);
    insert_head(
        admin,
        &signer.sign_head(f.proof.entry.seq, &f.proof.entry.entry_sha256),
    )
    .await?;
    let restarted = PendingPackageIndex::new(worker.clone(), f.store.clone(), allowed.clone())?;
    let captured = restarted.fetch(&id).await?.unwrap();
    assert_eq!(captured.state, PendingCaptureState::ReadyForSignedCheck);
    assert_eq!(
        captured.dependencies().unwrap(),
        children
            .iter()
            .map(|c| c.evidence.clone())
            .collect::<Vec<_>>()
    );
    let proof = read_project(admin, &f.proof, &key).await?.unwrap();
    let mut input = f.input(&proof);
    input.dependent = dep;
    let writer = PublicPackageIndex::new(worker.clone(), f.store.clone(), allowed)?;
    let a = writer.admit(input).await?;
    let mut input = f.input(&proof);
    input.dependent = dep;
    assert_eq!(writer.admit(input).await?, a);
    assert_eq!(
        restarted.fetch(&id).await?.unwrap().state,
        PendingCaptureState::Admitted
    );
    let evidence = RegistryDependencyEvidence {
        pin: LakeGitPin {
            name: f.version.build.package.clone(),
            scope: String::new(),
            repository: f.version.build.repository.clone(),
            commit: f.version.build.commit.clone(),
            subdirectory: f.version.build.subdirectory.clone(),
            input_revision: None,
            inherited: false,
        },
        build_key: a.build_key,
        manifest_sha256: a.manifest_sha256,
        transport_sha256: a.transport_sha256,
        verification_id: a.verification_id,
        attestation_sha256: a.attestation_sha256,
        log_entry_seq: a.log_entry_seq,
        log_entry_sha256: a.log_entry_sha256,
        signed_head_seq: a.signed_head_seq,
        signed_head_sha256: a.signed_head_sha256,
        signing_key_sha256: a.signing_key_sha256,
    };
    Ok(RegistryAdmissionDependency {
        evidence,
        proof,
        version: f.version.clone(),
        raw_lock: f.raw_lock.clone(),
    })
}

#[tokio::test]
async fn actual_v3_writer_recovers_exact_flattened_admission_after_signature() -> anyhow::Result<()>
{
    use crate::db::package_admission::{
        DependentAdmissionInput, PublicPackageReader, reconcile_public_package_policy,
    };
    let Some(admin) = testdb::pool().await else {
        return Ok(());
    };
    let worker = crate::db::roles::as_role(&admin, "qed_worker_access").await;
    let web = crate::db::roles::as_role(&admin, "qed_web_access").await;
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
    let base = v3_fixture(&admin, "registry-base", "Base", &"6".repeat(64), &[]).await?;
    let mut a = v3_admit_fixture(&admin, &worker, &base, &[], &policy).await?;
    let alt = v3_fixture(&admin, "registry-alt", "Alt", &"7".repeat(64), &[]).await?;
    let alt_dep = v3_admit_fixture(&admin, &worker, &alt, &[], &policy).await?;
    let mid = v3_fixture(
        &admin,
        "registry-mid",
        "Mid",
        &"8".repeat(64),
        std::slice::from_ref(&a),
    )
    .await?;
    // Nonempty dependencies may not enter the legacy leaf validator or substitute a child lock.
    let pending = PendingPackageIndex::new(
        worker.clone(),
        mid.store.clone(),
        CurrentSourcePolicy::new(policy.policy_sha256.clone(), policy.review_digests.clone())?,
    )?;
    mid.select_all(&admin, None).await?;
    assert!(pending.record(mid.pending_input()).await.is_err());
    let saved = std::mem::take(&mut a.raw_lock);
    let mut input = mid.pending_input();
    input.dependent = Some(DependentAdmissionInput {
        raw_lock: &mid.raw_lock,
        children: std::slice::from_ref(&a),
    });
    assert!(pending.record(input).await.is_err());
    a.raw_lock = saved;
    // Mutate the report first, then seal its new digest. These fail on the
    // semantic binding, not merely the content-addressed checksum.
    type Mutation = (&'static str, fn(&mut serde_json::Value));
    let mutations: [Mutation; 4] = [
        ("dependent capture root slots differ", |r| {
            r["dependent"]["roots"].as_array_mut().unwrap().swap(0, 1)
        }),
        ("complete replay roster differs", |r| {
            r["dependent"]["replay_modules"]
                .as_array_mut()
                .unwrap()
                .pop();
        }),
        ("actual Lake override differs", |r| {
            r["dependent"]["override_sha256"] = serde_json::json!("0".repeat(64))
        }),
        ("dependent declaration axiom evidence differs", |r| {
            r["axioms"]["modules"][0]["declarations"] = serde_json::json!([{"name":"unsupported","kind":"axiom","type_sha256":"1".repeat(64),"statement_sha256":"1".repeat(64),"value_sha256":null,"local_sha256":"1".repeat(64),"axioms":[]}])
        }),
    ];
    for (i, (expected, mutate)) in mutations.into_iter().enumerate() {
        let bad = v3_fixture_mutated(
            &admin,
            &format!("registry-bad-{i}"),
            &format!("Bad{i}"),
            &"8".repeat(64),
            std::slice::from_ref(&a),
            mutate,
            |_| {},
            false,
        )
        .await?;
        let mut input = bad.pending_input();
        input.dependent = Some(DependentAdmissionInput {
            raw_lock: &bad.raw_lock,
            children: std::slice::from_ref(&a),
        });
        let err = pending.record(input).await.unwrap_err();
        assert!(
            format!("{err:#}").contains(expected),
            "unexpected refusal: {err:#}"
        );
    }
    // Rebind malformed normalized bytes into the module, manifest, coverage and
    // newly sealed parent; admission must independently refuse the measured profile.
    let bad_views = [
        ("lean_githash", serde_json::json!("0".repeat(40))),
        ("trust_level", serde_json::json!(1)),
        ("ordinary_names_disjoint", serde_json::json!(false)),
        (
            "ordinary_selected_constants_match",
            serde_json::json!(false),
        ),
    ];
    for (i, (field, value)) in bad_views.into_iter().enumerate() {
        let bad = v3_fixture_mutated(
            &admin,
            &format!("registry-view-bad-{i}"),
            &format!("ViewBad{i}"),
            &"8".repeat(64),
            std::slice::from_ref(&a),
            |_| {},
            |view| view[field] = value,
            false,
        )
        .await?;
        let mut input = bad.pending_input();
        input.dependent = Some(DependentAdmissionInput {
            raw_lock: &bad.raw_lock,
            children: std::slice::from_ref(&a),
        });
        let error = pending.record(input).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("dependent normalized observer profile differs"),
            "unexpected view refusal: {error:#}"
        );
    }
    let bad = v3_fixture_mutated(
        &admin,
        "registry-bad-helper",
        "BadHelper",
        &"8".repeat(64),
        std::slice::from_ref(&a),
        |_| {},
        |_| {},
        true,
    )
    .await?;
    let mut input = bad.pending_input();
    input.dependent = Some(DependentAdmissionInput {
        raw_lock: &bad.raw_lock,
        children: std::slice::from_ref(&a),
    });
    let error = pending.record(input).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("dependent synthetic root command differs"),
        "unexpected helper refusal: {error:#}"
    );
    // A sealed parent cannot select a child head that includes the parent or later
    // entries. Re-seal the build and coverage with equal/future coordinates while
    // keeping the actual independently authenticated child proof unchanged.
    let actual_head = a.evidence.signed_head_seq;
    for offset in [0_u64, 1] {
        let next_parent: i64 = sqlx::query_scalar("select coalesce(max(seq),0)+2 from log_entries")
            .fetch_one(&admin)
            .await?;
        a.evidence.signed_head_seq = next_parent as u64 + offset;
        let bad = v3_fixture(
            &admin,
            &format!("registry-chronology-{offset}"),
            &format!("Chronology{offset}"),
            &"8".repeat(64),
            std::slice::from_ref(&a),
        )
        .await?;
        assert_eq!(bad.proof.entry.seq, next_parent as u64);
        let mut input = bad.pending_input();
        input.dependent = Some(DependentAdmissionInput {
            raw_lock: &bad.raw_lock,
            children: std::slice::from_ref(&a),
        });
        let error = pending.record(input).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("independently signed dependency differs"),
            "unexpected chronology refusal: {error:#}"
        );
    }
    a.evidence.signed_head_seq = actual_head;
    let mid_dep =
        v3_admit_fixture(&admin, &worker, &mid, std::slice::from_ref(&a), &policy).await?;
    a.evidence.pin.inherited = true;
    let children = [alt_dep, mid_dep, a];
    let final_pkg = v3_fixture(
        &admin,
        "registry-final",
        "Final",
        &"9".repeat(64),
        &children,
    )
    .await?;
    let final_dep = v3_admit_fixture(&admin, &worker, &final_pkg, &children, &policy).await?;
    let reader = PublicPackageReader::new(web, &policy)?;
    let c = &final_dep.evidence;
    assert!(
        reader
            .contains_exact(&c.build_key, &c.manifest_sha256, &c.transport_sha256)
            .await?
    );
    let stored: i64 = sqlx::query_scalar(
        "select count(*) from registry_package_admission_dependencies where verification_id=$1",
    )
    .bind(c.verification_id)
    .fetch_one(&worker)
    .await?;
    assert_eq!(stored, 3);
    // Revocation propagates to both dependent admissions; the unrelated leaf stays visible.
    let removed = RegistryPolicy {
        review_digests: policy.review_digests[1..].to_vec(),
        ..policy.clone()
    };
    reconcile_public_package_policy(&worker, Some(&removed)).await?;
    for e in [&children[1].evidence, c] {
        assert!(
            !reader
                .contains_exact(&e.build_key, &e.manifest_sha256, &e.transport_sha256)
                .await?
        );
    }
    let e = &children[0].evidence;
    assert!(
        reader
            .contains_exact(&e.build_key, &e.manifest_sha256, &e.transport_sha256)
            .await?
    );
    Ok(())
}
