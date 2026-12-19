//! Held delivery of exact byte identities. The fixtures do not establish admission.
use qed_core::package::{
    Artifact, ArtifactRole, BuildInputs, LakeArchive, LakeMapping, LakeTransport, Layout,
    MODULE_KEY_SCHEMA, ModuleIdentity, ModulePart, ModuleRecord, PACKAGE_BUILD_SCHEMA,
    PACKAGE_VERSION_SCHEMA, PackageVersion, PartKind, Platform, SourceTree, SourceTreeEntry,
};
use qed_verify::registry_delivery::{FrozenArtifactDirectory, SelectedDelivery, stage};
use std::{
    fs,
    path::{Path, PathBuf},
};

const OLEAN: &str = ".lake/build/lib/lean/Base/Core.olean";
const ILEAN: &str = ".lake/build/lib/lean/Base/Core.ilean";
const TRACE: &str = ".lake/build/lib/lean/Base/Core.trace";
const C: &str = ".lake/build/ir/Base/Core.c";
const INPUT: &str = "801e5b1d352b3449";
const ARCHIVE: &str = "f3895c3972c02ecd";
const OH: &str = "1111111111111111";
const IH: &str = "2222222222222222";
const CH: &str = "3333333333333333";

fn sha(bytes: &[u8]) -> String {
    qed_core::sha256_hex(bytes)
}
fn artifact(
    store: &Path,
    path: &str,
    bytes: &[u8],
    role: ArtifactRole,
    hash: Option<&str>,
) -> Artifact {
    let sha256 = sha(bytes);
    fs::write(store.join(&sha256), bytes).unwrap();
    Artifact {
        path: path.into(),
        mode: 0o644,
        sha256,
        size: bytes.len() as u64,
        lake_hash: hash.map(str::to_owned),
        role,
    }
}
struct Fixture {
    _temp: tempfile::TempDir,
    store: PathBuf,
    work: PathBuf,
    source: SourceTree,
    manifest: PackageVersion,
    mapping: Vec<u8>,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = root.join("store");
        let work = root.join("work");
        fs::create_dir(&store).unwrap();
        fs::create_dir_all(work.join("dependencies")).unwrap();
        fs::create_dir(work.join("lake-cache")).unwrap();
        let mut files = Vec::new();
        let mut entries = vec![
            SourceTreeEntry::Directory {
                path: "Base".into(),
                mode: 0o755,
            },
            SourceTreeEntry::Directory {
                path: "empty".into(),
                mode: 0o755,
            },
        ];
        for (path, bytes) in [
            (
                "Base/Core.lean",
                b"theorem t : True := True.intro\n".as_slice(),
            ),
            ("lakefile.toml", b"name = \"base\"\n"),
            ("lean-toolchain", b"leanprover/lean4:v4.33.1\n"),
            ("lake-manifest.json", b"{}"),
        ] {
            let f = artifact(&store, path, bytes, ArtifactRole::Source, None);
            entries.push(SourceTreeEntry::File {
                path: f.path.clone(),
                mode: f.mode,
                bytes: f.size,
                sha256: f.sha256.clone(),
            });
            files.push(f);
        }
        entries.sort_by(|a, b| a.path().cmp(b.path()));
        let source = SourceTree::new(entries).unwrap();
        let trace = serde_json::to_vec(&serde_json::json!({
            "synthetic":false, "schemaVersion":"2025-09-10", "depHash": INPUT,
            "outputs": {"o":[format!("{OH}.olean")],"m":false,"i":format!("{IH}.ilean"),"c":format!("{CH}.c")},
            "log": [], "inputs": []
        })).unwrap();
        let olean = artifact(&store, OLEAN, b"olean", ArtifactRole::Module, Some(OH));
        let identity = ModuleIdentity {
            schema: MODULE_KEY_SCHEMA.into(),
            module: "Base.Core".into(),
            source_sha256: files[0].sha256.clone(),
            toolchain_manifest_sha256: "2".repeat(64),
            closure_sha256: "4".repeat(64),
        };
        let module = ModuleRecord {
            key: identity.key().unwrap(),
            identity,
            parts: vec![ModulePart {
                kind: PartKind::Olean,
                path: OLEAN.into(),
                sha256: olean.sha256.clone(),
            }],
            imports: vec![],
        };
        files.push(olean);
        files.push(artifact(
            &store,
            ILEAN,
            b"ilean",
            ArtifactRole::Lake,
            Some(IH),
        ));
        files.push(artifact(
            &store,
            C,
            b"generated C",
            ArtifactRole::Lake,
            Some(CH),
        ));
        files.push(artifact(
            &store,
            TRACE,
            &trace,
            ArtifactRole::Lake,
            Some("4444444444444444"),
        ));
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let build = BuildInputs {
            schema: PACKAGE_BUILD_SCHEMA.into(),
            package: "base".into(),
            repository: "github.com/example/base".into(),
            commit: "1".repeat(40),
            subdirectory: String::new(),
            source_tree_sha256: source.digest().unwrap(),
            toolchain_manifest_sha256: "2".repeat(64),
            build_profile_sha256: "3".repeat(64),
            platform: Platform {
                os: "linux".into(),
                architecture: "amd64".into(),
                variant: String::new(),
            },
            dependency_edges: vec![],
            declared_inputs: vec![],
        };
        let manifest = PackageVersion {
            schema: PACKAGE_VERSION_SCHEMA.into(),
            build_key: build.key().unwrap(),
            build,
            mount_layout: Layout {
                version: "registry-v1".into(),
                module_roots: vec!["Base".into()],
            },
            files,
            modules: vec![module],
        };
        fs::write(store.join(sha(b"archive")), b"archive").unwrap();
        Self {
            _temp: temp,
            store,
            work,
            source,
            manifest,
            mapping: format!("\"2026-03-17\"\n[\"{INPUT}\",\"{ARCHIVE}.ltar\"]\n").into_bytes(),
        }
    }
    fn deliver(&self) -> anyhow::Result<String> {
        let digest = self.manifest.digest()?;
        let mapping = LakeMapping::parse(&self.mapping)?;
        let transport = LakeTransport::new(
            &digest,
            &mapping,
            vec![LakeArchive {
                input_hash: INPUT.into(),
                lake_hash: ARCHIVE.into(),
                sha256: sha(b"archive"),
                bytes: 7,
            }],
        )?;
        let transport_sha256 = transport.digest(&digest, &mapping)?;
        let store = FrozenArtifactDirectory::new(&self.store)?;
        stage(
            &self.work,
            &[SelectedDelivery {
                manifest_sha256: &digest,
                manifest: &self.manifest,
                source_tree: &self.source,
                transport_sha256: &transport_sha256,
                transport: &transport,
                raw_mapping: &self.mapping,
            }],
            &store,
        )?;
        Ok(digest)
    }
}

#[test]
fn exact_dependency_and_private_seed_are_derived() {
    let f = Fixture::new();
    let digest = f.deliver().unwrap();
    let dest = f.work.join("dependencies").join(digest);
    for a in &f.manifest.files {
        assert_eq!(sha(&fs::read(dest.join(&a.path)).unwrap()), a.sha256);
    }
    assert!(dest.join("empty").is_dir());
    for (p, h, bytes) in [
        (OLEAN, OH, b"olean".as_slice()),
        (ILEAN, IH, b"ilean"),
        (C, CH, b"generated C"),
    ] {
        assert_eq!(
            fs::read(dest.join(format!("{p}.hash"))).unwrap(),
            h.as_bytes()
        );
        let ext = p.rsplit_once('.').unwrap().1;
        assert_eq!(
            fs::read(f.work.join(format!("lake-cache/artifacts/{h}.{ext}"))).unwrap(),
            bytes
        );
    }
    assert!(!dest.join(format!("{TRACE}.hash")).exists());
    assert!(!dest.join(".lake/build/ir/Base/Core.ltar").exists());
    assert_eq!(
        fs::read(f.work.join(format!("lake-cache/artifacts/{ARCHIVE}.ltar"))).unwrap(),
        b"archive"
    );
    let output: serde_json::Value = serde_json::from_slice(
        &fs::read(f.work.join(format!("lake-cache/outputs/base/{INPUT}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        output,
        serde_json::json!({"service":null,"schemaVersion":"2026-02-25","data":{"o":[format!("{OH}.olean")],"m":false,"i":format!("{IH}.ilean"),"c":format!("{CH}.c")}})
    );
    assert!(!f.work.join("lake-cache/mappings.jsonl").exists());
}

#[test]
fn bytes_and_trace_associations_must_match() {
    let f = Fixture::new();
    fs::write(f.store.join(sha(b"olean")), b"other").unwrap();
    assert!(f.deliver().is_err());
    let mut f = Fixture::new();
    f.manifest
        .files
        .iter_mut()
        .find(|a| a.path == ILEAN)
        .unwrap()
        .lake_hash = Some("5555555555555555".into());
    assert!(f.deliver().is_err());
    let mut f = Fixture::new();
    f.source.entries.retain(|e| e.path() != "empty");
    assert!(f.deliver().is_err());
}

#[test]
fn linked_store_and_unassigned_files_are_rejected() {
    let f = Fixture::new();
    let file = f.store.join(sha(b"olean"));
    fs::hard_link(&file, f.store.join("alias")).unwrap();
    assert!(f.deliver().is_err());
    let mut f = Fixture::new();
    f.manifest.files.push(artifact(
        &f.store,
        "Unexpected.c",
        b"extra",
        ArtifactRole::Lake,
        Some(CH),
    ));
    f.manifest.files.sort_by(|a, b| a.path.cmp(&b.path));
    assert!(f.deliver().is_err());
}

#[test]
fn requires_exact_selected_transport_and_fresh_run() {
    let f = Fixture::new();
    let digest = f.manifest.digest().unwrap();
    let mapping = LakeMapping::parse(&f.mapping).unwrap();
    let transport = LakeTransport::new(
        &digest,
        &mapping,
        vec![LakeArchive {
            input_hash: INPUT.into(),
            lake_hash: ARCHIVE.into(),
            sha256: sha(b"archive"),
            bytes: 7,
        }],
    )
    .unwrap();
    let transport_sha256 = transport.digest(&digest, &mapping).unwrap();
    let store = FrozenArtifactDirectory::new(&f.store).unwrap();
    let mut selected = SelectedDelivery {
        manifest_sha256: &digest,
        manifest: &f.manifest,
        source_tree: &f.source,
        transport_sha256: &"a".repeat(64),
        transport: &transport,
        raw_mapping: &f.mapping,
    };
    assert!(stage(&f.work, &[selected], &store).is_err());
    selected = SelectedDelivery {
        manifest_sha256: &digest,
        manifest: &f.manifest,
        source_tree: &f.source,
        transport_sha256: &transport_sha256,
        transport: &transport,
        raw_mapping: &f.mapping,
    };
    stage(&f.work, &[selected], &store).unwrap();
    assert!(f.deliver().is_err());
}

#[test]
fn a_trace_requires_one_exact_mapping_row() {
    let mut f = Fixture::new();
    let trace = f
        .manifest
        .files
        .iter_mut()
        .find(|a| a.path == TRACE)
        .unwrap();
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(f.store.join(&trace.sha256)).unwrap()).unwrap();
    raw["depHash"] = serde_json::json!("1111111111111111");
    let bytes = serde_json::to_vec(&raw).unwrap();
    *trace = artifact(
        &f.store,
        TRACE,
        &bytes,
        ArtifactRole::Lake,
        Some("4444444444444444"),
    );
    assert!(f.deliver().is_err());
}
