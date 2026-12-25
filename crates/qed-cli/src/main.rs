mod check;
mod hosted;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, ensure};
use clap::{Args, Parser, Subcommand};
use qed_source::{
    Citation, MAX_SOURCE_BYTES, Revision, SOURCE_FILE, https_url, read_limited, validate_toolchain,
};
use tempfile::{NamedTempFile, TempDir};

const MAX_TOOLCHAIN_BYTES: usize = 128;
const TOOLCHAIN_FILE: &str = "lean-toolchain";
const TOOLCHAIN_HINT: &str =
    "Pass --toolchain with a pinned release such as leanprover/lean4:v4.36.0.";
const EXAMPLES: &str = "\
Examples
  qed init --toolchain leanprover/lean4:v4.36.0
  qed snapshot Proof.lean -o proof.qed.json
  qed check proof.qed.json
  qed restore proof.qed.json restored-proof";

#[derive(Parser)]
#[command(version, about = "Prepare and check Lean source for QED", after_help = EXAMPLES)]
struct Cli {
    /// QED server origin.
    #[arg(long, global = true, default_value = "https://qedsquare.com")]
    server: String,
    /// Read the account token from a file instead of QED_TOKEN.
    #[arg(long, global = true)]
    token_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Pin the Lean toolchain in a directory.
    Init {
        /// Directory in which to write lean-toolchain.
        #[arg(default_value = ".")]
        directory: PathBuf,
        /// Exact Lean release, for example leanprover/lean4:v4.36.0.
        #[arg(long)]
        toolchain: String,
    },
    /// Run local Lean on a trusted standalone file or revision.
    ///
    /// This runs code on your computer. A successful local check is separate
    /// from QED verification.
    Check {
        /// Lean file, QED revision, or - to read a revision from standard input.
        input: PathBuf,
        /// Override the local file's nearest lean-toolchain pin.
        #[arg(long)]
        toolchain: Option<String>,
    },
    /// Save a standalone Lean file as a QED revision.
    Snapshot {
        /// Standalone .lean file.
        file: PathBuf,
        /// Override the file's nearest lean-toolchain pin.
        #[arg(long)]
        toolchain: Option<String>,
        /// Write to a new file. Defaults to standard output.
        #[arg(short, long, value_name = "PATH")]
        output: Option<PathBuf>,
        #[command(flatten)]
        citation: Cite,
    },
    /// Import one file at a Git revision. Git runs on this computer.
    Import {
        /// Local Git checkout or HTTPS repository URL.
        repository: String,
        /// Lean file path from the repository root, using forward slashes.
        #[arg(long)]
        file: String,
        /// Git ref or commit to read.
        #[arg(long, default_value = "HEAD")]
        at: String,
        /// Override the file's nearest lean-toolchain pin in Git.
        #[arg(long)]
        toolchain: Option<String>,
        /// Write to a new file. Defaults to standard output.
        #[arg(short, long, value_name = "PATH")]
        output: Option<PathBuf>,
        #[command(flatten)]
        citation: Cite,
    },
    /// Upload a private revision and queue verification.
    Push {
        #[arg(long, required_unless_present = "check")]
        project: Option<String>,
        /// Standalone Lean file or prepared QED revision; with --check, the module's Lean file in
        /// your Lake project.
        revision: PathBuf,
        /// Override the toolchain pin for a Lean file.
        #[arg(long)]
        toolchain: Option<String>,
        #[command(flatten)]
        citation: Cite,
        /// Run the revision even when an identical earlier verification could answer it, and give
        /// a draft answered that way a run of its own, which publishing needs.
        #[arg(long)]
        fresh: bool,
        /// Check what you compiled: build the file's module with lake, write its export with
        /// qed-export --delta, and send the export to QED's kernels. QED compiles nothing.
        #[arg(long, conflicts_with_all = ["project", "toolchain", "fresh"])]
        check: bool,
        #[command(flatten)]
        check_args: Box<check::CheckArgs>,
        #[arg(long)]
        json: bool,
    },
    /// Submit a private batch of immutable verification inputs.
    Submit {
        /// Batch JSON file, or - for standard input.
        #[arg(long)]
        batch: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show a draft's or batch's current verification.
    Status {
        #[arg(required_unless_present = "batch", conflicts_with = "batch")]
        draft: Option<String>,
        #[arg(long, required_unless_present = "draft", conflicts_with = "draft")]
        batch: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Publish the selected passing verification of a draft, or a batch's passing items from the
    /// public repository and commit that hold their files.
    Publish {
        #[arg(required_unless_present = "batch", conflicts_with = "batch")]
        draft: Option<String>,
        #[arg(long, required_unless_present = "batch", conflicts_with = "batch")]
        verification: Option<String>,
        /// Batch ID: publish its items from --repository at --commit.
        #[arg(long, requires_all = ["repository", "commit"])]
        batch: Option<String>,
        /// https://github.com/<owner>/<repository>, which holds the items' files.
        #[arg(long, requires = "batch")]
        repository: Option<String>,
        /// The full commit at which the repository holds them.
        #[arg(long, requires = "batch")]
        commit: Option<String>,
        /// An item's key; repeat it for several. Without it, every item that passed as requested.
        #[arg(long = "item", requires = "batch")]
        items: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Download a published revision into a new local directory.
    Clone { release: String, directory: PathBuf },
    /// Restore a QED revision to a new local directory.
    Restore {
        /// QED revision or - to read from standard input.
        revision: PathBuf,
        /// New directory for the recovered source and toolchain pin.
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

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = dispatch(Cli::parse()).await {
        eprintln!("qed: {error:#}");
        std::process::exit(1);
    }
}

async fn dispatch(cli: Cli) -> Result<()> {
    let server = &cli.server;
    let token = cli.token_file.as_deref();
    match cli.command {
        Action::Push {
            check: true,
            revision,
            check_args,
            json,
            ..
        } => check::push(server, token, &revision, *check_args, json).await,
        Action::Push {
            project,
            revision,
            toolchain,
            citation,
            fresh,
            json,
            ..
        } => {
            let project =
                project.context("give --project, or --check to check a compiled export")?;
            let citation = citation.into();
            let revision = if is_lean(&revision) {
                snapshot(&revision, toolchain, citation)?
            } else {
                ensure!(
                    toolchain.is_none() && citation.is_none(),
                    "the revision already contains its toolchain and citation; pass a Lean file to set them"
                );
                read_revision(&revision)?
            };
            hosted::push(server, token, &project, &revision, fresh, json).await
        }
        Action::Submit { batch, json } => {
            let request = if batch.as_os_str() == "-" {
                qed_source::verification::Batch::read(std::io::stdin().lock())?
            } else {
                qed_source::verification::Batch::read(std::fs::File::open(&batch)?)?
            };
            hosted::submit_batch(server, token, &request, json).await
        }
        Action::Status { draft, batch, json } => match (draft, batch) {
            (Some(draft), None) => hosted::status(server, token, &draft, json).await,
            (None, Some(batch)) => hosted::batch_status(server, token, &batch, json).await,
            _ => anyhow::bail!("give a draft ID or --batch ID"),
        },
        Action::Publish {
            draft,
            verification,
            batch,
            repository,
            commit,
            items,
            json,
        } => match (draft, verification, batch, repository, commit) {
            (Some(draft), Some(verification), None, None, None) => {
                hosted::publish(server, token, &draft, &verification, json).await
            }
            (None, None, Some(batch), Some(repository), Some(commit)) => {
                let request = qed_source::verification::PublicationRequest {
                    source: qed_source::verification::PublicSource { repository, commit },
                    items: (!items.is_empty()).then_some(items),
                };
                request.validate()?;
                hosted::publish_batch(server, token, &batch, &request, json).await
            }
            _ => anyhow::bail!(
                "give a draft ID with --verification, or --batch with --repository and --commit"
            ),
        },
        Action::Clone { release, directory } => {
            hosted::clone_release(server, &release, &directory).await
        }
        action => run(action),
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
            let path = directory.join(TOOLCHAIN_FILE);
            writeln!(
                File::create_new(&path).with_context(|| {
                    format!(
                        "create {}; use a new directory or edit the existing toolchain pin",
                        path.display()
                    )
                })?,
                "{toolchain}"
            )?;
            eprintln!("Pinned {toolchain} in {}", path.display());
            Ok(())
        }
        Action::Check { input, toolchain } => {
            let revision = if is_lean(&input) {
                snapshot(&input, toolchain, None)?
            } else {
                ensure!(toolchain.is_none(), "the revision already pins Lean");
                read_revision(&input)?
            };
            let temporary = TempDir::new()?;
            write_source(&revision, temporary.path())?;
            eprintln!(
                "Checking {} with {}. Lean diagnostics refer to {SOURCE_FILE}.",
                if is_stdio(&input) {
                    "the revision from standard input".into()
                } else {
                    input.display().to_string()
                },
                revision.toolchain()
            );
            let status = Command::new("elan")
                .arg("run")
                .arg(revision.toolchain())
                .args(["lean", SOURCE_FILE])
                .env_remove("LEAN_PATH")
                .env_remove("LEAN_SRC_PATH")
                .env_remove("LEAN_SYSROOT")
                .current_dir(temporary.path())
                .status()
                .context("start Elan. Install the Lean toolchain manager and put elan on PATH")?;
            ensure!(
                status.success(),
                "Lean exited with {status}. Review the diagnostics above."
            );
            eprintln!("Local Lean check completed.");
            Ok(())
        }
        Action::Snapshot {
            file,
            toolchain,
            output,
            citation,
        } => save_revision(
            &snapshot(&file, toolchain, citation.into())?,
            output.as_deref(),
        ),
        Action::Import {
            repository,
            file,
            at,
            toolchain,
            output,
            citation,
        } => save_revision(
            &import(&repository, &file, &at, toolchain, citation.into())?,
            output.as_deref(),
        ),
        Action::Restore {
            revision,
            directory,
        } => restore(&read_revision(&revision)?, &directory),
        Action::Push { .. }
        | Action::Submit { .. }
        | Action::Status { .. }
        | Action::Publish { .. }
        | Action::Clone { .. } => {
            unreachable!("hosted commands dispatch before local commands")
        }
    }
}

fn restore(revision: &Revision, directory: &Path) -> Result<()> {
    fs::create_dir(directory).with_context(|| {
        format!(
            "create {}; choose a new destination directory",
            directory.display()
        )
    })?;
    write_source(revision, directory)?;
    eprintln!(
        "Restored {SOURCE_FILE} and {TOOLCHAIN_FILE} in {}",
        directory.display()
    );
    Ok(())
}

fn write_json(value: &impl serde::Serialize) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, value)?;
    writeln!(output)?;
    Ok(())
}

fn is_stdio(path: &Path) -> bool {
    path == Path::new("-")
}

fn read_revision(path: &Path) -> Result<Revision> {
    if is_stdio(path) {
        return Revision::read(io::stdin().lock()).context("read revision from standard input");
    }
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    Revision::read(file).with_context(|| format!("read revision {}", path.display()))
}

fn write_revision(revision: &Revision, mut output: impl Write) -> Result<()> {
    serde_json::to_writer(&mut output, revision)?;
    writeln!(output)?;
    Ok(())
}

fn save_revision(revision: &Revision, path: Option<&Path>) -> Result<()> {
    let Some(path) = path.filter(|path| !is_stdio(path)) else {
        return write_revision(revision, io::stdout().lock());
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = NamedTempFile::new_in(parent)
        .with_context(|| format!("prepare revision file in {}", parent.display()))?;
    write_revision(revision, &mut temporary)?;
    temporary.persist_noclobber(path).with_context(|| {
        format!(
            "save revision at {}; choose a new output file",
            path.display()
        )
    })?;
    eprintln!("Saved revision {} to {}", revision.id(), path.display());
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
    let input = File::open(file).with_context(|| format!("open Lean file {}", file.display()))?;
    let lean = read_limited(input, MAX_SOURCE_BYTES)
        .and_then(|bytes| Ok(String::from_utf8(bytes)?))
        .with_context(|| format!("read Lean source from {}", file.display()))?;
    let toolchain = match toolchain {
        Some(toolchain) => toolchain,
        None => local_toolchain(file)?,
    };
    Revision::new(toolchain, lean, citation)
}

fn local_toolchain(file: &Path) -> Result<String> {
    let parent = file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = fs::canonicalize(parent)
        .with_context(|| format!("locate the directory for {}", file.display()))?;
    for directory in directory.ancestors() {
        let pin = directory.join(TOOLCHAIN_FILE);
        let file = match File::open(&pin) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("open {}", pin.display())),
        };
        let bytes = read_limited(file, MAX_TOOLCHAIN_BYTES)
            .with_context(|| format!("read {}", pin.display()))?;
        return Ok(String::from_utf8(bytes)?.trim().into());
    }
    Err(anyhow!(
        "No {TOOLCHAIN_FILE} found above {}. {TOOLCHAIN_HINT}",
        file.display()
    ))
}

fn write_source(revision: &Revision, directory: &Path) -> Result<()> {
    let toolchain = directory.join(TOOLCHAIN_FILE);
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
        "give a path from the Git repository root using forward slashes"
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
    let lean = git_file(directory, commit, file, MAX_SOURCE_BYTES)?.with_context(|| {
        format!("No Lean file at {file} in revision {at}. Give --file from the repository root.")
    })?;
    let toolchain = match toolchain {
        Some(toolchain) => toolchain,
        None => imported_toolchain(directory, commit, file)?,
    };
    Revision::new(toolchain, lean, citation)
}

fn imported_toolchain(directory: &Path, commit: &str, file: &str) -> Result<String> {
    let parents = std::iter::successors(Some(file), |path| {
        path.rsplit_once('/').map(|(parent, _)| parent)
    })
    .skip(1);
    let pins = parents
        .map(|parent| format!("{parent}/{TOOLCHAIN_FILE}"))
        .chain(std::iter::once(TOOLCHAIN_FILE.to_string()));
    for pin in pins {
        if let Some(toolchain) = git_file(directory, commit, &pin, MAX_TOOLCHAIN_BYTES)? {
            return Ok(toolchain.trim().into());
        }
    }
    Err(anyhow!(
        "No {TOOLCHAIN_FILE} found above {file} in the Git revision. {TOOLCHAIN_HINT}"
    ))
}

fn git_file(directory: &Path, commit: &str, path: &str, limit: usize) -> Result<Option<String>> {
    let tree = git_output(
        directory,
        &["ls-tree", "--full-tree", "-z", commit, "--", path],
        4096,
    )?;
    if tree.is_empty() {
        return Ok(None);
    }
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
    Ok(Some(String::from_utf8(git_output(
        directory,
        &["cat-file", "blob", object],
        limit,
    )?)?))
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
