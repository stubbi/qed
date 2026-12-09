//! Held, fixture-only exercise of the actual project verification pipeline.
//! It has no worker, registry, database or signing credentials. The output is a research artifact,
//! not a public QED verdict or an admitted library.

#[path = "generic_policy_profile/sandbox.rs"]
mod sandbox;
#[path = "generic_policy_profile/sealed.rs"]
mod sealed;

use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use qed_core::{
    blob::LocalBlobStore,
    run::{RunResult, StepVerdict},
};
use qed_verify::{
    env::{Environment, KernelInput, Reference},
    local::{Command, Outcome, Stage},
    pipeline::{self, Context, Executor, PrintObserver, RunOutput},
    spec::ProjectSpec,
};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const VERIFY: &str = "ghcr.io/stubbi/qed-verify@sha256:a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b";
const ENVIRONMENT: &str = "/opt/qed/environments/env-v4.33.1-core.json";
const BASE_PACKAGE: &str = "qed_generic_base";
const MODULE_A: &str = "QedDependencyA";
const MODULE_B: &str = "QedDependencyB";
const A: &str = r#"import Init
namespace QedDependencyA
def f (n : Nat) : Nat := n
theorem f_eq (n : Nat) : f n = n := rfl
end QedDependencyA
"#;
const B: &str = r#"import QedDependencyA
namespace QedDependencyB
theorem twice (n : Nat) : QedDependencyA.f (QedDependencyA.f n) = n :=
  (QedDependencyA.f_eq (QedDependencyA.f n)).trans (QedDependencyA.f_eq n)
end QedDependencyB
"#;

fn fresh_source(i: usize) -> String {
    format!(
        "import {MODULE_B}\ntheorem fresh{i} (n : Nat) : {MODULE_A}.f ({MODULE_A}.f ({MODULE_A}.f n)) = n :=\n  ({MODULE_A}.f_eq ({MODULE_A}.f ({MODULE_A}.f n))).trans ({MODULE_B}.twice n)\n"
    )
}

fn json(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Part {
    name: String,
    bytes: u64,
    sha256: String,
}

/// Scope deliberately restricted to ordinary single-part fixture modules; no general package
/// admission or multipart support is implied by this bench.
fn inventory(dir: &Path, names: &[&str]) -> Result<Vec<Part>> {
    ensure!(dir.canonicalize()? == dir, "linked fixture library");
    let expected = names
        .iter()
        .map(|n| format!("{n}.olean"))
        .collect::<BTreeSet<_>>();
    let mut parts = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF-8 module file"))?;
        let metadata = entry.metadata()?;
        ensure!(
            !entry.file_type()?.is_symlink() && !metadata.is_dir(),
            "unexpected fixture library link or directory"
        );
        if name.ends_with(".olean.hash") {
            continue;
        }
        if name.contains(".olean.") || name.ends_with(".ir") || name.ends_with(".ir.sig") {
            anyhow::bail!("fixture contains a split module: {name}");
        }
        if name.ends_with(".olean") {
            ensure!(
                expected.contains(&name)
                    && metadata.is_file()
                    && metadata.nlink() == 1
                    && metadata.len() > 0
                    && metadata.len() <= 2 << 30,
                "unexpected fixture module: {name}"
            );
            parts.push(Part {
                name,
                bytes: metadata.len(),
                sha256: pipeline::file_sha256(&entry.path())?,
            });
        }
    }
    parts.sort_by(|a, b| a.name.cmp(&b.name));
    ensure!(
        parts
            .iter()
            .map(|p| p.name.clone())
            .collect::<BTreeSet<_>>()
            == expected,
        "incomplete fixture module inventory"
    );
    Ok(parts)
}

/// The actual project pipeline marks dependency resolution networked even when every pin is
/// already provided. Only this exact offline fixture link command may enter the stricter adapter.
const LINK_SCRIPT: &str = "set -e; mkdir -p .lake/packages; for l in \"$@\"; do ln -sfn \"${l#*=}\" \".lake/packages/${l%%=*}\"; done; \
             lake env true";

struct LinkedProject<'a> {
    package: &'a sealed::Package,
    packages_dir: &'a Path,
    project: PathBuf,
    config: &'a LinkedConfig,
    linked: AtomicBool,
}

impl LinkedProject<'_> {
    fn check(&self) -> Result<()> {
        self.package.check()?;
        if self.linked.load(Ordering::SeqCst) {
            self.config.check(&self.project)?;
            let packages = self.project.join(".lake/packages");
            ensure!(
                packages.canonicalize()? == packages,
                "linked packages directory changed"
            );
            let mut entries = fs::read_dir(&packages)?;
            let entry = entries.next().context("missing linked dependency")??;
            ensure!(
                entries.next().is_none()
                    && entry.file_name() == BASE_PACKAGE
                    && entry.file_type()?.is_symlink()
                    && fs::read_link(entry.path())? == self.package.root,
                "the immutable dependency link changed"
            );
        }
        Ok(())
    }

    fn allow_offline_fetch(&self, cmd: &Command) -> Result<()> {
        ensure!(
            !self.linked.load(Ordering::SeqCst)
                && cmd.stage == Stage::Fetch
                && cmd.cwd == self.project
                && cmd.rw == [self.project.clone()]
                && cmd.ro.iter().any(|p| p == self.packages_dir)
                && cmd.argv
                    == [
                        "/bin/sh".to_string(),
                        "-c".into(),
                        LINK_SCRIPT.into(),
                        "fetch-dependencies".into(),
                        format!("{BASE_PACKAGE}={}", self.package.root.display())
                    ],
            "unexpected network-requested fixture command"
        );
        self.config.check(&self.project)?;
        Ok(())
    }
}

/// The exact ordinary A/B bytes must be identical at each base reader, not simply a matching
/// package name or a successful but unrelated base attestation.
struct Audited<'a> {
    executor: sandbox::Gvisor<'a>,
    library: PathBuf,
    names: &'a [&'a str],
    before_build: bool,
    expected: Mutex<Option<Vec<Part>>>,
    linked_project: Option<LinkedProject<'a>>,
}

impl Audited<'_> {
    fn check(&self) -> Result<()> {
        let expected = self
            .expected
            .lock()
            .map_err(|_| anyhow::anyhow!("fixture inventory lock"))?;
        if let Some(parts) = expected.as_ref() {
            if !self.before_build {
                ensure!(
                    fs::metadata(&self.library)?.permissions().mode() & 0o777 == 0o555,
                    "sealed base directory writable"
                );
                for part in parts {
                    ensure!(
                        fs::metadata(self.library.join(&part.name))?
                            .permissions()
                            .mode()
                            & 0o777
                            == 0o444,
                        "sealed base file writable"
                    );
                }
            }
            ensure!(
                &inventory(&self.library, self.names)? == parts,
                "fixture library inventory/bytes changed"
            );
        }
        if let Some(linked) = &self.linked_project {
            linked.check()?;
        }
        Ok(())
    }
    fn snapshot(&self) -> Result<Vec<Part>> {
        self.check()?;
        self.expected
            .lock()
            .map_err(|_| anyhow::anyhow!("fixture lock"))?
            .clone()
            .context("missing qualified fixture inventory")
    }
}

#[async_trait]
impl Executor for Audited<'_> {
    async fn run(&self, mut cmd: Command, log: mpsc::Sender<Vec<u8>>) -> Result<Outcome> {
        self.check()?;
        let build = cmd.stage == Stage::Build;
        let linked_fetch = if cmd.network {
            let link = self
                .linked_project
                .as_ref()
                .context("unexpected online fixture command")?;
            link.allow_offline_fetch(&cmd)?;
            // The real link/fetch command is unchanged. The hosted adapter never grants network.
            cmd.network = false;
            Some(link)
        } else {
            None
        };
        let outcome = self.executor.run(cmd, log).await?;
        if let Some(link) = linked_fetch
            && outcome.ok()
        {
            link.linked.store(true, Ordering::SeqCst);
        }
        if self.before_build && build && outcome.ok() {
            let mut expected = self
                .expected
                .lock()
                .map_err(|_| anyhow::anyhow!("fixture lock"))?;
            ensure!(expected.is_none(), "fixture unexpectedly rebuilt");
            *expected = Some(inventory(&self.library, self.names)?);
        }
        self.check()?;
        Ok(outcome)
    }
    fn sandbox(&self) -> String {
        self.executor.sandbox()
    }
    fn image(&self) -> String {
        self.executor.image()
    }
    fn host(&self) -> String {
        self.executor.host()
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    ensure!(
        output.status.success(),
        "fixture git: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn fixture_repo(path: &Path, env: &Environment) -> Result<ProjectSpec> {
    fs::create_dir(path)?;
    fs::write(path.join(format!("{MODULE_A}.lean")), A)?;
    fs::write(path.join(format!("{MODULE_B}.lean")), B)?;
    fs::write(path.join("lean-toolchain"), format!("{}\n", env.toolchain))?;
    fs::write(
        path.join("lakefile.toml"),
        format!(
            "name = \"qed_generic_base\"\ndefaultTargets = [\"{MODULE_A}\", \"{MODULE_B}\"]\n\n[[lean_lib]]\nname = \"{MODULE_A}\"\n\n[[lean_lib]]\nname = \"{MODULE_B}\"\n"
        ),
    )?;
    fs::write(
        path.join("lake-manifest.json"),
        r#"{"version":"1.2.0","fixedToolchain":false,"packagesDir":".lake/packages","packages":[],"name":"qed_generic_base","lakeDir":".lake"}"#,
    )?;
    commit_fixture(path, "generic-policy-base")
}

fn commit_fixture(path: &Path, name: &str) -> Result<ProjectSpec> {
    git(path, &["init", "--quiet"])?;
    git(path, &["add", "."])?;
    git(
        path,
        &[
            "-c",
            "user.name=QED research fixture",
            "-c",
            "user.email=fixture@invalid",
            "commit",
            "--quiet",
            "-m",
            "Generic dependency fixture",
        ],
    )?;
    let commit = git(path, &["rev-parse", "HEAD"])?;
    Ok(ProjectSpec {
        source: "research-fixture".into(),
        external_id: name.into(),
        repo: path.display().to_string(),
        commit,
        path: None,
        comparators: Vec::new(),
    })
}

struct LinkedConfig {
    files: Vec<(&'static str, Vec<u8>)>,
}

impl LinkedConfig {
    fn write(&self, path: &Path) -> Result<()> {
        for (name, bytes) in &self.files {
            fs::write(path.join(name), bytes)?;
        }
        Ok(())
    }
    fn check(&self, path: &Path) -> Result<()> {
        ensure!(path.canonicalize()? == path, "linked fixture project path");
        for (name, bytes) in &self.files {
            let full = path.join(name);
            ensure!(
                fs::symlink_metadata(&full)?.is_file()
                    && fs::metadata(&full)?.len() == bytes.len() as u64
                    && pipeline::file_sha256(&full)? == qed_core::sha256_hex(bytes),
                "fixture source pin changed: {name}"
            );
        }
        Ok(())
    }
}

fn linked_config(toolchain: &str, i: usize, original: &Path, commit: &str) -> Result<LinkedConfig> {
    let url = original.to_str().context("local fixture path")?;
    let lakefile = format!(
        "name = \"qed_generic_proof\"\ndefaultTargets = [\"Proof\"]\n\n[[require]]\nname = \"{BASE_PACKAGE}\"\ngit = {}\nrev = {}\n\n[[lean_lib]]\nname = \"Proof\"\n",
        serde_json::to_string(url)?,
        serde_json::to_string(commit)?
    );
    let manifest = serde_json::json!({
        "version":"1.2.0", "fixedToolchain":false, "packagesDir":".lake/packages", "name":"qed_generic_proof", "lakeDir":".lake",
        "packages":[{"url":url,"type":"git","subDir":null,"scope":"","rev":commit,"name":BASE_PACKAGE,
            "manifestFile":"lake-manifest.json","inputRev":commit,"inherited":false,"configFile":"lakefile.toml"}]
    });
    Ok(LinkedConfig {
        files: vec![
            ("Proof.lean", fresh_source(i).into_bytes()),
            ("lean-toolchain", format!("{toolchain}\n").into_bytes()),
            ("lakefile.toml", lakefile.into_bytes()),
            ("lake-manifest.json", serde_json::to_vec(&manifest)?),
        ],
    })
}

async fn no_build_base(
    executor: &sandbox::Gvisor<'_>,
    env: &Environment,
    package: &sealed::Package,
    packages_dir: &Path,
    report: &Path,
) -> Result<()> {
    package.check()?;
    let mut ro = env.mounts();
    ro.push(packages_dir.to_path_buf());
    let cmd = Command {
        argv: vec![
            env.toolchain_dir.join("bin/lake").display().to_string(),
            "--no-cache".into(),
            "--no-build".into(),
            "build".into(),
        ],
        env: vec![
            (
                "PATH".into(),
                format!("{}/bin:/usr/bin:/bin", env.toolchain_dir.display()),
            ),
            ("LEAN_PATH".into(), env.lean_path(&[], &[])),
            (
                "LEAN_SYSROOT".into(),
                env.toolchain_dir.display().to_string(),
            ),
            ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
            ("LANG".into(), "C.UTF-8".into()),
        ],
        cwd: package.root.clone(),
        ro,
        timeout: Duration::from_secs(120),
        max_file_bytes: 1 << 20,
        ..Default::default()
    };
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(16);
    let drain = async {
        let mut bytes = Vec::new();
        while let Some(chunk) = rx.recv().await {
            bytes.extend(chunk);
        }
        bytes
    };
    let (out, bytes) = tokio::join!(executor.run(cmd, tx), drain);
    fs::write(report.join("base-no-build.log"), bytes)?;
    let out = out?;
    json(
        &report.join("base-no-build.json"),
        &serde_json::json!({"exit_code":out.exit_code,"timed_out":out.timed_out,"wall_ms":out.wall_ms,"cpu_ms":out.cpu_ms,"peak_memory_bytes":out.peak_memory_bytes}),
    )?;
    ensure!(
        out.ok() && out.out_of_memory.is_none(),
        "the exact immutable base failed Lake no-build"
    );
    package.check()?;
    Ok(())
}

fn hosted() -> Result<()> {
    for (k, v) in [
        ("GITHUB_ACTIONS", "true"),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_REPOSITORY", "stubbi/qed"),
        ("QED_GENERIC_POLICY_RESEARCH", "1"),
    ] {
        ensure!(
            std::env::var(k).as_deref() == Ok(v),
            "held fixture research requires an explicitly enabled hosted PR job"
        );
    }
    ensure!(cfg!(target_os = "linux"), "hosted profiling is Linux only");
    Ok(())
}

fn validate_profile(env: &Environment) -> Result<()> {
    ensure!(
        env.id == "v4.33.1-core"
            && env.toolchain == "leanprover/lean4:v4.33.1"
            && env.lean_path.is_empty()
            && env.packages.is_empty()
            && env.module_check.is_some()
            && env
                .kernels
                .iter()
                .filter(|k| k.counts && k.input == KernelInput::Fresh)
                .count()
                == 2
            && env
                .kernels
                .iter()
                .filter(|k| !k.counts && k.input == KernelInput::Export)
                .count()
                == 5
            && env.kernels.len() == 7,
        "signed core fixture profile differs"
    );
    env.check_one_dir_per_root()?;
    Ok(())
}

/// An ordinary valid fixture must reach all configured steps. Advisory rejection is a valid
/// completed replay result (cross-version built-ins); advisory fault/skip is incomplete.
fn qualify(out: &RunOutput, env: &Environment, expected_theorems: &[&str]) -> Result<()> {
    let a = &out.attestation;
    ensure!(
        a.check_seal() && a.claim.result == RunResult::Pass && !a.claim.conditional,
        "fixture policy or attestation failed"
    );
    for name in [
        "build:project",
        "check:modules",
        "export:project",
        "analyze",
        "seal",
    ] {
        ensure!(
            a.steps
                .iter()
                .any(|s| s.name == name && s.counts && s.verdict == StepVerdict::Ok),
            "missing successful {name}"
        );
    }
    for k in &env.kernels {
        let name = format!("kernel:{}", k.name);
        let step = a
            .steps
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("missing {name}"))?;
        let input = match k.input {
            KernelInput::Fresh => "fresh",
            KernelInput::Module => "module",
            KernelInput::Export => "export",
        };
        ensure!(
            step.counts == k.counts
                && step.sandbox == "research:docker:runsc"
                && step.image == VERIFY
                && step.exit_code.is_some()
                && step
                    .outputs
                    .get("input")
                    .and_then(serde_json::Value::as_str)
                    == Some(input)
                && (step.verdict == StepVerdict::Ok
                    || !k.counts && step.verdict == StepVerdict::Rejected),
            "incomplete configured replay: {name}"
        );
    }
    ensure!(
        a.evidence.exports.len() == 1
            && a.evidence.reference_constants > 0
            && a.evidence.declarations.count > 0,
        "missing export/reference evidence"
    );
    for name in expected_theorems {
        let d = out
            .declarations
            .iter()
            .find(|d| d.hashes.name == *name)
            .with_context(|| format!("missing listed theorem {name}"))?;
        ensure!(
            d.hashes.kind == "theorem"
                && !d.sorry_in_proof
                && !d.sorry_in_statement
                && d.hashes.axioms.is_empty(),
            "unexpected assumptions for {name}"
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct Trial<'a> {
    profile: &'a str,
    profile_sha256: String,
    base_coverage_sha256: Option<&'a str>,
    wall_ms: u64,
    attestation: &'a qed_core::attestation::Attestation,
    declarations: Vec<&'a qed_core::witness::DeclarationHashes>,
}

struct Bench<'a> {
    reference: &'a Reference,
    reference_sha256: &'a str,
    blobs: &'a LocalBlobStore,
}

async fn run(
    bench: &Bench<'_>,
    env: &Environment,
    executor: &dyn Executor,
    work: &Path,
    spec: &ProjectSpec,
    report: &Path,
    base_coverage_sha256: Option<&str>,
) -> Result<RunOutput> {
    let context = Context {
        env,
        reference: bench.reference,
        reference_sha256: bench.reference_sha256.into(),
        executor,
        blobs: bench.blobs,
        observer: &PrintObserver,
        work: work.to_path_buf(),
        run_id: uuid::Uuid::new_v4().to_string(),
        runner: "research-fixture-only".into(),
        operated_by: "hosted-research".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        modules: None,
    };
    let started = Instant::now();
    let out = pipeline::run_project(&context, spec).await?;
    json(
        report,
        &Trial {
            profile: &env.kernel_profile,
            profile_sha256: qed_core::canonical::sha256_of_serializable(env)?,
            base_coverage_sha256,
            wall_ms: started.elapsed().as_millis() as u64,
            attestation: &out.attestation,
            declarations: out.declarations.iter().map(|d| &d.hashes).collect(),
        },
    )?;
    Ok(out)
}

fn require_same(full: &RunOutput, delta: &RunOutput) -> Result<()> {
    let f = &full.attestation;
    let d = &delta.attestation;
    ensure!(
        f.subject == d.subject
            && f.evidence == d.evidence
            && f.claim.axioms == d.claim.axioms
            && f.claim.kernels == d.claim.kernels
            && full
                .declarations
                .iter()
                .map(|d| (&d.hashes, &d.value_sha256))
                .eq(delta
                    .declarations
                    .iter()
                    .map(|d| (&d.hashes, &d.value_sha256))),
        "full and module policy evidence differs"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    hosted()?;
    let args: Vec<_> = std::env::args().collect();
    ensure!(
        args.len() == 4,
        "usage: generic_policy_profile RUN_PARENT REPORT VERIFIED_IMAGE_ID"
    );
    let parent = PathBuf::from(&args[1]).canonicalize()?;
    let report = PathBuf::from(&args[2]).canonicalize()?;
    let image_id = &args[3];
    ensure!(
        parent.starts_with("/var/tmp")
            && parent != Path::new("/var/tmp")
            && report != parent
            && image_id.starts_with("sha256:")
            && image_id.len() == 71,
        "unexpected scratch or image identity"
    );
    // This is the unprivileged GitHub runner's own uid/gid, not root. Every tool step still drops
    // capabilities, has a private namespace, RO root, precise mounts and no network.
    // SAFETY: these POSIX calls take no pointer arguments and only read process identity.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    ensure!(uid != 0 && gid != 0, "refuse root runner");
    let temp = tempfile::tempdir_in(parent)?;
    let root = temp.path();
    let core = Environment::load(Path::new(ENVIRONMENT))?;
    validate_profile(&core)?;
    let (reference, reference_sha256) = Reference::load(&core.reference)?;
    let image_reads = core.mounts().into_iter().collect::<BTreeSet<_>>();
    ensure!(
        image_reads.iter().all(|p| p.starts_with("/opt")),
        "unexpected image mount"
    );
    json(&report.join("core-profile.json"), &core)?;
    let blobs = LocalBlobStore::new(report.join("blobs"));
    let bench = Bench {
        reference: &reference,
        reference_sha256: &reference_sha256,
        blobs: &blobs,
    };
    let repo = root.join("git-base");
    let base_project = fixture_repo(&repo, &core)?;
    let base_work = root.join("base-run");
    fs::create_dir(&base_work)?;
    let library = base_work.join("fetch-tmp/src/.lake/build/lib/lean");
    let base = Audited {
        executor: sandbox::Gvisor {
            image: VERIFY,
            image_id,
            run: &base_work,
            fixture_reads: BTreeSet::from([repo.clone()]),
            image_reads: image_reads.clone(),
            uid,
            gid,
            failed: AtomicBool::new(false),
        },
        library: library.clone(),
        names: &[MODULE_A, MODULE_B],
        before_build: true,
        expected: Mutex::new(None),
        linked_project: None,
    };
    let result = run(
        &bench,
        &core,
        &base,
        &base_work,
        &base_project,
        &report.join("base-attestation.json"),
        None,
    )
    .await?;
    qualify(
        &result,
        &core,
        &["QedDependencyA.f_eq", "QedDependencyB.twice"],
    )?;
    let parts = base.snapshot()?;
    // Preserve source and every Lake output/trace/hash file from the exact checked checkout.
    let checkout = base_work.join("fetch-tmp/src");
    ensure!(
        git(&checkout, &["rev-parse", "HEAD"])? == base_project.commit,
        "base source commit changed"
    );
    git(&checkout, &["diff", "--exit-code", "HEAD", "--"])?;
    let packages_dir = root.join("immutable-packages");
    fs::create_dir(&packages_dir)?;
    let sealed = sealed::Package::copy(&checkout, packages_dir.join(BASE_PACKAGE))?;
    let sealed_lib = sealed.root.join(".lake/build/lib/lean");
    ensure!(
        inventory(&sealed_lib, &[MODULE_A, MODULE_B])? == parts,
        "sealed base modules differ"
    );
    let preflight_work = root.join("base-no-build");
    fs::create_dir(&preflight_work)?;
    let preflight = sandbox::Gvisor {
        image: VERIFY,
        image_id,
        run: &preflight_work,
        fixture_reads: BTreeSet::from([packages_dir.clone()]),
        image_reads: image_reads.clone(),
        uid,
        gid,
        failed: AtomicBool::new(false),
    };
    json(&report.join("base-package-tree.json"), &sealed.inventory)?;
    no_build_base(&preflight, &core, &sealed, &packages_dir, &report).await?;
    let sealed_tree_sha256 = qed_core::canonical::sha256_of_serializable(&sealed.inventory)?;
    let coverage = serde_json::json!({
        "research_only": true,
        "base_attestation_sha256": result.attestation.attestation_sha256,
        "base_subject": result.attestation.subject,
        "image": VERIFY,
        "image_id": image_id,
        "reference_sha256": reference_sha256,
        "modules": parts,
        "lake_package": {"name": BASE_PACKAGE, "source_url":base_project.repo,"commit":base_project.commit,"tree_sha256":sealed_tree_sha256},
        "ordered_edges": [[MODULE_A, "Init"], [MODULE_B, MODULE_A]],
    });
    let base_coverage_sha256 = qed_core::canonical::sha256_of(&coverage)?;
    json(&report.join("base-coverage.json"), &coverage)?;
    json(
        &report.join("base-coverage-digest.json"),
        &serde_json::json!({"sha256": base_coverage_sha256}),
    )?;
    let mut full = core.clone();
    full.id = "v4.33.1-research-immutable-fixture-fresh".into();
    full.packages
        .insert(BASE_PACKAGE.into(), base_project.commit.clone());
    full.packages_dir = Some(packages_dir.clone());
    full.read_only.push(sealed_lib.clone());
    // The native pipeline adds the linked dependency's library to env_libs. Do not duplicate it
    // in lean_path. Check its one-directory roots against the toolchain explicitly here.
    let mut root_check = full.clone();
    root_check.lean_path.push(sealed_lib.clone());
    root_check.check_one_dir_per_root()?;
    full.roots.extend([MODULE_A.into(), MODULE_B.into()]);
    full.check_one_dir_per_root()?;
    let mut delta = full.clone();
    delta.id = "v4.33.1-research-immutable-fixture-module".into();
    (delta.kernel_profile, delta.kernels) = full.library_profile()?;
    json(&report.join("full-profile.json"), &full)?;
    json(&report.join("delta-profile.json"), &delta)?;
    for i in 0..2 {
        let config = linked_config(&core.toolchain, i, &repo, &base_project.commit)?;
        let c_repo = root.join(format!("git-c-{i}"));
        fs::create_dir(&c_repo)?;
        config.write(&c_repo)?;
        let spec = commit_fixture(&c_repo, &format!("generic-policy-c-{i}"))?;
        let name = format!("fresh{i}");
        let mut outputs = Vec::new();
        // Alternate order to reduce a systematic page-cache advantage. Both builds are fresh.
        let modes = if i % 2 == 0 {
            [("full", &full), ("delta", &delta)]
        } else {
            [("delta", &delta), ("full", &full)]
        };
        for (mode, env) in modes {
            let work = root.join(format!("{i}-{mode}"));
            fs::create_dir(&work)?;
            let audited = Audited {
                executor: sandbox::Gvisor {
                    image: VERIFY,
                    image_id,
                    run: &work,
                    fixture_reads: BTreeSet::from([
                        c_repo.clone(),
                        packages_dir.clone(),
                        sealed_lib.clone(),
                    ]),
                    image_reads: image_reads.clone(),
                    uid,
                    gid,
                    failed: AtomicBool::new(false),
                },
                library: sealed_lib.clone(),
                names: &[MODULE_A, MODULE_B],
                before_build: false,
                expected: Mutex::new(Some(parts.clone())),
                linked_project: Some(LinkedProject {
                    package: &sealed,
                    packages_dir: &packages_dir,
                    project: work.join("fetch-tmp/src"),
                    config: &config,
                    linked: AtomicBool::new(false),
                }),
            };
            let out = run(
                &bench,
                env,
                &audited,
                &work,
                &spec,
                &report.join(format!("{i}-{mode}.json")),
                Some(&base_coverage_sha256),
            )
            .await?;
            audited.check()?;
            qualify(&out, env, &[&name])?;
            let fetch = out
                .attestation
                .steps
                .iter()
                .find(|s| s.name == "fetch:dependencies")
                .context("missing linked dependency fetch")?;
            ensure!(
                fetch.counts
                    && fetch.verdict == StepVerdict::Ok
                    && fetch.outputs.get("from_environment")
                        == Some(&serde_json::json!([BASE_PACKAGE]))
                    && fetch.outputs.get("packages")
                        == Some(
                            &serde_json::json!([{"name":BASE_PACKAGE,"rev":base_project.commit,"url":base_project.repo}])
                        ),
                "trial did not use the exact declared environment dependency"
            );
            ensure!(
                audited
                    .linked_project
                    .as_ref()
                    .is_some_and(|p| p.linked.load(Ordering::SeqCst)),
                "missing linked dependency check"
            );
            outputs.push((
                out,
                inventory(&work.join("fetch-tmp/src/.lake/build/lib/lean"), &["Proof"])?,
            ));
        }
        require_same(&outputs[0].0, &outputs[1].0)?;
        ensure!(
            outputs[0].1 == outputs[1].1,
            "fresh source compiled to differing module bytes"
        );
        json(
            &report.join(format!("matched-{i}.json")),
            &serde_json::json!({
                "research_only": true,
                "base_coverage_sha256": base_coverage_sha256,
                "attestations": [outputs[0].0.attestation.attestation_sha256, outputs[1].0.attestation.attestation_sha256],
                "exact_fresh_module_inventory": outputs[0].1,
            }),
        )?;
    }
    // The directory stays RO until no proof process remains. Restore only owner write permission
    // for cleanup of the private experiment's temporary copy.
    sealed.check()?;
    sealed.cleanup_permissions()?;
    json(
        &report.join("completed.json"),
        &serde_json::json!({
            "research_only": true, "qualified_base": true, "matched_source_pairs": 2,
            "public_verdict": false, "registry_admission": false, "production_latency": false,
        }),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_single_part_inventory() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().canonicalize()?;
        fs::write(dir.join("A.olean"), b"bytes")?;
        fs::write(dir.join("B.olean"), b"other")?;
        let before = inventory(&dir, &["A", "B"])?;
        fs::write(dir.join("A.olean"), b"different")?;
        assert_ne!(before, inventory(&dir, &["A", "B"])?);
        fs::write(dir.join("B.olean.private"), b"extra")?;
        assert!(inventory(&dir, &["A", "B"]).is_err());
        Ok(())
    }

    #[test]
    fn matched_source_repetitions_are_distinct() {
        assert!(fresh_source(0).starts_with("import QedDependencyB\n"));
        assert_ne!(fresh_source(0), fresh_source(1));
    }
}

#[cfg(test)]
mod linked_tests {
    use super::*;

    #[test]
    fn linked_dependency_config_pins_source_commit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dep = root.path().join("git-base");
        let checkout = root.path().join("git-c");
        let commit = "0123456789012345678901234567890123456789";
        let config = linked_config("leanprover/lean4:v4.33.1", 0, &dep, commit)?;
        fs::create_dir(&checkout)?;
        config.write(&checkout)?;
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(checkout.join("lake-manifest.json"))?)?;
        assert_eq!(manifest["packages"][0]["name"], BASE_PACKAGE);
        assert_eq!(manifest["packages"][0]["rev"], commit);
        assert_eq!(
            manifest["packages"][0]["url"],
            dep.to_str().context("path")?
        );
        assert!(fs::read_to_string(checkout.join("lakefile.toml"))?.contains("[[require]]"));
        assert!(
            fs::read_to_string(checkout.join("Proof.lean"))?.starts_with("import QedDependencyB")
        );
        Ok(())
    }
    #[test]
    fn linked_fixture_only_accepts_actual_offline_link_command_and_unchanged_pin() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let source = root.join("source");
        fs::create_dir(&source)?;
        fs::write(source.join("readme"), b"ordinary fixture")?;
        let packages_dir = root.join("packages");
        fs::create_dir(&packages_dir)?;
        let package = sealed::Package::copy(&source, packages_dir.join(BASE_PACKAGE))?;
        let project = root.join("project");
        fs::create_dir(&project)?;
        let config = linked_config(
            "leanprover/lean4:v4.33.1",
            0,
            &source,
            "0123456789012345678901234567890123456789",
        )?;
        config.write(&project)?;
        let linked = LinkedProject {
            package: &package,
            packages_dir: &packages_dir,
            project: project.clone(),
            config: &config,
            linked: AtomicBool::new(false),
        };
        linked.check()?;
        let mut cmd = Command {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                LINK_SCRIPT.into(),
                "fetch-dependencies".into(),
                format!("{BASE_PACKAGE}={}", package.root.display()),
            ],
            cwd: project.clone(),
            ro: vec![packages_dir.clone()],
            rw: vec![project.clone()],
            network: true,
            stage: Stage::Fetch,
            ..Default::default()
        };
        linked.allow_offline_fetch(&cmd)?;
        cmd.argv.push("extra".into());
        assert!(linked.allow_offline_fetch(&cmd).is_err());
        fs::create_dir_all(project.join(".lake/packages"))?;
        std::os::unix::fs::symlink(
            &package.root,
            project.join(".lake/packages").join(BASE_PACKAGE),
        )?;
        linked.linked.store(true, Ordering::SeqCst);
        linked.check()?;
        fs::write(
            project.join("Proof.lean"),
            b"theorem ordinary : True := trivial",
        )?;
        assert!(linked.check().is_err());
        package.cleanup_permissions()?;
        Ok(())
    }
}
