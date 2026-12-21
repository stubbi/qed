//! `qed-verify`: run a verification here, or as a witness, or build a toolchain's reference table.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

use clap::{Parser, Subcommand};
use qed_core::blob::LocalBlobStore;
use qed_verify::env::{Environment, Reference};
use qed_verify::export::{Export, Limits};
use qed_verify::local::Sandbox;
use qed_verify::pipeline::{self, Context, LocalExecutor, PrintObserver};
use qed_verify::spec::{SourceSpec, Spec};

#[derive(Parser)]
#[command(name = "qed-verify", about = "The QED verifier")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args, Clone)]
struct RunArgs {
    /// The environment file (toolchain, libraries, exporter, kernels).
    #[arg(long)]
    env: PathBuf,
    /// Verification spec as JSON.
    #[arg(
        long,
        required_unless_present = "revision",
        conflicts_with = "revision"
    )]
    spec: Option<PathBuf>,
    /// Standalone QED revision created by qed snapshot or qed import.
    #[arg(long)]
    revision: Option<PathBuf>,
    /// Where the sealed attestation is written.
    #[arg(long)]
    out: PathBuf,
    /// Where step logs and kept exports are stored (content-addressed).
    #[arg(long, default_value = "qed-blobs")]
    blobs: PathBuf,
    /// The run's work directory; a fresh one under /var/tmp by default. Removed unless --keep.
    #[arg(long)]
    work: Option<PathBuf>,
    #[arg(long)]
    keep: bool,
    /// `bwrap` (needs root) or `none` (only on a machine you throw away).
    #[arg(long, default_value = "bwrap")]
    sandbox: String,
    /// Exports up to this many bytes are kept in the blob store.
    #[arg(long, default_value_t = 256 << 20)]
    keep_exports_up_to: u64,
    /// Steps of the run that may run at once, where their inputs are ready. Each keeps its place
    /// in the record. A local sandbox has no memory limit: raise this only where the machine holds
    /// that many steps.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    steps_at_once: u16,
    /// Where a pair's exports are parsed: `child`, a child process of this binary as in the
    /// worker, or `in-process`. Both give the same record, except that a child which runs out of
    /// its memory or the step's time faults the run.
    #[arg(long, value_enum, default_value_t = Analysis::Child)]
    analysis: Analysis,
    /// The address space of each analysis child, in bytes.
    #[arg(long, default_value_t = pipeline::analyze::DEFAULT_MEMORY_BYTES)]
    analysis_memory: u64,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Analysis {
    Child,
    InProcess,
}

/// Internal arguments written by the trusted worker for one advisory comparator Job.
#[derive(clap::Args)]
struct ComparatorDeriveArgs {
    #[arg(long)]
    source: PathBuf,
    #[arg(long)]
    source_sha256: String,
    #[arg(long)]
    source_bytes: u64,
    #[arg(long)]
    renamed: PathBuf,
    #[arg(long)]
    renamed_sha256: String,
    #[arg(long)]
    renamed_bytes: u64,
    #[arg(long)]
    from: String,
    #[arg(long)]
    to: String,
    /// The target's universe parameters, in order, when the theorem names its own otherwise
    /// (ADR 0049).
    #[arg(long = "universe")]
    universes: Vec<String>,
    #[arg(last = true, required = true)]
    argv: Vec<String>,
}

impl ComparatorDeriveArgs {
    fn exec(&self) -> anyhow::Result<()> {
        use qed_verify::comparator_derivation::{self, Identity};
        use std::os::unix::process::CommandExt;
        // Keep the actual lake comparator arguments in the recorded command.
        anyhow::ensure!(
            self.argv.len() == 9
                && self.argv[1] == "comparator"
                && self.argv[2] == "--challenge-from-export"
                && self.argv[4] == "--solution-from-export"
                && Path::new(&self.argv[5]) == self.renamed
                && self.argv[6] == "--config"
                && self.argv[8] == "--inadvisably-no-sandbox",
            "the comparator command does not match the derivation"
        );
        comparator_derivation::derive_file(
            &self.source,
            &Identity {
                sha256: self.source_sha256.clone(),
                bytes: self.source_bytes,
            },
            &self.from,
            &self.to,
            &self.universes,
            &self.renamed,
            &Identity {
                sha256: self.renamed_sha256.clone(),
                bytes: self.renamed_bytes,
            },
        )?;
        // A successful exec replaces the wrapper, preserving the comparator's exit and signal.
        // Only prep or exec failures remain in this process.
        Err(std::process::Command::new(&self.argv[0])
            .args(&self.argv[1..])
            .exec()
            .into())
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Verify a candidate and write its attestation.
    Run(RunArgs),
    /// Replay an environment's own library (every module under the given roots) with every
    /// counting kernel, once, and write the result for the environment's record.
    EnvReplay {
        #[arg(long)]
        env: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Module roots to replay; each is a prefix (`Mathlib` covers every `Mathlib.*` module).
        /// The environment's roots by default.
        #[arg(long = "root")]
        roots: Vec<String>,
        #[arg(long, default_value = "qed-blobs")]
        blobs: PathBuf,
        #[arg(long, default_value = "bwrap")]
        sandbox: String,
    },
    /// Build the reference table of a toolchain's own constants: every constant of `Init`, which every
    /// module that is not a `prelude` file imports, so that no other module can declare one of its names.
    Reference {
        #[arg(long)]
        env: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "bwrap")]
        sandbox: String,
    },
    /// Inventory the installed, frozen Lean release for registry use during the image build.
    ToolchainManifest {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        release: String,
        #[arg(long)]
        distribution_sha256: String,
        #[arg(long)]
        os: String,
        #[arg(long)]
        architecture: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the deterministic input fingerprint of a pair spec without running it.
    PairFingerprint { spec: PathBuf },
    /// Parse an export and print what QED reads from it.
    Inspect { export: PathBuf, names: Vec<String> },
    /// Check one request (`qed.kernel-request/v1`) with one counted kernel's export input, cold,
    /// and print the outcome (`qed.kernel-outcome/v1`) on standard output: the one-shot step
    /// command of ADR 0056 (decisions 5 and 12). Only 0 (accepted) and 1 (rejected) are verdicts.
    /// Other exits mean refusal (2), disabled (3), malformed input (4), a kernel crash (5),
    /// a command error (64) or a CPU timeout (124).
    ExportCheck(qed_verify::kernel_export::CheckCommand),
    /// Build the library name table of a pinned image (docs/export-format.md) from the output of
    /// `qed-export --library` on standard input. Trusted: run it on the image's own library.
    NameTable {
        /// The library image's digest, for the header.
        #[arg(long)]
        image: String,
        /// The environment id, for the header.
        #[arg(long)]
        environment: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Settle a delta export's extern lines against a name table and print what it declares; with
    /// `--whole`, the whole export of the same module, fail unless every declaration's closure,
    /// statement and type hashes and axioms are those of the whole export.
    DeltaCheck {
        #[arg(long)]
        table: PathBuf,
        #[arg(long)]
        delta: PathBuf,
        #[arg(long)]
        whole: Option<PathBuf>,
    },
    /// The library index of a pinned image (ADR 0057, Work 2; docs/library-index.md).
    #[command(subcommand)]
    LibraryIndex(LibraryIndexCmd),
    /// Print the inductive block of a constant of an export, member by member (a diagnostic).
    #[command(hide = true)]
    ExportBlock {
        #[arg(long)]
        export: PathBuf,
        #[arg(long)]
        name: String,
    },
    /// Read a submitted delta export as intake does (ADR 0056, Work 3): in an analysis child of
    /// this binary with the reader's memory and CPU. Prints the outcome as JSON and what the
    /// reading used; exits 1 unless it reads, or is refused with `--expect`.
    ReadDelta {
        #[arg(long)]
        table: PathBuf,
        #[arg(long)]
        export: PathBuf,
        /// The environment id; the table's header must name it.
        #[arg(long)]
        environment: String,
        /// Header imports that are registry modules, as `Module=hash`; with `--registry`.
        #[arg(long = "registry-import")]
        registry_imports: Vec<String>,
        /// A JSON file holding the registry modules of the closure.
        #[arg(long)]
        registry: Option<PathBuf>,
        /// The pair's target, its expected names (comma separated) and whether it is a disproof.
        #[arg(long)]
        target: Option<String>,
        #[arg(long, requires = "target")]
        expected: Option<String>,
        #[arg(long, requires = "target")]
        disproof: bool,
        #[arg(long)]
        canonical_out: Option<PathBuf>,
        /// Where to write the run's entries, one `qed.entry/v1` record a line.
        #[arg(long)]
        entries_out: Option<PathBuf>,
        /// The table's SHA-256 as the image's record gives it; the file must have it. Without it
        /// the table is hashed and taken as it is.
        #[arg(long)]
        name_table_sha256: Option<String>,
        /// A name the submission's namespace binds, as `Name=entry_sha256`.
        #[arg(long = "namespace")]
        namespace: Vec<String>,
        /// The refusal code to expect instead of a reading.
        #[arg(long)]
        expect: Option<String>,
        /// The child's address space in MiB.
        #[arg(long, default_value_t = qed_verify::delta::CHILD_MEMORY_BYTES >> 20)]
        memory_mib: u64,
    },
    /// Read one analysis request from standard input and write the answer to standard output:
    /// the child process that parses a pair's exports (internal).
    #[command(hide = true)]
    Analyze,
    /// The measuring shim the sandbox runs in front of every step (internal).
    #[command(hide = true)]
    Measure {
        #[arg(long)]
        stats: PathBuf,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// A ready sandbox (ADR 0055): load the role's trusted state, then serve one framed request
    /// from standard input and answer on standard output (what a slot pod runs; internal).
    #[command(hide = true)]
    Slot {
        /// `kernel`, or `test`.
        #[arg(long)]
        role: String,
        /// For a kernel slot: the kernel's name in the environment's profile.
        #[arg(long)]
        kernel: Option<String>,
        /// For a kernel slot: the kernel's binary, which the slot reads before its lease.
        #[arg(long)]
        binary: Option<PathBuf>,
        /// For a kernel slot: `one-shot` (the kernel's own binary on a self-contained export).
        #[arg(long, default_value = "one-shot")]
        mode: String,
        /// Operator-selected export kernel settings. Only for a resident slot.
        #[arg(long)]
        resident: Option<String>,
        /// The digest of the import closure the slot loaded before its lease, if any. A request
        /// naming another closure, or none, is refused.
        #[arg(long)]
        closure: Option<String>,
    },
    /// Prepare the exact comparator export in the Job scratch, then exec lake (internal).
    #[command(hide = true)]
    ComparatorDerive(ComparatorDeriveArgs),
    /// Witness tools: make a key, or run a candidate and sign the result.
    #[command(subcommand)]
    Witness(WitnessCmd),
    /// Run the members of one batch of a pair group, one after another, each in a sandbox of its
    /// own, and write their report (what a batch pod runs; ADR 0046).
    #[command(hide = true)]
    Batch {
        /// The plan the worker wrote.
        #[arg(long)]
        plan: PathBuf,
        /// The plan's SHA-256, from the worker; a plan with other bytes runs nothing.
        #[arg(long)]
        plan_sha256: String,
        /// An empty directory that every member's sandbox hides, for the report and the logs.
        #[arg(long)]
        report: PathBuf,
        /// Seconds the batch may take; a member starts only with its whole limit left.
        #[arg(long)]
        seconds: u64,
    },
    /// Move a run's files into or out of its volume, as a plan from the worker says (what a
    /// `collect` Job runs; docs/verification.md, "Kubernetes").
    #[command(hide = true)]
    Collect {
        /// Pre-signed URL of the plan.
        #[arg(long)]
        plan: String,
        #[arg(long)]
        plan_sha256: String,
        /// The run's volume.
        #[arg(long)]
        root: PathBuf,
        /// Where temporary files go.
        #[arg(long, default_value = "/tmp")]
        scratch: PathBuf,
    },
}

#[derive(Subcommand)]
enum LibraryIndexCmd {
    /// Print the parts an index of the environment's library is built in, as JSON lines.
    Plan {
        #[arg(long)]
        env: PathBuf,
        #[arg(long, default_value_t = qed_verify::library_index::PART_BYTES)]
        max_bytes: u64,
        #[arg(long, default_value_t = qed_verify::library_index::PART_MODULES)]
        max_modules: usize,
    },
    /// Read the output of `qed-index` for the given modules with QED's bounded reader, and print
    /// what it holds, per module, as JSON lines.
    Read {
        #[arg(long)]
        index: PathBuf,
        /// The Lean build the output must name.
        #[arg(long)]
        githash: Option<String>,
        #[arg(required = true)]
        modules: Vec<String>,
    },
}

#[derive(Subcommand)]
enum WitnessCmd {
    /// Make an ed25519 key. Prints the public key and key id; register them with QED.
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Run a candidate as a witness and write a signed submission for POST /api/v1/witness-runs.
    Run {
        #[command(flatten)]
        run: RunArgs,
        /// The witness's key file (from `witness keygen`).
        #[arg(long)]
        key: PathBuf,
    },
}

fn sandbox_of(s: &str) -> anyhow::Result<Sandbox> {
    match s {
        "bwrap" => {
            anyhow::ensure!(
                Sandbox::available(),
                "the bubblewrap sandbox is not available here (it needs root, bwrap and setpriv); nothing was run"
            );
            Ok(Sandbox::Bwrap)
        }
        "none" => {
            eprintln!("warning: running without a sandbox; the record says so");
            Ok(Sandbox::None)
        }
        other => anyhow::bail!("unknown sandbox {other:?}; use bwrap or none"),
    }
}

// A reader must never see a partially written seal, even if an outer deadline
// interrupts diagnostics. The temporary file lives on the destination filesystem.
fn publish(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

// Both run modes publish before cleanup. Check the directory that will contain
// the atomic rename, resolving symlinks and parent components.
fn check_destination(out: &Path, work: &Path, keep: bool) -> anyhow::Result<()> {
    if !keep {
        let parent = out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        anyhow::ensure!(
            !parent.canonicalize()?.starts_with(work.canonicalize()?),
            "--out would be removed with --work; use a separate output directory or --keep"
        );
    }
    Ok(())
}

#[test]
fn output_survives_work_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&work, &alias).unwrap();
    for root in [&work, &alias] {
        assert!(check_destination(&root.join("seal.json"), &work, false).is_err());
        assert!(check_destination(&root.join("seal.json"), &work, true).is_ok());
    }
    let out = dir.path().join("record.json");
    check_destination(&out, &work, false).unwrap();
    publish(&out, b"sealed").unwrap();
    std::fs::remove_dir_all(&work).unwrap();
    assert_eq!(std::fs::read(out).unwrap(), b"sealed");
}

async fn run(
    args: &RunArgs,
    runner: &str,
    operated_by: &str,
    write_seal: impl FnOnce(&pipeline::RunOutput) -> anyhow::Result<()>,
) -> anyhow::Result<pipeline::RunOutput> {
    let env = Environment::load(&args.env)?;
    let (reference, reference_sha256) = Reference::load(&env.reference)?;
    let spec: Spec = if let Some(path) = &args.revision {
        let file = std::fs::File::open(path)
            .with_context(|| format!("open revision {}", path.display()))?;
        let revision = qed_source::Revision::read(file)
            .with_context(|| format!("read revision {}", path.display()))?;
        Spec::Source(SourceSpec { revision })
    } else {
        let path = args.spec.as_ref().context("provide --spec or --revision")?;
        serde_json::from_slice(&std::fs::read(path)?)?
    };
    let sandbox = sandbox_of(&args.sandbox)?;
    let mut executor = LocalExecutor::new(sandbox);
    executor.steps_at_once = args.steps_at_once.into();
    let blobs = LocalBlobStore::new(&args.blobs);
    let run_id = uuid::Uuid::new_v4().to_string();
    let work = match &args.work {
        Some(w) => w.clone(),
        None => PathBuf::from("/var/tmp").join(format!("qed-run-{run_id}")),
    };
    std::fs::create_dir_all(&work)?;
    check_destination(&args.out, &work, args.keep)?;
    std::fs::set_permissions(&work, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let child;
    let analyzer = match args.analysis {
        Analysis::InProcess => &pipeline::IN_PROCESS,
        Analysis::Child => {
            child = pipeline::Analyzer::this_binary(
                args.analysis_memory,
                pipeline::analyze::DEFAULT_AT_ONCE,
            );
            &child
        }
    };
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256,
        executor: &executor,
        blobs: &blobs,
        observer: &PrintObserver,
        work: work.clone(),
        run_id,
        runner: runner.into(),
        operated_by: operated_by.into(),
        keep_exports_up_to: args.keep_exports_up_to,
        limits: Limits::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        analyzer,
        modules: None,
    };
    let out = match &spec {
        Spec::Pair(p) => pipeline::run_pair_for_seal(&ctx, p).await,
        Spec::Project(p) => pipeline::run_project(&ctx, p).await,
        Spec::Source(s) => pipeline::run_source(&ctx, s, false).await,
    };
    let out = async {
        let out = out?;
        write_seal(&out)?;
        if let Spec::Pair(spec) = &spec
            && out.attestation.claim.result == qed_core::run::RunResult::Pass
            && out
                .attestation
                .run
                .limits
                .contains_key("post_seal_step_timeout_s")
        {
            eprintln!(
                "sealed {} before diagnostics",
                out.attestation.attestation_sha256
            );
            let mut path = args.out.as_os_str().to_owned();
            path.push(".advisory.json");
            let report = pipeline::advisory::diagnose(&ctx, spec, &out)
                .await
                .and_then(|report| publish(Path::new(&path), &serde_json::to_vec_pretty(&report)?));
            if let Err(e) = report {
                eprintln!(
                    "advisory report unavailable for {}: {e}",
                    out.attestation.attestation_sha256
                );
            }
        }
        Ok(out)
    }
    .await;
    if !args.keep {
        let _ = std::fs::remove_dir_all(&work);
    }
    out
}

fn main() -> anyhow::Result<()> {
    if let Some("--version" | "-V") = std::env::args().nth(1).as_deref() {
        println!(
            "{}",
            qed_core::build::BuildInfo::current().line("qed-verify")
        );
        return Ok(());
    }
    let cli = Cli::parse();
    if let Cmd::Analyze = &cli.cmd {
        // Single-threaded, without the runtime: all its address space is for the parse.
        pipeline::analyze::child_main();
    }
    if let Cmd::ExportCheck(command) = &cli.cmd {
        let code = match export_check(command) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("export-check: {e:#}");
                64
            }
        };
        std::process::exit(code);
    }
    if let Cmd::Measure { stats, argv } = &cli.cmd {
        qed_verify::local::measure_main(stats, argv);
    }
    if let Cmd::Slot {
        role,
        kernel,
        binary,
        mode,
        resident,
        closure,
    } = &cli.cmd
    {
        // Single-threaded but for its readers, without the runtime: one request, then exit.
        let mode = match mode.as_str() {
            "one-shot" => qed_verify::slot::KernelMode::OneShot,
            "resident" => qed_verify::slot::KernelMode::Resident,
            other => {
                eprintln!("qed-slot: no kernel mode {other:?}; use one-shot or resident");
                std::process::exit(qed_verify::slot::frame::FAULT_EXIT);
            }
        };
        std::process::exit(qed_verify::slot::main(&qed_verify::slot::Args {
            role: role.clone(),
            kernel: kernel.clone(),
            binary: binary.clone(),
            mode,
            resident: resident.clone(),
            closure: closure.clone(),
        }));
    }
    if let Cmd::ComparatorDerive(args) = &cli.cmd {
        // An ordinary anyhow main error uses exit 1, which the comparator classifier can
        // interpret as rejection. Only the comparator itself may exit that way.
        if let Err(error) = args.exec() {
            eprintln!("comparator preparation: {error:#}");
        }
        std::process::exit(70);
    }
    tokio::runtime::Runtime::new()?.block_on(async_main(cli))
}

/// `qed-verify export-check`: see [`Cmd::ExportCheck`].
fn export_check(command: &qed_verify::kernel_export::CheckCommand) -> anyhow::Result<i32> {
    use qed_verify::kernel_export as ke;
    let env = command.environment()?;
    if !ke::switched_on(std::env::var(ke::SWITCH).ok().as_deref(), &env.id) {
        println!(
            "{}",
            serde_json::json!({
                "code": "export_checks_off",
                "message": format!(
                    "checks of submitted exports are off for {}: {} does not name it",
                    env.id,
                    ke::SWITCH
                ),
            })
        );
        return Ok(3);
    }
    let spec = env
        .kernels
        .iter()
        .find(|k| k.name == command.kernel && k.counts)
        .ok_or_else(|| anyhow::anyhow!("{} has no counted kernel {}", env.id, command.kernel))?;
    // A pod can read its inherited stdin even when its uid cannot reopen the runtime's pipe.
    use std::io::Read;
    let reader: Box<dyn Read> = if command.request == std::path::Path::new("/dev/stdin") {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(&command.request)?)
    };
    const MAX_REQUEST_BYTES: u64 = ke::MAX_REQUEST_BYTES as u64;
    let mut bytes = Vec::new();
    reader.take(MAX_REQUEST_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_REQUEST_BYTES,
        "kernel request exceeds 64 MiB"
    );
    let request: ke::KernelRequest = serde_json::from_slice(&bytes)?;
    drop(bytes);
    command.check_imports(&request)?;
    let pool = ke::Pool {
        environment: env.id.clone(),
        image_digest: command.image_digest.clone(),
        name_table_sha256: command.name_table_sha256.clone(),
    };
    let limits = ke::Limits {
        cpu_seconds: command.cpu_seconds,
        wall_seconds: command.cpu_seconds.saturating_mul(4),
    };
    let outcome = ke::check_once(&env, spec, &request, &pool, limits)?;
    println!("{}", serde_json::to_string(&outcome)?);
    Ok(outcome.verdict.command_exit())
}

async fn async_main(cli: Cli) -> anyhow::Result<()> {
    match cli.cmd {
        Cmd::Analyze
        | Cmd::Measure { .. }
        | Cmd::ComparatorDerive(_)
        | Cmd::ExportCheck(_)
        | Cmd::Slot { .. } => {
            unreachable!("handled before the runtime starts")
        }
        Cmd::ToolchainManifest {
            root,
            release,
            distribution_sha256,
            os,
            architecture,
            out,
        } => {
            use std::io::Write as _;
            let manifest = qed_verify::registry_toolchain::capture(
                &root,
                &release,
                qed_core::package::Platform {
                    os,
                    architecture,
                    variant: String::new(),
                },
                &distribution_sha256,
            )?;
            let bytes = manifest.canonical_bytes()?;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out)?
                .write_all(&bytes)?;
            println!(
                "{} {} modules {} bytes",
                manifest.digest()?,
                manifest.modules().len(),
                bytes.len()
            );
        }
        Cmd::Batch {
            plan: plan_file,
            plan_sha256,
            report,
            seconds,
        } => {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
            let bytes = qed_verify::local::read_capped(
                &plan_file,
                qed_verify::batch::MAX_PLAN_BYTES as u64 + 1,
            )?;
            anyhow::ensure!(
                hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes)) == plan_sha256,
                "the batch plan does not have the SHA-256 the worker named; nothing was run"
            );
            let plan = qed_verify::batch::Plan::parse(&bytes)?;
            // The members always run in nested sandboxes: the report names the sandbox, and the
            // worker reads no report of another.
            let done = tokio::task::spawn_blocking(move || {
                qed_verify::batch::supervise(
                    &plan,
                    &plan_sha256,
                    Sandbox::Nested,
                    &report,
                    &[plan_file.as_path()],
                    until,
                )
            })
            .await??;
            println!("{} members", done.members.len());
        }
        Cmd::Collect {
            plan,
            plan_sha256,
            root,
            scratch,
        } => {
            let http = qed_verify::collect::ReqwestHttp::new()?;
            match qed_verify::collect::run(&http, &plan, &plan_sha256, &root, &scratch).await {
                Ok(done) => println!("{done}"),
                // The exit code tells the worker what failed (`collect::Failure`).
                Err(e) => {
                    eprintln!("qed-verify collect: {e:#}");
                    std::process::exit(qed_verify::collect::exit_code(&e));
                }
            }
        }
        Cmd::EnvReplay {
            env,
            out,
            roots,
            blobs,
            sandbox,
        } => {
            let env = Environment::load(&env)?;
            let (reference, reference_sha256) = Reference::load(&env.reference)?;
            let executor = LocalExecutor::new(sandbox_of(&sandbox)?);
            let blobs = LocalBlobStore::new(&blobs);
            let run_id = uuid::Uuid::new_v4().to_string();
            let work = PathBuf::from("/var/tmp").join(format!("qed-run-{run_id}"));
            std::fs::create_dir_all(&work)?;
            std::fs::set_permissions(&work, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
            let ctx = Context {
                env: &env,
                reference: &reference,
                reference_sha256,
                executor: &executor,
                blobs: &blobs,
                observer: &PrintObserver,
                work: work.clone(),
                run_id,
                runner: "qed".into(),
                operated_by: "qed".into(),
                keep_exports_up_to: 0,
                limits: Limits::default(),
                allow_shared_module_replay: false,
                replay_memory_canary: false,
                stage_codec_canary: false,
                comparator_derive_canary: false,
                warm_placement_canary: false,
                pair_readers_prestage_canary: false,
                analyzer: &pipeline::IN_PROCESS,
                modules: None,
            };
            let roots = if roots.is_empty() {
                env.roots.clone()
            } else {
                roots
            };
            let r = pipeline::run_env_replay(&ctx, &roots).await;
            let _ = std::fs::remove_dir_all(&work);
            let r = r?;
            std::fs::write(&out, serde_json::to_vec_pretty(&r)?)?;
            println!(
                "{} {}",
                r.result.as_str(),
                qed_core::canonical::sha256_of_serializable(&r)?
            );
            if r.result != qed_core::run::RunResult::Pass {
                std::process::exit(if r.result == qed_core::run::RunResult::Fail {
                    1
                } else {
                    3
                });
            }
        }
        Cmd::Run(args) => {
            let out = run(&args, "qed", "qed", |out| {
                publish(
                    &args.out.with_extension("declarations.json"),
                    &serde_json::to_vec_pretty(&out.declarations)?,
                )?;
                publish(&args.out, &serde_json::to_vec_pretty(&out.attestation)?)
            })
            .await?;
            let a = &out.attestation;
            println!(
                "{} {} {}",
                a.claim.result.as_str(),
                a.attestation_sha256,
                a.claim.reason
            );
            std::process::exit(match a.claim.result {
                qed_core::run::RunResult::Pass => 0,
                qed_core::run::RunResult::Fail => 1,
                qed_core::run::RunResult::Fault => 3,
            });
        }
        Cmd::Reference { env, out, sandbox } => {
            let env = Environment::read(&env)?;
            let sandbox = sandbox_of(&sandbox)?;
            let dir = PathBuf::from("/var/tmp").join(format!("qed-ref-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir)?;
            std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
            let file = dir.join("reference.ndjson");
            let mut mounts = vec![env.toolchain_dir.clone()];
            mounts.extend(env.read_only.iter().cloned());
            mounts.extend(env.exporter.parent().map(Path::to_path_buf));
            let cmd = qed_verify::local::Command {
                argv: vec![
                    env.exporter.display().to_string(),
                    "--all".into(),
                    "Init".into(),
                ],
                env: vec![
                    (
                        "LEAN_PATH".into(),
                        env.toolchain_dir.join("lib/lean").display().to_string(),
                    ),
                    (
                        "LEAN_SYSROOT".into(),
                        env.toolchain_dir.display().to_string(),
                    ),
                    ("LEAN_ABORT_ON_PANIC".into(), "1".into()),
                ],
                cwd: PathBuf::from("/tmp"),
                ro: mounts,
                rw: vec![],
                stdout_to: Some(file.clone()),
                network: false,
                timeout: std::time::Duration::from_secs(3600),
                max_file_bytes: 8 << 30,
                stage: qed_verify::local::Stage::Replay,
                scratch: vec![],
                prestage: None,
                prestage_source_export_dirs: false,
                memory: None,
                retry_memory: None,
                replay_memory_canary: false,
                replay_retry_deadline: None,
                stage_codec_canary: false,
                warm_placement_canary: false,
                strict_dependency_readback: false,
                slot: None,
                hide: vec![],
            };
            let o = qed_verify::local::run(sandbox, &cmd, &mut |b| {
                eprint!("{}", String::from_utf8_lossy(b))
            })?;
            anyhow::ensure!(o.ok(), "the exporter failed: {o:?}");
            let e = Export::parse(std::fs::File::open(&file)?, Limits::default())?;
            let r = Reference {
                toolchain: env.toolchain.clone(),
                lean_githash: e.meta.lean_githash.clone(),
                export_sha256: e.sha256.clone(),
                constants: e.local_table(),
            };
            std::fs::write(&out, serde_json::to_vec(&r)?)?;
            let _ = std::fs::remove_dir_all(&dir);
            println!(
                "{} constants, export {} ({} bytes), {:.1}s",
                r.constants.len(),
                e.sha256,
                e.bytes,
                o.wall_ms as f64 / 1000.0
            );
        }
        Cmd::PairFingerprint { spec } => {
            let spec: Spec = serde_json::from_slice(&std::fs::read(spec)?)?;
            let Spec::Pair(pair) = spec else {
                anyhow::bail!("the fingerprint command requires a pair spec");
            };
            println!("{}", pair.replay_input_sha256()?);
        }
        Cmd::Inspect { export, names } => {
            let t = std::time::Instant::now();
            let e = Export::parse(std::fs::File::open(&export)?, Limits::default())?;
            println!(
                "{} declarations, {} expressions, {} names, {} levels; sha256 {}; format {}; Lean {}; read in {:.2}s",
                e.consts.len(),
                e.exprs_count(),
                e.names_count(),
                e.levels_count(),
                e.sha256,
                e.meta.format_version,
                e.meta.lean_version,
                t.elapsed().as_secs_f64()
            );
            for n in names {
                match e.index_of(&n) {
                    None => println!("{n}: not in the export"),
                    Some(i) => {
                        let c = &e.consts[i];
                        println!(
                            "{n}: {} type {} statement {} closure {} local {} axioms {:?}",
                            c.kind.as_str(),
                            qed_verify::export::hx(&e.type_hash(c)),
                            qed_verify::export::hx(&e.statement_hash(i)),
                            qed_verify::export::hx(&e.closure_hash(i)),
                            qed_verify::export::hx(&e.local_hash(i)),
                            e.axioms(i)
                        );
                        for u in e.uses(i) {
                            let Some(j) = e.index_of(&u) else { continue };
                            println!(
                                "    uses {u} closure {}",
                                qed_verify::export::hx(&e.closure_hash(j))
                            );
                        }
                    }
                }
            }
        }
        Cmd::NameTable {
            image,
            environment,
            out,
        } => {
            let t = std::time::Instant::now();
            let file = std::fs::File::create(&out)
                .with_context(|| format!("creating {}", out.display()))?;
            let built = qed_verify::name_table::build(
                std::io::stdin().lock(),
                &image,
                &environment,
                Limits::default(),
                std::io::BufWriter::new(file),
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "{} modules, {} constants ({} declarations), {} private display names; {} bytes, sha256 {}; built in {:.2}s",
                built.modules,
                built.constants,
                built.declarations,
                built.display,
                built.bytes,
                built.sha256,
                t.elapsed().as_secs_f64()
            );
        }
        Cmd::ExportBlock { export, name } => {
            let x = Export::parse(std::fs::File::open(&export)?, Limits::default())?;
            for line in x.describe_block(&name).context("no such constant")? {
                println!("{line}");
            }
        }
        Cmd::LibraryIndex(LibraryIndexCmd::Plan {
            env,
            max_bytes,
            max_modules,
        }) => {
            use qed_verify::library_index;
            let env = Environment::read(&env)?;
            let modules = library_index::library(&env).map_err(|e| anyhow::anyhow!(e))?;
            for part in library_index::plan(&modules, max_bytes, max_modules) {
                println!("{}", serde_json::to_string(&part)?);
            }
        }
        Cmd::LibraryIndex(LibraryIndexCmd::Read {
            index,
            githash,
            modules,
        }) => {
            use qed_verify::library_index;
            let t = std::time::Instant::now();
            let read = library_index::read(&index, &modules, githash.as_deref())?;
            let uses = qed_core::library_index::use_counts(&read);
            for m in &read {
                println!(
                    "{}",
                    serde_json::json!({
                        "module": m.name,
                        "imports": m.imports.len(),
                        "constants": m.constants,
                        "declarations": m.declarations.len(),
                        "syntax": m.syntax.len(),
                        "left_out": m.left_out,
                        "dropped": m.dropped,
                        "truncated": m.truncated,
                        "errors": m.errors,
                        "bytes": m.bytes,
                        "longest_line": m.longest_line,
                    })
                );
            }
            eprintln!(
                "read {} modules, {} declarations, {} cited names in {:.2}s",
                read.len(),
                read.iter().map(|m| m.declarations.len()).sum::<usize>(),
                uses.len(),
                t.elapsed().as_secs_f64()
            );
        }
        Cmd::DeltaCheck {
            table,
            delta,
            whole,
        } => {
            use qed_verify::name_table;
            let t = std::time::Instant::now();
            let table = name_table::Table::open(&table).map_err(|e| anyhow::anyhow!(e))?;
            let mut d = Export::parse(std::fs::File::open(&delta)?, Limits::default())?;
            let parsed = t.elapsed();
            name_table::settle_from_table(&table, &mut d).map_err(|e| anyhow::anyhow!(e))?;
            let header = d.meta.delta.clone().unwrap_or_else(|| unreachable!());
            let own = d.consts.len() - d.externs().count();
            println!(
                "{}: {} declarations, {} extern lines settled against {} ({} modules); parsed in {:.3}s, settled in {:.3}s",
                header.module,
                own,
                d.externs().count(),
                table.header.image,
                table.header.modules,
                parsed.as_secs_f64(),
                (t.elapsed() - parsed).as_secs_f64()
            );
            if let Some(whole) = whole {
                let w = Export::parse(std::fs::File::open(&whole)?, Limits::default())?;
                let c = name_table::compare_with_whole(&d, &w);
                for x in c.differ.iter().take(20) {
                    println!("    differs: {x}");
                }
                for x in c.missing.iter().take(20) {
                    println!("    not in the whole export: {x}");
                }
                println!(
                    "{} declarations compared with the whole export: {} differ, {} missing",
                    c.declarations,
                    c.differ.len(),
                    c.missing.len()
                );
                if !c.differ.is_empty() {
                    let lib = name_table::library_differences(&table, &w, 30)
                        .map_err(|e| anyhow::anyhow!(e))?;
                    println!(
                        "library constants whose table record differs from the whole export: {}",
                        lib.len()
                    );
                    for x in lib {
                        println!("    {x}");
                    }
                }
                anyhow::ensure!(
                    c.differ.is_empty() && c.missing.is_empty(),
                    "the delta export does not hash as the whole export"
                );
            }
        }
        Cmd::ReadDelta {
            table,
            export,
            environment,
            registry_imports,
            registry,
            target,
            expected,
            disproof,
            canonical_out,
            entries_out,
            name_table_sha256,
            namespace,
            expect,
            memory_mib,
        } => {
            use qed_verify::delta;
            let name_table_sha256 = match name_table_sha256 {
                Some(sha) => sha,
                None => {
                    use sha2::Digest;
                    hex::encode(sha2::Sha256::digest(std::fs::read(&table)?))
                }
            };
            let header = qed_verify::name_table::Table::open(&table)
                .map_err(|e| anyhow::anyhow!(e))?
                .header;
            let registry: Vec<delta::RegistryModule> = match registry {
                Some(p) => serde_json::from_slice(&std::fs::read(&p)?)?,
                None => Vec::new(),
            };
            let registry_imports = registry_imports
                .iter()
                .map(|s| {
                    s.split_once('=')
                        .map(|(m, h)| (m.to_string(), h.to_string()))
                        .context("--registry-import takes Module=hash")
                })
                .collect::<anyhow::Result<_>>()?;
            let namespace = namespace
                .iter()
                .map(|s| {
                    s.split_once('=')
                        .map(|(n, h)| (n.to_string(), h.to_string()))
                        .context("--namespace takes Name=entry_sha256")
                })
                .collect::<anyhow::Result<_>>()?;
            let request = delta::DeltaRequest {
                export: std::path::absolute(&export)?,
                table: std::path::absolute(&table)?,
                name_table_sha256,
                image: header.image.clone(),
                environment,
                lean_version: header.lean.version.clone(),
                lean_githash: header.lean.githash.clone(),
                registry_imports,
                registry,
                sealed_registry: None,
                statements: Vec::new(),
                target: target.map(|name| delta::Target {
                    name,
                    expected: expected
                        .unwrap_or_default()
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect(),
                    disproof,
                    allow_disproof: false,
                }),
                namespace,
                canonical_out: canonical_out.map(std::path::absolute).transpose()?,
                entries_out: entries_out.map(std::path::absolute).transpose()?,
            };
            let analyzer = pipeline::Analyzer::child(std::env::current_exe()?, memory_mib << 20, 1)
                .with_delta_memory(memory_mib << 20);
            let (outcome, usage) = analyzer
                .delta(&request, std::time::Duration::from_secs(60))
                .await;
            let outcome = outcome.map_err(|e| anyhow::anyhow!("the reading stopped: {e}"))?;
            println!("{}", serde_json::to_string_pretty(&outcome)?);
            println!(
                "read in {} ms wall, {} ms CPU, peak memory {} KiB (in a child)",
                usage.wall_ms,
                usage.cpu_ms,
                usage.peak_memory_bytes >> 10,
            );
            match (&outcome, expect) {
                (delta::Outcome::Read(_), None) => {}
                (delta::Outcome::Refused(r), Some(code)) if r.code == code => {}
                (_, expect) => anyhow::bail!(
                    "the reading did not end as expected ({})",
                    expect.map_or("a reading".into(), |c| format!("refused with {c}"))
                ),
            }
        }
        Cmd::Witness(WitnessCmd::Keygen { out }) => {
            use base64::Engine;
            let key = qed_core::witness::generate_key();
            let b64 = base64::engine::general_purpose::STANDARD;
            std::fs::write(&out, b64.encode(key.to_bytes()))?;
            std::fs::set_permissions(&out, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            println!("key_id {}", qed_core::log::key_id(&key.verifying_key()));
            println!("public_key {}", b64.encode(key.verifying_key().as_bytes()));
        }
        Cmd::Witness(WitnessCmd::Run { run: args, key }) => {
            use base64::Engine;
            let seed = base64::engine::general_purpose::STANDARD
                .decode(std::fs::read_to_string(&key)?.trim())?;
            let seed: [u8; 32] = seed
                .try_into()
                .map_err(|_| anyhow::anyhow!("a witness key is 32 bytes"))?;
            let key = ed25519_dalek::SigningKey::from_bytes(&seed);
            let kid = qed_core::log::key_id(&key.verifying_key());
            run(&args, &kid, "witness", |out| {
                let payload = qed_core::witness::WitnessRun {
                    schema: qed_core::witness::SCHEMA.into(),
                    witness: kid.clone(),
                    subject_sha256: out.attestation.subject.digest()?,
                    declarations: out.declaration_hashes(),
                    attestation: out.attestation.clone(),
                    submitted_at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                };
                let signed = qed_core::witness::sign(&key, payload)?;
                publish(&args.out, &serde_json::to_vec_pretty(&signed)?)?;
                println!(
                    "{} {}",
                    signed.payload.attestation.claim.result.as_str(),
                    signed.payload.attestation.attestation_sha256
                );
                Ok(())
            })
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod export_check_tests {
    use super::*;
    use qed_verify::kernel_export::CheckCommand;

    #[test]
    fn export_check_accepts_the_workers_exact_argv() {
        let command = CheckCommand {
            env: "/opt/qed/environments/env-v4.33.1-core.json".into(),
            library_id: Some("v4.33.1-fc-9097e2f9".into()),
            kernel: "lean-4.33.1".into(),
            request: "/dev/stdin".into(),
            image_digest: format!("sha256:{}", "ab".repeat(32)),
            name_table_sha256: "cd".repeat(32),
            cpu_seconds: 1800,
        };
        let Cmd::ExportCheck(parsed) = Cli::try_parse_from(command.argv()).unwrap().cmd else {
            panic!("different verifier command");
        };
        assert_eq!(parsed, command);
    }
}
