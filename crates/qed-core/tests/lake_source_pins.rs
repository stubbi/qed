use qed_core::package::LakeSourcePins;
use serde_json::{Value, json};

const LEGACY: &[u8] = include_bytes!("fixtures/lake-source/lean4-cli-v4.33.0.json");
const GIT: &[u8] = include_bytes!("fixtures/lake-source/lean4lean-v4.33.1.json");
const BATTERIES: &[u8] = include_bytes!("fixtures/lake-source/batteries.json");
const REGISTRY: &[u8] = include_bytes!("fixtures/lake-source/registry-v4.36.0.json");

#[test]
fn actual_lockfiles_preserve_exact_source_pins_and_raw_identity() {
    let lock = LakeSourcePins::parse(GIT).unwrap();
    let older = LakeSourcePins::parse(LEGACY).unwrap();
    assert_eq!(older.format(), "1.1.0");
    assert_eq!(older.package(), "Cli");
    assert!(!older.fixed_toolchain());
    assert!(older.pins().is_empty());
    assert_eq!(lock.package(), "lean4lean");
    assert_eq!(lock.format(), "1.2.0");
    assert_eq!(lock.sha256(), qed_core::sha256_hex(GIT));
    assert_eq!(lock.bytes(), GIT.len() as u64);
    let [pin] = lock.pins() else {
        panic!("expected one pin")
    };
    assert_eq!(pin.name, "batteries");
    assert_eq!(pin.repository, "github.com/leanprover-community/batteries");
    assert_eq!(pin.commit, "4488d40d070b9700d4d5a6aa342f0d40c31b2a2d");
    assert_eq!(pin.input_revision.as_deref(), Some("v4.33.0"));
    assert_eq!(pin.subdirectory, "");
    assert!(!pin.inherited);
    let empty = LakeSourcePins::parse(BATTERIES).unwrap();
    assert_eq!(empty.package(), "batteries");
    assert!(empty.pins().is_empty());
    let current = LakeSourcePins::parse(REGISTRY).unwrap();
    assert_eq!(current.format(), "1.3.0");
    assert_eq!(current.package(), "registryLockFixture");
    assert_eq!(current.sha256(), qed_core::sha256_hex(REGISTRY));
    assert_eq!(
        current.pins()[0].commit,
        "b4b25a3886a16daacaf6615c2eea7170a6e8f458"
    );
    assert!(!current.fixed_toolchain());
}

#[test]
fn flattened_inherited_pins_are_preserved_without_inventing_edges() {
    let mut lock: Value = serde_json::from_slice(GIT).unwrap();
    lock["version"] = json!("1.3.0");
    let mut inherited = lock["packages"][0].clone();
    inherited["name"] = json!("other");
    inherited["url"] = json!("https://github.com/example/other.git");
    inherited["subDir"] = json!("Lean/Other");
    inherited["scope"] = json!("example");
    inherited["inputRev"] = Value::Null;
    inherited["inherited"] = json!(true);
    lock["packages"].as_array_mut().unwrap().push(inherited);
    let pins = LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).unwrap();
    assert_eq!(pins.pins().len(), 2);
    assert_eq!(
        pins.direct_pins()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["batteries"]
    );
    assert_eq!(pins.pins()[1].subdirectory, "Lean/Other");
    assert_eq!(pins.pins()[1].repository, "github.com/example/other");
    assert_eq!(pins.pins()[1].scope, "example");
}

#[test]
fn unsupported_or_incomplete_lockfile_is_never_an_empty_dependency_set() {
    let original: Value = serde_json::from_slice(GIT).unwrap();
    for (key, value) in [
        ("version", json!("9.0.0")),
        ("packagesDir", json!("vendor")),
        ("lakeDir", json!("build")),
        ("packages", Value::Null),
    ] {
        let mut lock = original.clone();
        lock[key] = value;
        assert!(
            LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).is_err(),
            "{key}"
        );
    }
    for (field, value) in [
        ("rev", json!("main")),
        ("type", json!("path")),
        ("configFile", json!("lakefile.lean")),
        ("manifestFile", Value::Null),
    ] {
        let mut lock = original.clone();
        lock["packages"][0][field] = value;
        assert!(
            LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).is_err(),
            "{field}"
        );
    }
    let mut lock = original.clone();
    lock["packages"][0].as_object_mut().unwrap().remove("rev");
    assert!(LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).is_err());
    lock = original.clone();
    let duplicate = lock["packages"][0].clone();
    lock["packages"].as_array_mut().unwrap().push(duplicate);
    assert!(LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).is_err());
    assert!(LakeSourcePins::parse(b"{}").is_err());
    assert!(LakeSourcePins::parse(&vec![b' '; (1 << 20) + 1]).is_err());
}

#[test]
fn package_pin_count_is_bounded() {
    let mut lock: Value = serde_json::from_slice(GIT).unwrap();
    let pin = lock["packages"][0].clone();
    lock["packages"] = Value::Array(
        (0..257)
            .map(|index| {
                let mut copy = pin.clone();
                copy["name"] = json!(format!("package{index}"));
                copy
            })
            .collect(),
    );
    assert!(LakeSourcePins::parse(&serde_json::to_vec(&lock).unwrap()).is_err());
}
