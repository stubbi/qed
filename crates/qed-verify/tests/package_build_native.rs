//! Optional native qualification of the stock Lake command plan. This is not
//! the QED executor or a gVisor, Linux, package admission or replay check.
#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use qed_verify::{local, package_build::PackageBuildPlan};
use serde_json::{Value, json};

const TOOLCHAIN: &str = "leanprover/lean4:v4.33.1\n";
const SANDBOX: &str = "/usr/bin/sandbox-exec";
const TIMEOUT: Duration = Duration::from_secs(120);

fn fresh_run(root: &Path, name: &str) -> PathBuf {
    let run = root.join(name);
    for dir in [
        "source/.lake/build",
        "source/.lake/config",
        "source/.lake/packages",
        "dependencies",
        "lake-cache",
        "control",
        "home",
        "tmp",
    ] {
        fs::create_dir_all(run.join(dir)).unwrap();
    }
    fs::write(run.join("control/lake-config.toml"), b"").unwrap();
    fs::write(run.join("source/lean-toolchain"), TOOLCHAIN).unwrap();
    run
}

fn manifest(name: &str, packages: Vec<Value>) -> Value {
    json!({
        "version": "1.2.0",
        "packagesDir": ".lake/packages",
        "packages": packages,
        "name": name,
        "lakeDir": ".lake",
        "fixedToolchain": false,
    })
}

fn base_source(run: &Path) {
    let source = run.join("source");
    fs::create_dir(source.join("Base")).unwrap();
    fs::write(
        source.join("Base/Core.lean"),
        "namespace Base\ntheorem zero_add (n : Nat) : 0 + n = n := Nat.zero_add n\nend Base\n",
    )
    .unwrap();
    fs::write(
        source.join("lakefile.toml"),
        "name = \"base\"\ndefaultTargets = [\"Base\"]\n[[lean_lib]]\nname = \"Base\"\nglobs = [\"Base.+\"]\n",
    )
    .unwrap();
    fs::write(
        source.join("lake-manifest.json"),
        serde_json::to_vec(&manifest("base", vec![])).unwrap(),
    )
    .unwrap();
}

fn mid_source(run: &Path, dependency: &str) -> String {
    let source = run.join("source");
    fs::create_dir(source.join("Mid")).unwrap();
    fs::write(
        source.join("Mid/Core.lean"),
        "import Base.Core\ntheorem mid_add (n : Nat) : 0 + n = n := Base.zero_add n\n",
    )
    .unwrap();
    // Prospective source identity. The fixture never fetches this fictitious
    // source: the generated path entry is the selected dependency mount.
    let revision = "a".repeat(40);
    let url = "https://example.invalid/qed-fixture/base";
    fs::write(
        source.join("lakefile.toml"),
        format!("name = \"mid\"\ndefaultTargets = [\"Mid\"]\n[[require]]\nname = \"base\"\ngit = \"{url}\"\nrev = \"{revision}\"\n[[lean_lib]]\nname = \"Mid\"\nglobs = [\"Mid.+\"]\n"),
    )
    .unwrap();
    let git = json!({
        "type": "git", "name": "base", "scope": "", "inherited": false,
        "configFile": "lakefile.toml", "manifestFile": "lake-manifest.json",
        "url": url, "rev": revision, "inputRev": revision, "subDir": null,
    });
    fs::write(
        source.join("lake-manifest.json"),
        serde_json::to_vec(&manifest("mid", vec![git])).unwrap(),
    )
    .unwrap();
    let path = json!({
        "type": "path", "name": "base", "scope": "", "inherited": false,
        "configFile": "lakefile.toml", "manifestFile": "lake-manifest.json",
        "dir": format!("../dependencies/{dependency}"),
    });
    let bytes = serde_json::to_vec(&manifest("mid", vec![path])).unwrap();
    fs::write(run.join("control/lake-packages.json"), &bytes).unwrap();
    qed_core::sha256_hex(&bytes)
}

/// A new private tree, never hard links to the first run or immutable store.
fn copy_tree(from: &Path, to: &Path) {
    assert!(from.symlink_metadata().unwrap().is_dir());
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            assert!(entry.file_type().unwrap().is_file());
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    mode: u32,
    mtime: i64,
    mtime_nsec: i64,
    sha256: Option<String>,
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn walk(root: &Path, path: &Path, result: &mut BTreeMap<PathBuf, Entry>) {
        let metadata = path.symlink_metadata().unwrap();
        let sha256 = if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(root, &entry.unwrap().path(), result);
            }
            None
        } else {
            assert!(metadata.is_file());
            Some(qed_core::sha256_hex(&fs::read(path).unwrap()))
        };
        result.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            Entry {
                mode: metadata.mode(),
                mtime: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
                sha256,
            },
        );
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut result);
    result
}

fn profile(plan: &local::Command) -> String {
    assert!(!plan.network);
    let mut profile =
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write*)\n".to_string();
    for dir in plan.rw.iter().chain(&plan.scratch) {
        assert_eq!(dir.canonicalize().unwrap(), *dir);
        profile.push_str(&format!(
            "(allow file-write* (subpath {}))\n",
            serde_json::to_string(dir.to_str().unwrap()).unwrap()
        ));
    }
    profile
}

fn build(plan: &PackageBuildPlan, log: &Path) -> String {
    let command = plan.command();
    let file = fs::File::create(log).unwrap();
    let start = Instant::now();
    let mut process = Command::new(SANDBOX)
        .args(["-p", &profile(command)])
        .args(&command.argv)
        .current_dir(&command.cwd)
        .env_clear()
        .envs(command.env.iter().map(|(k, v)| (k, v)))
        .stdout(Stdio::from(file.try_clone().unwrap()))
        .stderr(Stdio::from(file))
        .spawn()
        .unwrap();
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > command.timeout {
            process.kill().unwrap();
            process.wait().unwrap();
            panic!("native Lake fixture exceeded its build deadline");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = fs::read_to_string(log).unwrap();
    assert!(status.success(), "{status}:\n{output}");
    eprintln!(
        "native fixture build {:.3}s\n{output}",
        start.elapsed().as_secs_f64()
    );
    output
}

fn map_rows(path: &Path) -> Vec<[String; 2]> {
    let bytes = fs::read_to_string(path).unwrap();
    let mut lines = bytes.lines();
    let _: String = serde_json::from_str(lines.next().unwrap()).unwrap();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn native_mid_build_uses_frozen_base_and_fresh_cache_map() {
    let Some(path) = std::env::var_os("QED_NATIVE_LEAN") else {
        eprintln!("QED_NATIVE_LEAN not set; skipped native stock Lake test");
        return;
    };
    let toolchain = PathBuf::from(path).canonicalize().unwrap();
    let version = Command::new(SANDBOX)
        .args([
            "-p",
            "(version 1)(allow default)(deny network*)(deny file-write*)",
        ])
        .arg(toolchain.join("bin/lean"))
        .arg("--version")
        .env_clear()
        .output()
        .unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap();
    assert!(version.starts_with("Lean (version 4.33.1, "), "{version}");

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let base = fresh_run(&root, "base");
    base_source(&base);
    let base_plan = PackageBuildPlan::prepare(&base, &toolchain, &[], None, TIMEOUT).unwrap();
    assert!(build(&base_plan, &root.join("base.log")).contains("Built Base.Core"));
    let old_rows = map_rows(base_plan.mapping_path());
    assert_eq!(old_rows.len(), 1);
    let original_cache = snapshot(&base.join("lake-cache"));

    let mid = fresh_run(&root, "mid");
    // This synthetic dependency locator names the test's prepared tree; this
    // test does not construct or qualify a QED package manifest.
    let manifest = "c".repeat(64);
    let staged = mid.join("dependencies").join(&manifest);
    copy_tree(&base.join("source"), &staged);
    let immutable = snapshot(&staged);
    copy_tree(
        &base.join("lake-cache/artifacts"),
        &mid.join("lake-cache/artifacts"),
    );
    copy_tree(
        &base.join("lake-cache/outputs"),
        &mid.join("lake-cache/outputs"),
    );
    assert!(!mid.join("lake-cache/mappings.jsonl").exists());
    let overrides = mid_source(&mid, &manifest);
    let plan = PackageBuildPlan::prepare(&mid, &toolchain, &[manifest], Some(&overrides), TIMEOUT)
        .unwrap();
    assert!(plan.command().ro.contains(&mid.join("dependencies")));
    assert!(
        plan.command()
            .rw
            .iter()
            .chain(&plan.command().scratch)
            .all(|p| !staged.starts_with(p))
    );
    let olean = staged.join(".lake/build/lib/lean/Base/Core.olean");
    let sidecar = olean.with_extension("olean.hash");
    let old_olean = qed_core::sha256_hex(&fs::read(&olean).unwrap());
    let old_hash = fs::read(&sidecar).unwrap();
    let output = build(&plan, &root.join("mid.log"));
    assert!(output.contains("Built Mid.Core"));
    assert!(!output.contains("Built Base.Core"));

    let setup: Value = serde_json::from_slice(
        &fs::read(mid.join("source/.lake/build/ir/Mid/Core.setup.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        setup["importArts"]["Base.Core"],
        json!([[olean.to_str().unwrap()]])
    );
    assert!(
        mid.join("source/.lake/build/lib/lean/Mid/Core.olean")
            .is_file()
    );
    assert!(
        !mid.join("source/.lake/build/lib/lean/Base/Core.olean")
            .exists()
    );
    assert_eq!(snapshot(&staged), immutable);
    assert_eq!(qed_core::sha256_hex(&fs::read(&olean).unwrap()), old_olean);
    assert_eq!(fs::read(sidecar).unwrap(), old_hash);
    assert_eq!(snapshot(&base.join("lake-cache")), original_cache);

    let rows = map_rows(plan.mapping_path());
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0], old_rows[0]);
    assert!(
        mid.join("lake-cache/outputs/mid")
            .join(format!("{}.json", rows[0][0]))
            .is_file()
    );
    assert!(mid.join("lake-cache/artifacts").join(&rows[0][1]).is_file());
}
