use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, ensure};
use clap::{Args, Parser, Subcommand};
use qed_source::{
    Citation, MAX_SOURCE_BYTES, Revision, SOURCE_FILE, https_url, read_limited, validate_toolchain,
};
use tempfile::TempDir;

const MAX_TOOLCHAIN_BYTES: usize = 128;

#[derive(Parser)]
#[command(version, about = "Work with Lean source and QED revisions")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Pin the Lean toolchain in a directory.
    Init {
        #[arg(default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        toolchain: String,
    },
    /// Run local Lean on a trusted standalone file or revision.
    ///
    /// This runs code on your computer. A successful local check is separate
    /// from QED verification.
    Check {
        input: PathBuf,
        #[arg(long)]
        toolchain: Option<String>,
    },
    /// Write a QED revision to standard output.
    Snapshot {
        file: PathBuf,
        #[arg(long)]
        toolchain: Option<String>,
        #[command(flatten)]
        citation: Cite,
    },
    /// Import one file at a Git revision. Git runs on this computer.
    Import {
        repository: String,
        #[arg(long)]
        file: String,
        #[arg(long, default_value = "HEAD")]
        at: String,
        #[arg(long)]
        toolchain: Option<String>,
        #[command(flatten)]
        citation: Cite,
    },
    /// Restore a QED revision to a new local directory.
    Restore {
        revision: PathBuf,
        directory: PathBuf,
    },
}

#[derive(Args)]
struct Cite {
    /// HTTPS URL for the version of the artifact being formalized.
    #[arg(long, requires = "result")]
    paper: Option<String>,
    /// Theorem number, section or other locator within the artifact.
    #[arg(long, requires = "paper")]
    result: Option<String>,
}

impl From<Cite> for Option<Citation> {
    fn from(value: Cite) -> Self {
        value
            .paper
            .zip(value.result)
            .map(|(url, locator)| Citation { url, locator })
    }
}

fn main() {
    if let Err(error) = run(Cli::parse().command) {
        eprintln!("qed: {error:#}");
        std::process::exit(1);
    }
}

fn run(action: Action) -> Result<()> {
    match action {
        Action::Init {
            directory,
            toolchain,
        } => {
            validate_toolchain(&toolchain)?;
            fs::create_dir_all(&directory)?;
            let path = directory.join("lean-toolchain");
            writeln!(
                File::create_new(&path).with_context(|| format!("create {}", path.display()))?,
                "{toolchain}"
            )?;
            Ok(())
        }
        Action::Check { input, toolchain } => {
            let revision = if is_lean(&input) {
                snapshot(&input, toolchain, None)?
            } else {
                ensure!(toolchain.is_none(), "the revision already pins Lean");
                Revision::read(File::open(&input)?)?
            };
            let temporary = TempDir::new()?;
            write_source(&revision, temporary.path())?;
            let status = Command::new("elan")
                .arg("run")
                .arg(revision.toolchain())
                .args(["lean", SOURCE_FILE])
                .env_remove("LEAN_PATH")
                .env_remove("LEAN_SRC_PATH")
                .env_remove("LEAN_SYSROOT")
                .current_dir(temporary.path())
                .status()
                .context("run Lean through Elan")?;
            ensure!(status.success(), "Lean exited with {status}");
            Ok(())
        }
        Action::Snapshot {
            file,
            toolchain,
            citation,
        } => print(&snapshot(&file, toolchain, citation.into())?),
        Action::Import {
            repository,
            file,
            at,
            toolchain,
            citation,
        } => print(&import(
            &repository,
            &file,
            &at,
            toolchain,
            citation.into(),
        )?),
        Action::Restore {
            revision,
            directory,
        } => {
            let revision = Revision::read(File::open(&revision)?)?;
            fs::create_dir(&directory)
                .with_context(|| format!("create {}", directory.display()))?;
            write_source(&revision, &directory)
        }
    }
}

fn print(revision: &Revision) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, revision)?;
    writeln!(output)?;
    Ok(())
}

fn is_lean(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "lean")
}

fn snapshot(
    file: &Path,
    toolchain: Option<String>,
    citation: Option<Citation>,
) -> Result<Revision> {
    ensure!(is_lean(file), "choose a .lean file");
    let toolchain = match toolchain {
        Some(toolchain) => toolchain,
        None => {
            let path = file.with_file_name("lean-toolchain");
            let bytes = read_limited(
                File::open(&path)
                    .with_context(|| format!("read {} or give --toolchain", path.display()))?,
                MAX_TOOLCHAIN_BYTES,
            )?;
            String::from_utf8(bytes)?.trim().into()
        }
    };
    let lean = read_limited(File::open(file)?, MAX_SOURCE_BYTES)?;
    Revision::new(toolchain, String::from_utf8(lean)?, citation)
}

fn write_source(revision: &Revision, directory: &Path) -> Result<()> {
    let toolchain = directory.join("lean-toolchain");
    writeln!(File::create_new(toolchain)?, "{}", revision.toolchain())?;
    File::create_new(directory.join(SOURCE_FILE))?.write_all(revision.lean().as_bytes())?;
    Ok(())
}

fn import(
    repository: &str,
    file: &str,
    at: &str,
    toolchain: Option<String>,
    citation: Option<Citation>,
) -> Result<Revision> {
    ensure!(is_lean(Path::new(file)), "choose a .lean file");
    ensure!(
        !file
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
            && !file.chars().any(char::is_control),
        "give a path relative to the Git repository root"
    );
    let checkout;
    let directory = if repository.starts_with("https://") {
        https_url(repository)?;
        checkout = TempDir::new()?;
        let status = git_command()
            .args([
                "clone",
                "--bare",
                "--filter=blob:none",
                "--quiet",
                "--",
                repository,
            ])
            .arg(checkout.path())
            .stdin(Stdio::null())
            .status()
            .context("clone Git repository on this computer")?;
        ensure!(status.success(), "git clone exited with {status}");
        checkout.path()
    } else {
        Path::new(repository)
    };
    let commit = git_output(
        directory,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{at}^{{commit}}"),
        ],
        80,
    )?;
    let commit = std::str::from_utf8(&commit)?.trim();
    let lean = git_file(directory, commit, file, MAX_SOURCE_BYTES)?;
    let toolchain = match toolchain {
        Some(toolchain) => toolchain,
        None => git_file(directory, commit, "lean-toolchain", MAX_TOOLCHAIN_BYTES)?
            .trim()
            .into(),
    };
    Revision::new(toolchain, lean, citation)
}

fn git_file(directory: &Path, commit: &str, path: &str, limit: usize) -> Result<String> {
    let tree = git_output(
        directory,
        &["ls-tree", "--full-tree", "-z", commit, "--", path],
        4096,
    )?;
    let entry = std::str::from_utf8(&tree)?
        .strip_suffix('\0')
        .and_then(|entry| entry.split_once('\t'))
        .filter(|(_, name)| *name == path)
        .map(|(entry, _)| entry)
        .ok_or_else(|| anyhow!("Git revision has no file {path}"))?;
    let object = entry
        .strip_prefix("100644 blob ")
        .or_else(|| entry.strip_prefix("100755 blob "))
        .ok_or_else(|| anyhow!("{path} must be a regular file at that Git revision"))?;
    Ok(String::from_utf8(git_output(
        directory,
        &["cat-file", "blob", object],
        limit,
    )?)?)
}

fn git_output(directory: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    let mut child = git_command()
        .arg("-C")
        .arg(directory)
        .args(["--no-replace-objects", "--literal-pathspecs"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("run Git on this computer")?;
    let read = read_limited(
        child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Git output was unavailable"))?,
        limit,
    );
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let bytes = read?;
    ensure!(status.success(), "git {} exited with {status}", args[0]);
    Ok(bytes)
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    // Hooks and tools often export repository-local settings. Resolve the
    // repository named on the command line, even when invoked from a hook.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| {
            name.starts_with("GIT_CONFIG_")
                || matches!(
                    name,
                    "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                        | "GIT_COMMON_DIR"
                        | "GIT_CONFIG"
                        | "GIT_DIR"
                        | "GIT_GRAFT_FILE"
                        | "GIT_IMPLICIT_WORK_TREE"
                        | "GIT_INDEX_FILE"
                        | "GIT_INTERNAL_SUPER_PREFIX"
                        | "GIT_NAMESPACE"
                        | "GIT_OBJECT_DIRECTORY"
                        | "GIT_PREFIX"
                        | "GIT_REPLACE_REF_BASE"
                        | "GIT_SHALLOW_FILE"
                        | "GIT_WORK_TREE"
                )
        }) {
            command.env_remove(name);
        }
    }
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}
