use qed_core::package::PartKind;
use qed_verify::lake_capture::{CapturedLakeTransport, capture};
use std::fs;
use std::path::{Path, PathBuf};

const PACKAGE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const MAP: &str = "\"2026-03-17\"\n[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n[\"7d8b8a139dc602b7\",\"31ce6c3011abb679.ltar\"]\n";

struct Fixture {
    _tmp: tempfile::TempDir,
    project: PathBuf,
    cache: PathBuf,
    mapping: PathBuf,
    modules: Vec<String>,
}

fn write(root: &Path, path: &str, bytes: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("project");
        let cache = root.join("cache");
        let mapping = root.join("map.jsonl");
        fs::write(&mapping, MAP).unwrap();
        // Mapping order deliberately differs from the supplied own module order.
        let modules = vec!["Base.Core".into(), "Base.More".into()];
        for (module, archive, lake_hash) in [
            (
                "Base/Core",
                b"ordinary archive".as_slice(),
                "31ce6c3011abb679",
            ),
            ("Base/More", b"split archive".as_slice(), "f3895c3972c02ecd"),
        ] {
            let lib = format!(".lake/build/lib/lean/{module}");
            let ir = format!(".lake/build/ir/{module}");
            write(&project, &format!("{lib}.olean"), b"ordinary part");
            write(&project, &format!("{lib}.ilean"), b"editor metadata");
            write(&project, &format!("{lib}.trace"), b"producer trace");
            write(&project, &format!("{ir}.c"), b"generated C");
            write(&project, &format!("{ir}.ltar"), archive);
            write(&cache, &format!("artifacts/{lake_hash}.ltar"), archive);
        }
        for suffix in ["olean.server", "olean.private", "ir.sig", "ir"] {
            write(
                &project,
                &format!(".lake/build/lib/lean/Base/More.{suffix}"),
                suffix.as_bytes(),
            );
        }
        Self {
            _tmp: tmp,
            project,
            cache,
            mapping,
            modules,
        }
    }

    fn capture(&self) -> anyhow::Result<CapturedLakeTransport> {
        capture(
            &self.project,
            &self.cache,
            &self.mapping,
            &self.modules,
            PACKAGE,
        )
    }
}

#[test]
fn measures_ordinary_and_split_producer_files_with_exact_archive_associations() {
    let f = Fixture::new();
    let captured = f.capture().unwrap();
    assert_eq!(captured.mapping.bytes(), 103);
    assert_eq!(captured.transport.package_version_sha256, PACKAGE);
    assert_eq!(captured.modules.len(), 2);
    assert_eq!(captured.modules[0].module, "Base.More");
    assert_eq!(captured.modules[0].lake_hash, "f3895c3972c02ecd");
    let more = &captured.modules[0];
    assert_eq!(more.producer_archive.path, ".lake/build/ir/Base/More.ltar");
    assert_eq!(more.producer_archive.bytes, 13);
    assert_eq!(
        more.producer_archive.sha256,
        qed_core::sha256_hex(b"split archive")
    );
    assert_eq!(
        more.producer_archive.sha256,
        captured.transport.archives[0].sha256
    );
    assert_eq!(
        more.parts.iter().map(|part| part.kind).collect::<Vec<_>>(),
        [
            PartKind::Olean,
            PartKind::OleanServer,
            PartKind::OleanPrivate,
            PartKind::IrSig,
            PartKind::Ir
        ]
    );
    assert_eq!(
        more.parts[1].file.path,
        ".lake/build/lib/lean/Base/More.olean.server"
    );
    assert_eq!(
        more.parts[1].file.sha256,
        qed_core::sha256_hex(b"olean.server")
    );
    assert_eq!(
        more.transport_files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        [
            ".lake/build/lib/lean/Base/More.ilean",
            ".lake/build/ir/Base/More.c",
            ".lake/build/lib/lean/Base/More.trace"
        ]
    );
    assert_eq!(
        more.transport_files[2].sha256,
        qed_core::sha256_hex(b"producer trace")
    );
    let core = &captured.modules[1];
    assert_eq!(core.module, "Base.Core");
    assert_eq!(core.parts.len(), 1);
    assert_eq!(core.parts[0].kind, PartKind::Olean);
    assert_eq!(core.producer_archive.bytes, 16);
    assert_eq!(
        core.producer_archive.sha256,
        captured.transport.archives[1].sha256
    );
    captured
        .transport
        .validate(PACKAGE, &captured.mapping)
        .unwrap();
}

#[test]
fn refuses_incomplete_or_ambiguous_archive_correspondence() {
    for case in 0..=5 {
        let mut fixture = Fixture::new();
        match case {
            0 => fs::remove_file(fixture.cache.join("artifacts/31ce6c3011abb679.ltar")).unwrap(),
            1 => fs::remove_file(fixture.project.join(".lake/build/ir/Base/Core.ltar")).unwrap(),
            2 => write(
                &fixture.project,
                ".lake/build/ir/Base/Core.ltar",
                b"ordinary changed",
            ),
            3 => write(
                &fixture.project,
                ".lake/build/ir/Base/Core.ltar",
                b"split archive",
            ),
            4 => {
                fixture.modules.pop();
            }
            5 => fixture.modules[1] = "Base.Core".into(),
            _ => unreachable!(),
        }
        assert!(fixture.capture().is_err(), "case {case}");
    }
}

#[test]
fn refuses_missing_required_producer_files_and_incomplete_split_parts() {
    for name in [
        ".lake/build/lib/lean/Base/Core.olean",
        ".lake/build/lib/lean/Base/Core.ilean",
        ".lake/build/lib/lean/Base/Core.trace",
        ".lake/build/ir/Base/Core.c",
        ".lake/build/lib/lean/Base/More.ir.sig",
    ] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.project.join(name)).unwrap();
        assert!(fixture.capture().is_err(), "{name}");
    }
}

#[test]
fn refuses_nonregular_or_unqualified_output_and_archive_size() {
    let f = Fixture::new();
    let archive = f.cache.join("artifacts/31ce6c3011abb679.ltar");
    fs::OpenOptions::new()
        .write(true)
        .open(archive)
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    assert!(
        f.capture()
            .unwrap_err()
            .to_string()
            .contains("file size outside the supported range")
    );
    let f = Fixture::new();
    let part = f.project.join(".lake/build/lib/lean/Base/Core.olean");
    fs::remove_file(&part).unwrap();
    fs::create_dir(&part).unwrap();
    assert!(f.capture().is_err());
}

#[test]
fn refuses_links_in_selected_roots_or_producer_files() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let file = f.project.join(".lake/build/lib/lean/Base/Core.olean");
    let original = f
        .project
        .join(".lake/build/lib/lean/Base/Core-original.olean");
    fs::rename(&file, &original).unwrap();
    symlink(&original, &file).unwrap();
    assert!(f.capture().is_err());

    let mut f = Fixture::new();
    let alias = f.cache.with_file_name("cache-alias");
    symlink(&f.cache, &alias).unwrap();
    f.cache = alias;
    assert!(f.capture().is_err());
}

#[test]
fn refuses_an_overlarge_module_list_or_invalid_package_digest() {
    let mut f = Fixture::new();
    assert!(capture(&f.project, &f.cache, &f.mapping, &f.modules, "not-a-digest").is_err());
    f.modules = (0..8193).map(|i| format!("Base.M{i}")).collect();
    assert!(
        f.capture()
            .unwrap_err()
            .to_string()
            .contains("module count outside the supported range")
    );
}
