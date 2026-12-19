use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, ensure};
use qed_source::Revision;

const TOOLCHAIN: &str = "leanprover/lean4:v4.36.0";
const PROOF: &str = "theorem exampleProof : True := by trivial\n";

fn qed() -> Command {
    Command::new(env!("CARGO_BIN_EXE_qed"))
}

fn checked(output: Output) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn project(directory: &Path, proof: &str) -> Result<()> {
    fs::write(directory.join("lean-toolchain"), format!("{TOOLCHAIN}\n"))?;
    fs::write(directory.join("Proof.lean"), proof)?;
    Ok(())
}

fn commit(directory: &Path) -> Result<()> {
    let git = |args: &[&str]| {
        checked(
            Command::new("git")
                .arg("-C")
                .arg(directory)
                .args(args)
                .output()?,
        )
    };
    git(&["init", "--quiet"])?;
    git(&["add", "--", "."])?;
    git(&[
        "-c",
        "user.name=QED test",
        "-c",
        "user.email=qed@example.test",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--quiet",
        "-m",
        "Add proof",
    ])?;
    Ok(())
}

#[test]
fn snapshots_and_restores_without_git() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("input");
    fs::create_dir(&input)?;
    project(&input, PROOF)?;
    let snapshot = checked(
        qed()
            .arg("snapshot")
            .arg(input.join("Proof.lean"))
            .args([
                "--paper",
                "https://arxiv.org/abs/1234.56789v2",
                "--result",
                "Lemma 2",
            ])
            .output()?,
    )?;
    let revision_file = temp.path().join("revision.json");
    fs::write(&revision_file, &snapshot)?;
    let revision = Revision::read(&*snapshot)?;
    assert_eq!(revision.toolchain(), TOOLCHAIN);
    assert_eq!(revision.lean(), PROOF);
    let destination = temp.path().join("download");
    checked(
        qed()
            .arg("restore")
            .arg(&revision_file)
            .arg(&destination)
            .output()?,
    )?;
    assert_eq!(fs::read_to_string(destination.join("Proof.lean"))?, PROOF);
    assert_eq!(
        fs::read_to_string(destination.join("lean-toolchain"))?,
        format!("{TOOLCHAIN}\n")
    );
    assert!(!destination.join(".git").exists());
    assert!(
        !qed()
            .arg("restore")
            .arg(&revision_file)
            .arg(&destination)
            .output()?
            .status
            .success()
    );
    Ok(())
}

#[test]
fn imports_the_selected_repository_and_its_committed_source() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let wanted = temp.path().join("wanted");
    let other = temp.path().join("other");
    for dir in [&wanted, &other] {
        fs::create_dir(dir)?;
    }
    project(&wanted, "theorem rootProof : True := by trivial\n")?;
    project(&other, "theorem otherProof : True := by trivial\n")?;
    let nested = wanted.join("research");
    fs::create_dir(&nested)?;
    const NESTED_TOOLCHAIN: &str = "leanprover/lean4:v4.33.1";
    fs::write(
        nested.join("lean-toolchain"),
        format!("{NESTED_TOOLCHAIN}\n"),
    )?;
    fs::write(nested.join("Proof.lean"), PROOF)?;
    commit(&wanted)?;
    commit(&other)?;
    fs::write(nested.join("Proof.lean"), "working tree change")?;
    let imported = checked(
        qed()
            .arg("import")
            .arg(&wanted)
            .args(["--file", "research/Proof.lean"])
            .env("GIT_DIR", other.join(".git"))
            .env("GIT_WORK_TREE", &other)
            .output()?,
    )?;
    let revision = Revision::read(&*imported)?;
    assert_eq!(revision.lean(), PROOF);
    assert_eq!(revision.toolchain(), NESTED_TOOLCHAIN);
    Ok(())
}

#[test]
fn saves_a_nested_file_and_preserves_an_existing_output() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path();
    project(root, PROOF)?;
    let nested = root.join("nested");
    fs::create_dir(&nested)?;
    let proof = nested.join("Original.lean");
    fs::write(&proof, PROOF)?;
    let revision_path = root.join("my proof.qed.json");
    let snapshot = || {
        qed()
            .arg("snapshot")
            .arg(&proof)
            .arg("-o")
            .arg(&revision_path)
            .output()
    };
    let saved = snapshot()?;
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    assert!(saved.stdout.is_empty());
    assert!(String::from_utf8_lossy(&saved.stderr).contains("Saved revision"));
    let bytes = fs::read(&revision_path)?;
    let revision = Revision::read(&*bytes)?;
    assert_eq!(revision.toolchain(), TOOLCHAIN);
    assert_eq!(revision.lean(), PROOF);

    fs::write(&proof, "theorem otherProof : True := by trivial\n")?;
    let duplicate = snapshot()?;
    assert!(!duplicate.status.success());
    assert!(duplicate.stdout.is_empty());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("choose a new output file"));
    assert_eq!(fs::read(&revision_path)?, bytes);
    Ok(())
}

#[test]
fn restores_a_revision_from_standard_input() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let destination = temporary.path().join("restored");
    let revision = Revision::new(TOOLCHAIN.into(), PROOF.into(), None)?;
    let mut command = qed()
        .arg("restore")
        .arg("-")
        .arg(&destination)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let mut input = command.stdin.take().context("open stdin")?;
        serde_json::to_writer(&mut input, &revision)?;
        input.flush()?;
    }
    let output = command.wait_with_output()?;
    assert!(String::from_utf8_lossy(&output.stderr).contains("Restored Proof.lean"));
    assert!(checked(output)?.is_empty());
    assert_eq!(fs::read_to_string(destination.join("Proof.lean"))?, PROOF);
    Ok(())
}

/// `qed publish --batch` checks the source before it sends anything, and a draft needs its
/// verification.
#[test]
fn publish_refuses_a_source_it_could_never_publish_from() -> Result<()> {
    let token = format!("qedv_{}", "a".repeat(64));
    let batch = "2e5b7247-030f-435a-8b56-3641e59461b0";
    for (repository, commit, why) in [
        ("https://github.com/o/r.git", "a", "without .git"),
        (
            "https://github.com/o/r",
            "main",
            "40 lowercase hexadecimal digits",
        ),
    ] {
        let out = qed()
            .args([
                "--server",
                "http://127.0.0.1:9",
                "publish",
                "--batch",
                batch,
            ])
            .args(["--repository", repository, "--commit", commit])
            .env("QED_TOKEN", &token)
            .output()?;
        ensure!(!out.status.success(), "{repository} {commit} was accepted");
        let stderr = String::from_utf8_lossy(&out.stderr);
        ensure!(stderr.contains(why), "{stderr}");
    }
    let out = qed().args(["publish", "draft-id"]).output()?;
    ensure!(!out.status.success());
    ensure!(String::from_utf8_lossy(&out.stderr).contains("--verification"));
    Ok(())
}
