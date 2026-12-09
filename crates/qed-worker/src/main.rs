//! `qed-worker`: ingest, the job queue, verification runs, the signed log.

use qed_worker::{app, config, ingest, metrics, signer, sweep, trust};

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};

mod archive;
mod backup;
mod service;

#[derive(Parser)]
#[command(name = "qed-worker", about = "QED's worker")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Export blob addresses covered by a pinned signed and Rekor-anchored log head.
    BackupManifest(backup::Options),
    /// Apply the database migrations. The only command that migrates; run it with the owner's
    /// credentials before the site, the worker and the signer start (they wait for it).
    Migrate,
    /// Issue a QED account access token. Save it to a new owner-only file.
    IssueNativeToken {
        #[arg(long)]
        account: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Revoke a QED account access token by its public identifier.
    RevokeNativeToken { id: uuid::Uuid },
    /// Grant an existing identity a bounded verification-only credential.
    IssueVerificationToken {
        #[arg(long)]
        owner: uuid::Uuid,
        #[arg(long, required = true)]
        environment: Vec<String>,
        #[arg(long)]
        items_per_hour: i32,
        #[arg(long)]
        in_flight: i32,
        #[arg(long)]
        bytes_per_hour: i64,
        /// New owner-only file, or `-` for explicitly redirected stdout (not a terminal).
        #[arg(long)]
        out: PathBuf,
    },
    /// Revoke a verification-only credential by its identifier.
    RevokeVerificationToken { id: uuid::Uuid },
    /// Qualify one non-sensitive exact immutable allocation on the configured artifact store.
    QualifyRegistryStore,
    /// Run the job loops, housekeeping and the metrics endpoint until stopped.
    Serve,
    /// Take and run jobs until the queue has none left, then stop (for local runs and tests).
    Drain,
    /// Sign and anchor the log head every `QED_HEAD_INTERVAL_SECS` until stopped. The only
    /// production process that holds the signing key.
    Sign,
    /// Make a log signing key. Prints the seed (keep it secret) and the public key.
    Keygen,
    /// Read a statement catalogue checkout and enqueue its candidates.
    IngestCatalogue {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        feed: Option<PathBuf>,
        #[arg(long)]
        source_id: String,
        #[arg(long)]
        source_name: String,
        #[arg(long)]
        repo_url: String,
        #[arg(long)]
        licence: String,
        #[arg(long)]
        environment: String,
        /// `<statement prefix>,<reduction prefix>,<namespace>`.
        #[arg(long)]
        layout: String,
        #[arg(long)]
        limit: Option<usize>,
        /// Only these proof ids.
        #[arg(long)]
        only: Vec<String>,
    },
    /// Read a clone of the Reservoir index and enqueue every buildable package version.
    IngestReservoir {
        #[arg(long)]
        index: PathBuf,
        #[arg(long)]
        limit: Option<usize>,
        /// Store candidates without enqueueing runs.
        #[arg(long)]
        dry: bool,
    },
    /// Read the formalizations a public registry lists (internal label: palomar; docs/sources.md)
    /// and enqueue each entry as a project at its pinned commit, in its directory, with its
    /// comparator configuration.
    #[command(name = "ingest-formalizations")]
    IngestPalomar {
        #[command(flatten)]
        run: IngestRun,
    },
    /// Read the Lean solutions a problem database links (internal label: erdos; docs/sources.md)
    /// from its problems.yaml at a commit, and enqueue each linked Lake project with an open
    /// licence at its commit.
    #[command(name = "ingest-linked-solutions")]
    IngestErdos {
        /// The database's commit to read.
        #[arg(long, default_value = ingest::erdos::DATABASE_COMMIT)]
        database_commit: String,
        #[command(flatten)]
        run: IngestRun,
    },
    /// List a library's release tags (git ls-remote) and enqueue each new one as a project.
    IngestReleases {
        #[arg(long)]
        source_id: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        licence: String,
        #[arg(long, default_value = "v4.")]
        tag_prefix: String,
        /// Module roots that are not the library's results (`MathlibTest`).
        #[arg(long)]
        exclude_root: Vec<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Enqueue a project at a commit (what a submission does).
    SubmitProject {
        #[arg(long)]
        source_id: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        commit: String,
        /// The Lake project's directory inside the repository, when it is not the root.
        #[arg(long)]
        path: Option<String>,
        /// A comparator configuration to run, relative to the project's directory (repeatable).
        #[arg(long)]
        comparator: Vec<String>,
        #[arg(long)]
        environment: Option<String>,
        #[arg(long, default_value = "S")]
        cost_class: String,
        /// The repository is a path on this machine (local runs only).
        #[arg(long)]
        local: bool,
    },
    /// Store an environment replay (from `qed-verify env-replay`) on its environment's record.
    RecordEnvReplay { file: PathBuf },
    /// Sign the log head now (and anchor it, if Rekor is configured). Needs the key; reaches only
    /// the database and Rekor, as `sign` does.
    SignHead,
    /// Re-check every link of the log and the latest signed head.
    VerifyLog,
    /// Archive the sealed attestation of one published native release and print its receipt.
    ArchiveNativeRelease {
        id: uuid::Uuid,
        /// The minimum acceptable expiry of the exact archived version (RFC 3339).
        #[arg(long)]
        retain_until: chrono::DateTime<chrono::Utc>,
    },
    /// Archive a bounded batch of published native releases without receipts.
    ArchivePendingNativeReleases {
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(i64).range(1..=100))]
        limit: i64,
    },
    /// Register a witness's public key.
    RegisterWitness {
        #[arg(long)]
        key_id: String,
        #[arg(long)]
        public_key: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        qed_operated: bool,
    },
    /// Take a signed witness run (what POST /api/v1/witness-runs does) and print the agreement.
    SubmitWitnessRun { file: PathBuf },
    /// Queue model reviews of one listed theorem (QED_REVIEWS_ENABLED must be true).
    RequestReview {
        #[arg(long)]
        project: String,
        #[arg(long)]
        name: String,
    },
}

/// How an ingest from a source on the network runs.
#[derive(clap::Args, Debug, Clone)]
struct IngestRun {
    #[arg(long)]
    limit: Option<usize>,
    /// Print what would be queued, skipped and refused, and stop. Needs no database and stores
    /// nothing.
    #[arg(long)]
    dry_run: bool,
    /// With --dry-run, print every candidate too.
    #[arg(long)]
    list: bool,
    /// Read every entry again, not only those the source's cursor has not seen.
    #[arg(long)]
    full: bool,
    /// Answer from responses recorded in this directory (its index.json) instead of the network.
    #[arg(long)]
    recorded: Option<PathBuf>,
    /// With --dry-run, the environments to match: env-*.json files in a directory or a JSON list
    /// of {id, toolchain, packages}. Default: QED_ENVIRONMENTS, else /opt/qed/environments.
    #[arg(long)]
    environments: Option<PathBuf>,
    /// Milliseconds between two requests to the source.
    #[arg(long, default_value_t = 500)]
    interval_ms: u64,
}

impl IngestRun {
    /// The fetcher, and the recorded one again when there is one, to report what it lacked.
    fn fetch(&self) -> anyhow::Result<Fetchers> {
        match &self.recorded {
            Some(dir) => {
                let r = Arc::new(ingest::fetch::RecordedFetch::open(dir)?);
                Ok((r.clone(), Some(r)))
            }
            None => Ok((
                Arc::new(ingest::fetch::HttpFetch::new(
                    std::time::Duration::from_millis(self.interval_ms),
                )?),
                None,
            )),
        }
    }

    fn dry_environments(&self) -> anyhow::Result<Vec<ingest::environments::EnvSummary>> {
        let path = self.environments.clone().unwrap_or_else(|| {
            PathBuf::from(
                std::env::var("QED_ENVIRONMENTS")
                    .unwrap_or_else(|_| "/opt/qed/environments".into()),
            )
        });
        ingest::environments::EnvSummary::load(&path)
    }
}

/// A source's fetcher, and the recorded responses behind it when it reads them.
type Fetchers = (
    Arc<dyn ingest::fetch::Fetch>,
    Option<Arc<ingest::fetch::RecordedFetch>>,
);

/// Run an adapter without a database and print what it would do.
async fn dry_run(
    adapter: &dyn ingest::SourceAdapter,
    run: &IngestRun,
    recorded: Option<&ingest::fetch::RecordedFetch>,
) -> anyhow::Result<()> {
    let d = adapter.discover(&serde_json::json!({}), run.limit).await?;
    print!(
        "{}",
        ingest::report::summary(&adapter.info().id, &d, run.list)
    );
    if let Some(r) = recorded {
        let missing = r.missing();
        if !missing.is_empty() {
            println!("not among the recorded responses: {}", missing.len());
            for u in missing {
                println!("  {u}");
            }
        }
    }
    Ok(())
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if let Some("--version" | "-V") = std::env::args().nth(1).as_deref() {
        println!(
            "{}",
            qed_core::build::BuildInfo::current().line("qed-worker")
        );
        return Ok(());
    }
    init_tracing();
    metrics::init();
    let cli = Cli::parse();
    if let Cmd::IngestPalomar { run } = &cli.cmd
        && run.dry_run
    {
        let (fetch, recorded) = run.fetch()?;
        let adapter = ingest::palomar::Registry {
            source: ingest::palomar::source(),
            fetch,
            base: ingest::palomar::BASE.into(),
            environments: run.dry_environments()?,
            full: true,
        };
        return dry_run(&adapter, run, recorded.as_deref()).await;
    }
    if let Cmd::IngestErdos {
        database_commit,
        run,
    } = &cli.cmd
        && run.dry_run
    {
        let (fetch, recorded) = run.fetch()?;
        let adapter = ingest::erdos::ErdosProblems {
            full: run.full,
            source: ingest::erdos::source(),
            fetch,
            commit: database_commit.clone(),
            environments: run.dry_environments()?,
        };
        return dry_run(&adapter, run, recorded.as_deref()).await;
    }
    if let Cmd::BackupManifest(options) = &cli.cmd {
        return backup::write_manifest(options).await;
    }
    if let Cmd::Keygen = cli.cmd {
        let s = qed_core::log::LogSigner::generate();
        let k = qed_core::log::publish_key(&s.verifying_key())?;
        println!("QED_LOG_KEY={}", s.seed_base64());
        println!("key_id {}", k.key_id);
        println!("public_key {}", k.public_key);
        return Ok(());
    }
    if let Cmd::ArchiveNativeRelease { id, retain_until } = cli.cmd {
        let receipt = archive::promote(id, retain_until).await?;
        println!("{}", serde_json::to_string(&receipt)?);
        return Ok(());
    }
    if let Cmd::ArchivePendingNativeReleases { limit } = cli.cmd {
        return archive::promote_pending(limit).await;
    }
    let config = config::Config::from_env()?;
    match &cli.cmd {
        Cmd::QualifyRegistryStore => {
            let pool = qed_core::db::connect(&config.database_url, 2, 10_000).await?;
            let storage = qed_worker::registry_packages::RegistryStorage::new(&config, pool)?;
            storage.qualify().await?;
            println!("qualified registry store {}", storage.store_id());
            return Ok(());
        }
        Cmd::IssueVerificationToken {
            owner,
            environment,
            items_per_hour,
            in_flight,
            bytes_per_hour,
            out,
        } => {
            let grant = qed_core::db::verification_batches::Grant {
                owner: *owner,
                environments: environment,
                items_per_hour: *items_per_hour,
                in_flight: *in_flight,
                bytes_per_hour: *bytes_per_hour,
            };
            issue_verification_token(&config.database_url, grant, out).await?;
            return Ok(());
        }
        Cmd::RevokeVerificationToken { id } => {
            let pool = qed_core::db::connect(&config.database_url, 2, 10_000).await?;
            anyhow::ensure!(
                qed_core::db::verification_batches::revoke(&pool, *id).await?,
                "no active verification credential with id {id}"
            );
            eprintln!("Revoked verification credential {id}.");
            return Ok(());
        }
        Cmd::IssueNativeToken { account, out } => {
            issue_native_token(&config.database_url, account, out).await?;
            return Ok(());
        }
        Cmd::RevokeNativeToken { id } => {
            let pool = qed_core::db::connect(&config.database_url, 2, 10_000).await?;
            let revoked = qed_core::db::native::revoke_token(&pool, *id).await?;
            anyhow::ensure!(revoked, "QED found no active token with id {id}");
            eprintln!("Revoked QED token {id}.");
            return Ok(());
        }
        _ => {}
    }
    if let Cmd::Migrate = cli.cmd {
        let pool = qed_core::db::connect(&config.database_url, 2, 600_000).await?;
        qed_core::db::migrate(&pool).await?;
        println!("migrated");
        return Ok(());
    }
    if let Cmd::Sign = cli.cmd {
        return signer::serve(config).await;
    }
    if let Cmd::SignHead = cli.cmd {
        let s = signer::sign_once(config).await?;
        println!("signed {s:?}");
        return Ok(());
    }
    if matches!(cli.cmd, Cmd::Serve | Cmd::Drain) {
        return service::run(config, matches!(cli.cmd, Cmd::Serve)).await;
    }
    let app = Arc::new(app::App::new(config).await?);
    match cli.cmd {
        Cmd::Serve | Cmd::Drain | Cmd::Sign | Cmd::SignHead => {
            unreachable!("service commands return before command dispatch")
        }
        Cmd::IngestCatalogue {
            repo,
            feed,
            source_id,
            source_name,
            repo_url,
            licence,
            environment,
            layout,
            limit,
            only,
        } => {
            let parts: Vec<&str> = layout.split(',').collect();
            anyhow::ensure!(
                parts.len() == 3,
                "--layout is <statement prefix>,<reduction prefix>,<namespace>"
            );
            let roots = app
                .environments
                .by_id
                .get(&environment)
                .map(|(e, _, _)| e.roots.clone())
                .ok_or_else(|| anyhow::anyhow!("unknown environment {environment}"))?;
            let adapter = ingest::catalogue::Catalogue {
                source: ingest::SourceInfo {
                    id: source_id.clone(),
                    name: source_name,
                    kind: "catalogue".into(),
                    url: Some(repo_url.clone()),
                    licence: Some(licence),
                },
                repo_url,
                layout: ingest::catalogue::Layout {
                    statement_prefix: parts[0].into(),
                    reduction_prefix: parts[1].into(),
                    namespace: parts[2].into(),
                    candidates: vec![
                        format!("{}.solution", parts[2]),
                        format!("{}.disproof", parts[2]),
                    ],
                },
                repo,
                feed,
                environment,
                env_roots: roots,
                only,
            };
            run_ingest(&app, &adapter, limit, false).await?;
        }
        Cmd::IngestReservoir { index, limit, dry } => {
            let adapter = ingest::reservoir::Reservoir {
                source: ingest::SourceInfo {
                    id: "reservoir".into(),
                    name: "Reservoir package index".into(),
                    kind: "repository".into(),
                    url: Some("https://github.com/leanprover/reservoir-index".into()),
                    licence: Some("per package (OSI-approved)".into()),
                },
                index,
            };
            run_ingest(&app, &adapter, limit, dry).await?;
        }
        Cmd::IngestPalomar { run } => {
            anyhow::ensure!(
                run.environments.is_none(),
                "--environments is for --dry-run; a real run matches the worker's own environments"
            );
            let (fetch, _) = run.fetch()?;
            let adapter = ingest::palomar::Registry {
                source: ingest::palomar::source(),
                fetch,
                base: ingest::palomar::BASE.into(),
                environments: ingest::environments::EnvSummary::of(&app.environments),
                full: run.full,
            };
            run_ingest(&app, &adapter, run.limit, false).await?;
        }
        Cmd::IngestErdos {
            database_commit,
            run,
        } => {
            anyhow::ensure!(
                run.environments.is_none(),
                "--environments is for --dry-run; a real run matches the worker's own environments"
            );
            let (fetch, _) = run.fetch()?;
            let adapter = ingest::erdos::ErdosProblems {
                full: run.full,
                source: ingest::erdos::source(),
                fetch,
                commit: database_commit,
                environments: ingest::environments::EnvSummary::of(&app.environments),
            };
            run_ingest(&app, &adapter, run.limit, false).await?;
        }
        Cmd::IngestReleases {
            source_id,
            name,
            repo,
            licence,
            tag_prefix,
            exclude_root,
            limit,
        } => {
            let adapter = ingest::git_repo::ReleaseTags {
                source: ingest::SourceInfo {
                    id: source_id.clone(),
                    name: name.clone(),
                    kind: "library".into(),
                    url: Some(repo.clone()),
                    licence: Some(licence),
                },
                project: ingest::ProjectInfo::registered(&source_id, &name, Some(&repo))?,
                repo,
                tag_prefix,
                exclude_roots: exclude_root,
            };
            run_ingest(&app, &adapter, limit, false).await?;
        }
        Cmd::SubmitProject {
            source_id,
            repo,
            commit,
            path,
            comparator,
            environment,
            cost_class,
            local,
        } => {
            let provenance =
                serde_json::json!({"repository": repo, "commit": commit, "path": path});
            let mut f = if local {
                ingest::git_repo::local_project_candidate_at(
                    &source_id,
                    std::path::Path::new(&repo),
                    &commit,
                    path.as_deref(),
                    &comparator,
                    provenance,
                )?
            } else {
                ingest::git_repo::project_candidate_at(
                    &source_id,
                    &repo,
                    &commit,
                    path.as_deref(),
                    &comparator,
                    provenance,
                )?
            };
            f.environment = environment;
            let adapter = Single(source_id, f);
            let ids = ingest::store(
                &app.pool,
                &adapter,
                &ingest::Discovery {
                    project: None,
                    candidates: vec![adapter.1.clone()],
                    catalogue: vec![],
                    cursor: serde_json::json!({}),
                    refused: vec![],
                },
            )
            .await?;
            for id in &ids {
                sqlx::query("update candidates set cost_class = $2 where id = $1")
                    .bind(id)
                    .bind(&cost_class)
                    .execute(&app.pool)
                    .await?;
            }
            let n = sweep::enqueue_verify(&app.pool, &ids, "submit", 50, None).await?;
            println!("enqueued {n}");
        }
        Cmd::RecordEnvReplay { file } => {
            let bytes = std::fs::read(&file)?;
            let r: qed_verify::pipeline::EnvReplay = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(
                r.schema == qed_verify::pipeline::ENV_REPLAY_SCHEMA,
                "unknown schema {:?}; expected {}",
                r.schema,
                qed_verify::pipeline::ENV_REPLAY_SCHEMA
            );
            anyhow::ensure!(
                r.result == qed_core::run::RunResult::of_steps(&r.steps),
                "the replay's result does not follow from its steps"
            );
            let sha256 = qed_core::canonical::sha256_of_serializable(&r)?;
            app.blobs.put(qed_core::canonical::to_vec_of(&r)?).await?;
            let summary = serde_json::json!({"sha256": sha256, "result": r.result.as_str(), "roots": r.roots,
                "started_at": r.started_at, "finished_at": r.finished_at,
                "steps": r.steps.iter().map(|s| serde_json::json!({"name": s.name, "verdict": s.verdict, "wall_ms": s.wall_ms,
                    "cpu_ms": s.cpu_ms, "peak_memory_bytes": s.peak_memory_bytes, "log": s.log.as_ref().map(|l| l.sha256.clone())})).collect::<Vec<_>>()});
            anyhow::ensure!(
                qed_core::db::registry::set_environment_replay(&app.pool, &r.environment, &summary)
                    .await?,
                "environment {} is not recorded yet; run one verification in it first",
                r.environment
            );
            println!(
                "recorded {} replay {sha256} for {}",
                r.result.as_str(),
                r.environment
            );
        }
        Cmd::VerifyLog => {
            let check = qed_core::db::record::check_log(&app.pool).await?;
            let entries = qed_core::db::record::all_entries(&app.pool).await?;
            println!(
                "{} entries; every link and every stored attestation checks; head {:?}",
                check.entries, check.head
            );
            if let Some(h) = qed_core::db::log::latest_head(&app.pool).await? {
                let key: String =
                    sqlx::query_scalar("select public_key from signing_keys where key_id = $1")
                        .bind(&h.key_id)
                        .fetch_one(&app.pool)
                        .await?;
                let ok = qed_core::log::verify_head(&qed_core::log::parse_public_key(&key)?, &h);
                let in_chain = entries
                    .iter()
                    .any(|e| e.seq == h.seq && e.entry_sha256 == h.head);
                println!(
                    "signed head seq {} by {}: signature {}, in the chain: {in_chain}",
                    h.seq,
                    h.key_id,
                    if ok { "valid" } else { "INVALID" }
                );
                anyhow::ensure!(ok && in_chain, "the signed head does not check");
            }
        }
        Cmd::RegisterWitness {
            key_id,
            public_key,
            name,
            url,
            qed_operated,
        } => {
            let w = qed_core::witness::Witness {
                key_id,
                display_name: name,
                url,
                public_key,
                operated_by_qed: qed_operated,
            };
            let k = qed_core::log::parse_public_key(&w.public_key)?;
            anyhow::ensure!(
                qed_core::log::key_id(&k) == w.key_id,
                "the key id is not the id of that public key"
            );
            qed_core::db::witness::register(&app.pool, &w).await?;
            println!("registered {}", w.key_id);
        }
        Cmd::SubmitWitnessRun { file } => {
            let sub: qed_core::witness::SignedWitnessRun =
                serde_json::from_slice(&std::fs::read(&file)?)?;
            match qed_core::db::witness::submit(&app.pool, &sub).await {
                Ok((id, agreement)) => println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"id": id, "agreement": agreement})
                    )?
                ),
                Err(e) => anyhow::bail!("{e}"),
            }
        }
        Cmd::RequestReview { project, name } => {
            let t = trust::Trust::from_env(&app.pool)?;
            let reviews = t.reviews.ok_or_else(|| {
                anyhow::anyhow!("model reviews are off; set QED_REVIEWS_ENABLED=true and their settings (docs/reviews.md)")
            })?;
            let n = trust::request_review(&app.pool, &reviews, &project, &name).await?;
            println!("queued {n} review requests for {project}/{name}");
        }
        Cmd::BackupManifest(_) => unreachable!("backup manifest returns before worker startup"),
        Cmd::Migrate
        | Cmd::Keygen
        | Cmd::IssueNativeToken { .. }
        | Cmd::RevokeNativeToken { .. }
        | Cmd::IssueVerificationToken { .. }
        | Cmd::RevokeVerificationToken { .. }
        | Cmd::QualifyRegistryStore
        | Cmd::ArchiveNativeRelease { .. }
        | Cmd::ArchivePendingNativeReleases { .. } => {}
    }
    Ok(())
}

struct Single(String, ingest::Found);

#[async_trait::async_trait]
impl ingest::SourceAdapter for Single {
    fn info(&self) -> ingest::SourceInfo {
        ingest::SourceInfo {
            id: self.0.clone(),
            name: self.0.clone(),
            kind: "submissions".into(),
            url: None,
            licence: None,
        }
    }
    async fn discover(
        &self,
        _c: &serde_json::Value,
        _l: Option<usize>,
    ) -> anyhow::Result<ingest::Discovery> {
        Ok(ingest::Discovery {
            project: None,
            candidates: vec![self.1.clone()],
            catalogue: vec![],
            cursor: serde_json::json!({}),
            refused: vec![],
        })
    }
}

async fn run_ingest(
    app: &app::App,
    adapter: &dyn ingest::SourceAdapter,
    limit: Option<usize>,
    dry: bool,
) -> anyhow::Result<()> {
    let info = adapter.info();
    let cursor = qed_core::db::registry::cursor(&app.pool, &info.id).await?;
    let d = adapter.discover(&cursor, limit).await?;
    let n = ingest::store_and_enqueue(&app.pool, adapter, &cursor, &d, dry).await?;
    let skipped = d.candidates.iter().filter(|c| c.skip.is_some()).count();
    println!(
        "{}: {} candidates found, {} skipped, {} enqueued, {} catalogue items",
        info.id,
        d.candidates.len(),
        skipped,
        n,
        d.catalogue.len()
    );
    Ok(())
}

async fn issue_native_token(
    database_url: &str,
    account: &str,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use rand::RngCore;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut bytes = [0; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes)?;
    let token = format!("qed_{}", hex::encode(bytes));
    let digest = qed_core::sha256_hex(token.as_bytes());
    let pool = qed_core::db::connect(database_url, 2, 10_000).await?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out)
        .with_context(|| format!("create token file {}", out.display()))?;
    let issued: anyhow::Result<_> = qed_core::db::native::issue_token(&pool, account, &digest)
        .await
        .map_err(Into::into);
    let (id, expires) = match issued {
        Ok(value) => value,
        Err(error) => {
            let _ = std::fs::remove_file(out);
            return Err(error);
        }
    };
    if let Err(error) = writeln!(file, "{token}").and_then(|()| file.sync_all()) {
        qed_core::db::native::revoke_token(&pool, id).await?;
        return Err(error).with_context(|| format!("write token file {}", out.display()));
    }
    eprintln!(
        "Saved QED credential {id} to {}. It expires on {}.",
        out.display(),
        expires.date_naive()
    );
    Ok(())
}

async fn issue_verification_token(
    database_url: &str,
    grant: qed_core::db::verification_batches::Grant<'_>,
    out: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use qed_core::db::verification_batches as db;
    use rand::RngCore;
    use std::io::{IsTerminal, Write};
    let mut bytes = [0; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes)?;
    let token = format!("qedv_{}", hex::encode(bytes));
    let digest = qed_core::sha256_hex(token.as_bytes());
    let redirected = out == std::path::Path::new("-");
    anyhow::ensure!(
        !redirected || !std::io::stdout().is_terminal(),
        "redirect stdout to a new owner-only file; do not print a credential to a terminal"
    );
    let pool = qed_core::db::connect(database_url, 2, 10_000).await?;
    let mut file = verification_token_file(out, std::io::stdout().is_terminal())?;
    let (id, expires) = match db::issue(&pool, grant, &digest).await {
        Ok(value) => value,
        Err(error) => {
            if !redirected {
                let _ = std::fs::remove_file(out);
            }
            return Err(error.into());
        }
    };
    // A distroless worker has no `cat` or `tar`. An operator may explicitly
    // redirect a non-TTY exec stream to a local owner-only file. Do not use
    // this mode in automation logs, or send the credential to stderr.
    let written = match &mut file {
        Some(f) => writeln!(f, "{token}").and_then(|()| f.sync_all()),
        None => {
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{token}").and_then(|()| stdout.flush())
        }
    };
    if let Err(error) = written {
        db::revoke(&pool, id).await?;
        if !redirected {
            let _ = std::fs::remove_file(out);
        }
        return Err(error).with_context(|| format!("write credential output {}", out.display()));
    }
    if redirected {
        eprintln!(
            "Issued verification credential {id} to redirected stdout. It expires on {}.",
            expires.date_naive()
        );
    } else {
        eprintln!(
            "Saved verification credential {id} to {}. It expires on {}.",
            out.display(),
            expires.date_naive()
        );
    }
    Ok(())
}

fn verification_token_file(
    out: &std::path::Path,
    stdout_is_terminal: bool,
) -> anyhow::Result<Option<std::fs::File>> {
    use anyhow::Context;
    use std::os::unix::fs::OpenOptionsExt;
    if out == std::path::Path::new("-") {
        anyhow::ensure!(
            !stdout_is_terminal,
            "redirect stdout to a new owner-only file; do not print a credential to a terminal"
        );
        return Ok(None);
    }
    Ok(Some(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(out)
            .with_context(|| format!("create token file {}", out.display()))?,
    ))
}

#[cfg(test)]
mod verification_token_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn credential_output_requires_explicit_redirect_or_new_private_file() {
        let stdout = std::path::Path::new("-");
        assert!(verification_token_file(stdout, true).is_err());
        assert!(verification_token_file(stdout, false).unwrap().is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credential");
        assert!(verification_token_file(&path, true).unwrap().is_some());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(verification_token_file(&path, false).is_err());
    }

    #[test]
    fn cli_can_explicitly_select_redirected_output() {
        let cli = Cli::try_parse_from([
            "qed-worker",
            "issue-verification-token",
            "--owner",
            "00000000-0000-0000-0000-000000000001",
            "--environment",
            "test",
            "--items-per-hour",
            "100",
            "--in-flight",
            "100",
            "--bytes-per-hour",
            "16777216",
            "--out",
            "-",
        ])
        .unwrap();
        assert!(
            matches!(cli.cmd, Cmd::IssueVerificationToken { out, .. } if out == std::path::Path::new("-"))
        );
    }
}
