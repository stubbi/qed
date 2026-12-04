use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use anyhow::{Result, ensure};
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
    git(&["add", "--", "Proof.lean", "lean-toolchain"])?;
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
    project(&wanted, PROOF)?;
    project(&other, "theorem otherProof : True := by trivial\n")?;
    commit(&wanted)?;
    commit(&other)?;
    fs::write(wanted.join("Proof.lean"), "working tree change")?;
    let imported = checked(
        qed()
            .arg("import")
            .arg(&wanted)
            .args(["--file", "Proof.lean"])
            .env("GIT_DIR", other.join(".git"))
            .env("GIT_WORK_TREE", &other)
            .output()?,
    )?;
    assert_eq!(Revision::read(&*imported)?.lean(), PROOF);
    Ok(())
}
