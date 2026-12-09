use qed_core::package::{LakeArchive, LakeMapping, LakeTransport};

const BASE: &[u8] = include_bytes!("fixtures/lake/base-v4.36.0.jsonl");
const BATTERIES: &[u8] = include_bytes!("fixtures/lake/batteries-v4.36.0.jsonl");
const PACKAGE: &str = "1111111111111111111111111111111111111111111111111111111111111111";

#[test]
fn native_mapping_preserves_raw_identity_and_order() {
    let base = LakeMapping::parse(BASE).unwrap();
    assert_eq!(base.bytes(), 103);
    assert_eq!(
        base.sha256(),
        "30cbff504fcdb819ddc46562df70f4cdbef1b82254f07bf83b181a09190977bf"
    );
    assert_eq!(
        base.rows()
            .iter()
            .map(|row| (row.input_hash.as_str(), row.lake_hash.as_str()))
            .collect::<Vec<_>>(),
        [
            ("801e5b1d352b3449", "f3895c3972c02ecd"),
            ("7d8b8a139dc602b7", "31ce6c3011abb679"),
        ]
    );
    let no_trailing_newline = LakeMapping::parse(&BASE[..BASE.len() - 1]).unwrap();
    assert_eq!(base.rows(), no_trailing_newline.rows());
    assert_ne!(base.sha256(), no_trailing_newline.sha256());

    let batteries = LakeMapping::parse(BATTERIES).unwrap();
    assert_eq!(batteries.bytes(), 8428);
    assert_eq!(
        batteries.sha256(),
        "a0c148fbf35f62ab869f304c96a0e00ef22958be7ee2b36297d8cc86e08e4e98"
    );
    assert_eq!(batteries.rows().len(), 187);
    assert_eq!(batteries.rows()[0].input_hash, "170aaf62ffdda5b4");
    assert_eq!(batteries.rows()[186].lake_hash, "33b9c543f50f60f2");
}

#[test]
fn rejects_unknown_mapping_shapes_and_ambiguous_rows() {
    let header = "\"2026-03-17\"\n";
    let first = "[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n";
    for invalid in [
        "".to_string(),
        header.into(),
        format!("\"2026-03-18\"\n{first}"),
        format!("{header}[\"801e5b1d352b3449\",\"f3895c3972c02ecd.o\"]\n"),
        format!("{header}[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\",\"extra\"]\n"),
        format!("{header}[\"801E5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n"),
        format!("{header}[\"801e5b1d352b3449\",\"f3895c3972c02ec.ltar\"]\n"),
        format!("{header}[7,\"f3895c3972c02ecd.ltar\"]\n"),
        format!("{header}{first}\n"),
        format!("{header}{first}{first}"),
        format!("{header}{first}[\"801e5b1d352b3449\",\"31ce6c3011abb679.ltar\"]\n"),
        format!("{header}{first}[\"7d8b8a139dc602b7\",\"f3895c3972c02ecd.ltar\"]\n"),
    ] {
        assert!(
            LakeMapping::parse(invalid.as_bytes()).is_err(),
            "{invalid:?}"
        );
    }
}

#[test]
fn mapping_parser_applies_bounds_before_allocating_rows() {
    let oversized = vec![b' '; (16 << 20) + 1];
    assert!(LakeMapping::parse(&oversized).is_err());
    let long_row = format!(
        "\"2026-03-17\"\n[\"801e5b1d352b3449\",{}\"f3895c3972c02ecd.ltar\"]\n",
        " ".repeat(129)
    );
    assert!(LakeMapping::parse(long_row.as_bytes()).is_err());
    let mut too_many = String::from("\"2026-03-17\"\n");
    use std::fmt::Write;
    for i in 0..=65_536_u64 {
        writeln!(too_many, "[\"{i:016x}\",\"{i:016x}.ltar\"]").unwrap();
    }
    assert!(LakeMapping::parse(too_many.as_bytes()).is_err());
}

fn base_archives() -> Vec<LakeArchive> {
    // Archive lengths and SHA-256s recorded independently from the native producer files.
    vec![
        LakeArchive {
            input_hash: "801e5b1d352b3449".into(),
            lake_hash: "f3895c3972c02ecd".into(),
            sha256: "e4da26b787796444042cf408705fe2ceb01262ae23f1445488918198425020d5".into(),
            bytes: 1100,
        },
        LakeArchive {
            input_hash: "7d8b8a139dc602b7".into(),
            lake_hash: "31ce6c3011abb679".into(),
            sha256: "a8c1aa4216a8a785bf82d2f3bbfc03d3a4511d83c72c04cfee18fd0b5a0d72a5".into(),
            bytes: 1140,
        },
    ]
}

#[test]
fn transport_identity_binds_exact_package_mapping_and_archive_bytes() {
    let map = LakeMapping::parse(BASE).unwrap();
    let transport = LakeTransport::new(PACKAGE, &map, base_archives()).unwrap();
    let canonical = transport.canonical_bytes(PACKAGE, &map).unwrap();
    let decoded = LakeTransport::from_canonical(&canonical, PACKAGE, &map).unwrap();
    assert_eq!(decoded, transport);
    assert_eq!(transport.mapping_bytes, 103);
    assert_eq!(transport.mapping_sha256, map.sha256());
    assert_eq!(transport.package_version_sha256, PACKAGE);
    let digest = transport.digest(PACKAGE, &map).unwrap();
    // Independently hashed canonical JSON for the fixed native archive measurements.
    assert_eq!(
        digest,
        "a3519e7c8c82d51c353d9898a16d4b130ed4efe4bf20de2311e5b5c7cd40a62a"
    );

    let mut changed = transport.clone();
    changed.archives[0].sha256 = "2".repeat(64);
    assert_ne!(changed.digest(PACKAGE, &map).unwrap(), digest);
    changed = transport.clone();
    changed.archives[0].bytes += 1;
    assert_ne!(changed.digest(PACKAGE, &map).unwrap(), digest);
    assert!(LakeTransport::from_canonical(&canonical, &"2".repeat(64), &map).is_err());
    let different_raw = LakeMapping::parse(&BASE[..BASE.len() - 1]).unwrap();
    assert!(LakeTransport::from_canonical(&canonical, PACKAGE, &different_raw).is_err());
    let mut noncanonical = canonical;
    noncanonical.push(b'\n');
    assert!(LakeTransport::from_canonical(&noncanonical, PACKAGE, &map).is_err());
}

#[test]
fn transport_requires_exactly_the_ordered_map_rows() {
    let map = LakeMapping::parse(BASE).unwrap();
    let valid = LakeTransport::new(PACKAGE, &map, base_archives()).unwrap();
    for change in 0..=10 {
        let mut invalid = valid.clone();
        match change {
            0 => {
                invalid.archives.pop();
            }
            1 => invalid.archives.push(valid.archives[0].clone()),
            2 => invalid.archives.swap(0, 1),
            3 => invalid.archives[0].input_hash = "aaaaaaaaaaaaaaaa".into(),
            4 => invalid.archives[0].lake_hash = "aaaaaaaaaaaaaaaa".into(),
            5 => invalid.archives[0].sha256 = "not-a-sha256".into(),
            6 => invalid.archives[0].bytes = 0,
            7 => invalid.archives[0].bytes = (1 << 30) + 1,
            8 => invalid.mapping_bytes += 1,
            9 => invalid.mapping_sha256 = "a".repeat(64),
            10 => invalid.schema = "qed.lake-transport/v2".into(),
            _ => unreachable!(),
        }
        assert!(
            invalid.canonical_bytes(PACKAGE, &map).is_err(),
            "case {change}"
        );
    }
    assert!(LakeTransport::new("bad digest", &map, base_archives()).is_err());
}
