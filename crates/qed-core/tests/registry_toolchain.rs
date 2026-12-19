use qed_core::package::{ImportPart, PartKind, Platform, ToolchainManifest, ToolchainModuleParts};

fn hash(ch: char) -> String {
    ch.to_string().repeat(64)
}
fn platform() -> Platform {
    Platform {
        os: "linux".into(),
        architecture: "amd64".into(),
        variant: String::new(),
    }
}
fn ordinary(name: &str) -> ToolchainModuleParts {
    ToolchainModuleParts {
        module: name.into(),
        parts: vec![ImportPart {
            kind: PartKind::Olean,
            sha256: hash('a'),
        }],
    }
}
fn manifest(
    modules: Vec<ToolchainModuleParts>,
) -> Result<ToolchainManifest, qed_core::package::IdentityError> {
    ToolchainManifest::new(
        "leanprover/lean4:v4.33.1".into(),
        platform(),
        hash('b'),
        hash('c'),
        hash('d'),
        modules,
    )
}

#[test]
fn full_identity_and_canonical_roundtrip() {
    let tc = manifest(vec![ordinary("Init"), ordinary("Lean.Core")]).unwrap();
    assert_eq!(tc.roots(), &["Init", "Lean"]);
    assert_eq!(tc.modules().len(), 2);
    let bytes = tc.canonical_bytes().unwrap();
    assert_eq!(ToolchainManifest::from_canonical(&bytes).unwrap(), tc);
    assert_ne!(
        tc.digest().unwrap(),
        manifest(vec![ordinary("Init")]).unwrap().digest().unwrap()
    );
    let mut changed = tc.modules().to_vec();
    changed[0].parts[0].sha256 = hash('e');
    assert_ne!(
        tc.digest().unwrap(),
        manifest(changed).unwrap().digest().unwrap()
    );
    let mut noncanonical = bytes.clone();
    noncanonical.push(b'\n');
    assert!(ToolchainManifest::from_canonical(&noncanonical).is_err());
}

#[test]
fn rejects_incomplete_and_conflicting_inventory() {
    assert!(manifest(vec![]).is_err());
    assert!(manifest(vec![ordinary("Lean"), ordinary("Init")]).is_err());
    assert!(manifest(vec![ordinary("Init"), ordinary("Init")]).is_err());
    assert!(manifest(vec![ordinary("QedRoot")]).is_err());
    let mut module = ordinary("Init");
    module.parts.push(ImportPart {
        kind: PartKind::Ir,
        sha256: hash('c'),
    });
    assert!(manifest(vec![module]).is_err());
    assert!(
        ToolchainManifest::new(
            "nightly".into(),
            platform(),
            hash('b'),
            hash('c'),
            hash('d'),
            vec![ordinary("Init")]
        )
        .is_err()
    );
}

#[test]
fn build_profile_binds_exact_image_and_release_reader() {
    use qed_core::package::{LakeOverrideVersion, RegistryBuildProfile};
    let old = RegistryBuildProfile::new("leanprover/lean4:v4.33.1", &hash('a')).unwrap();
    let new = RegistryBuildProfile::new("leanprover/lean4:v4.36.0", &hash('a')).unwrap();
    assert_eq!(old.override_version(), LakeOverrideVersion::V1_2);
    assert_eq!(new.override_version(), LakeOverrideVersion::V1_3);
    assert_ne!(old.digest().unwrap(), new.digest().unwrap());
    assert_ne!(
        old.digest().unwrap(),
        RegistryBuildProfile::new(old.release(), &hash('b'))
            .unwrap()
            .digest()
            .unwrap()
    );
    assert_eq!(
        old,
        RegistryBuildProfile::from_canonical(&old.canonical_bytes().unwrap()).unwrap()
    );
    assert!(RegistryBuildProfile::new("leanprover/lean4:v4.34.0", &hash('a')).is_err());
    assert!(RegistryBuildProfile::new(old.release(), "latest").is_err());
}
