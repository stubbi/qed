//! The worker's module cache around a run's verdict (ADR 0023). A completed pair whose compiled
//! modules take longer to store than the job's lease is recorded exactly once, while housekeeping
//! releases expired leases throughout; the modules are stored and recorded after it, within their
//! budget. A run that re-checks a verdict builds every module from source. Needs `DATABASE_URL`;
//! skipped without it.
//!
//! Shell scripts stand in for `lean`, `qed-export`, `qed-modcheck` and two counted module
//! kernels, as in `qed-verify/tests/module_reuse.rs`, so the test runs without Lean.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_core::db::jobs;
use qed_core::module;
use qed_core::run::StepRecord;
use qed_verify::env::{Environment, KernelInput, KernelSpec, Reference};
use qed_verify::local::{Command, Outcome, Sandbox};
use qed_verify::pipeline::{Executor, LocalExecutor};
use qed_worker::app::App;
use qed_worker::config::{Blobs, Config, Environments};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        8,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

const META: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"fake","version":"4.33.1"}}}"#;

/// `QED.Statement.main : ∀ p : Prop, p → p`, as an axiom.
const CHALLENGE: &str = r#"{"in":1,"str":{"pre":0,"str":"QED"}}
{"in":2,"str":{"pre":1,"str":"Statement"}}
{"in":3,"str":{"pre":2,"str":"main"}}
{"in":4,"str":{"pre":0,"str":"p"}}
{"in":5,"str":{"pre":0,"str":"h"}}
{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":5,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":4,"type":0,"body":3,"binderInfo":"default"}}
{"axiom":{"name":3,"levelParams":[],"type":4,"isUnsafe":false}}"#;

/// `QED.solution : ∀ p : Prop, p → p := fun p h => h`.
const SOLUTION: &str = r#"{"in":1,"str":{"pre":0,"str":"QED"}}
{"in":2,"str":{"pre":1,"str":"solution"}}
{"in":3,"str":{"pre":0,"str":"p"}}
{"in":4,"str":{"pre":0,"str":"h"}}
{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":4,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":3,"type":0,"body":3,"binderInfo":"default"}}
{"ie":5,"lam":{"name":4,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":3,"type":0,"body":5,"binderInfo":"default"}}
{"thm":{"name":2,"levelParams":[],"type":4,"value":6,"all":[2]}}"#;

const FIND: &str = r#"find_olean() {
  rel=$(printf '%s' "$1" | tr . /).olean
  old=$IFS; IFS=:
  for d in $LEAN_PATH; do
    if [ -f "$d/$rel" ]; then IFS=$old; printf '%s\n' "$d/$rel"; return 0; fi
  done
  IFS=$old; return 1
}"#;

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A fake toolchain under `root` and its environment.
fn environment(root: &Path) -> (Environment, Reference) {
    let tc = root.join("tc");
    std::fs::create_dir_all(tc.join("bin")).unwrap();
    std::fs::create_dir_all(tc.join("lib/lean")).unwrap();
    std::fs::create_dir_all(root.join("tools")).unwrap();
    std::fs::write(root.join("ch.ndjson"), format!("{META}\n{CHALLENGE}\n")).unwrap();
    std::fs::write(root.join("sol.ndjson"), format!("{META}\n{SOLUTION}\n")).unwrap();
    script(
        &tc.join("bin/lean"),
        "{ echo compiled; cat \"$5\"; } > \"$4\"",
    );
    let r = root.display();
    script(
        &root.join("tools/qed-export"),
        &format!(
            r#"while [ "$#" -gt 0 ]; do
  case "$1" in
    --describe-out) describe="$2"; shift 2 ;;
    --also) shift 2 ;;
    *) last="$1"; shift ;;
  esac
done
: > "$describe"
if [ "$last" = QedSubmission ]; then cat {r}/sol.ndjson; else cat {r}/ch.ndjson; fi"#
        ),
    );
    script(&root.join("tools/qed-modcheck"), "exit 0");
    for k in ["kernel-a", "kernel-b"] {
        script(
            &root.join("tools").join(k),
            &format!("{FIND}\nfind_olean \"$1\" > /dev/null"),
        );
    }
    let kernel = |name: &str, own: bool| KernelSpec {
        name: name.into(),
        input: KernelInput::Module,
        argv: vec![
            root.join("tools").join(name).display().to_string(),
            "{module}".into(),
        ],
        shared_module_imports: false,
        from: "fake".into(),
        version: "1".into(),
        counts: true,
        note: String::new(),
        toolchain_dir: None,
        standard_axioms_only: false,
        family: Some(name.into()),
        own,
        export_input: None,
    };
    let env = Environment {
        id: "v4.33.1-fake".into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        toolchain_dir: tc,
        lean_path: vec![],
        read_only: vec![],
        packages: BTreeMap::new(),
        packages_dir: None,
        roots: vec![],
        exporter: root.join("tools/qed-export"),
        module_check: Some(root.join("tools/qed-modcheck")),
        module_check_parts: false,
        reference: root.join("reference.json"),
        kernel_profile: "fake-module-replay".into(),
        kernels: vec![kernel("kernel-a", true), kernel("kernel-b", false)],
        comparator: None,
        images: BTreeMap::new(),
        step_timeout_secs: 60,
    };
    let reference = Reference {
        toolchain: env.toolchain.clone(),
        lean_githash: "fake".into(),
        export_sha256: String::new(),
        constants: BTreeMap::new(),
    };
    (env, reference)
}

/// The local executor, recorded as the Kubernetes executor's Jobs are, whose builds QED records.
struct AsJobs(LocalExecutor);

#[async_trait::async_trait]
impl Executor for AsJobs {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        self.0.run(cmd, log).await
    }
    fn sandbox(&self) -> String {
        "job:fake".into()
    }
    fn image(&self) -> String {
        self.0.image()
    }
    fn host(&self) -> String {
        self.0.host()
    }
}

/// A blob store whose module uploads (`put_file`) each take `delay`.
struct SlowUploads {
    inner: LocalBlobStore,
    delay: Duration,
    uploads: AtomicUsize,
}

#[async_trait::async_trait]
impl BlobStore for SlowUploads {
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        self.inner.put(bytes).await
    }
    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>> {
        self.inner.get(sha256).await
    }
    async fn exists(&self, sha256: &str) -> anyhow::Result<bool> {
        self.inner.exists(sha256).await
    }
    async fn put_file(&self, path: &Path) -> anyhow::Result<String> {
        tokio::time::sleep(self.delay).await;
        self.uploads.fetch_add(1, Ordering::SeqCst);
        self.inner.put_file(path).await
    }
}

fn config(work_root: PathBuf, blobs: PathBuf, lease_secs: i64, module_cache_secs: u64) -> Config {
    Config {
        database_url: String::new(),
        worker_id: "worker-test".into(),
        environments_dir: PathBuf::new(),
        environment_images: BTreeMap::new(),
        shared_module_replay: Default::default(),
        pair_groups: Default::default(),
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: None,
        warm_placement_canary: false,
        first_placement_spread: Default::default(),
        pair_readers_prestage_canary: false,
        fast_terminal_poll_canary: false,
        early_reader_seed_canary: false,
        dependency_base_capture: None,
        dependency_trial: None,
        registry_policy: None,
        default_environment: None,
        projects: vec![],
        sweep_sample_secs: 86_400,
        sweep_sample_size: 20,
        blobs: Blobs::Local(blobs),
        log_key: None,
        rekor: None,
        executor: "local".into(),
        sandbox: "none".into(),
        work_root,
        classes: BTreeMap::from([("M".to_string(), 1)]),
        elastic_classes: None,
        interactive: Default::default(),
        slots: Default::default(),
        max_runs: None,
        lease_secs,
        shutdown_grace_secs: 1,
        adopt_secs: 0,
        room_wait_secs: 21_600,
        head_interval_secs: 3_600,
        fast_signing_cadence: false,
        http_addr: None,
        metrics_addr: None,
        keep_exports_up_to: 0,
        analysis_in_child: true,
        analysis_memory_bytes: qed_verify::pipeline::analyze::DEFAULT_MEMORY_BYTES,
        fc_post_seal: false,
        analyses_at_once: qed_verify::pipeline::analyze::DEFAULT_AT_ONCE,
        module_cache_secs,
        pisa_url: None,
        namespace: "qed".into(),
        verify_image: String::new(),
        runtime_class: String::new(),
    }
}

fn file(module: &str, text: &str) -> serde_json::Value {
    json!({"module": module, "path": format!("{module}.lean"), "text": text})
}

/// The tests run one at a time: the lease test's short lease must not wait on another test's run
/// for its heartbeat.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A worker on the fake toolchain, a database and a blob store whose module uploads are slow.
struct Harness {
    pool: PgPool,
    app: App,
    blobs: Arc<SlowUploads>,
    env: Environment,
    dir: tempfile::TempDir,
}

impl Harness {
    async fn new(
        lease_secs: i64,
        upload_delay: Duration,
        module_cache_secs: u64,
    ) -> Option<Harness> {
        let pool = pool().await?;
        let dir = tempfile::Builder::new()
            .prefix("qed-lease-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let root = dir.path();
        let (env, reference) = environment(root);
        let blobs = Arc::new(SlowUploads {
            inner: LocalBlobStore::new(root.join("blobs")),
            delay: upload_delay,
            uploads: AtomicUsize::new(0),
        });
        std::fs::create_dir_all(root.join("work")).unwrap();
        let app = App {
            route_lease: None,
            registry_packages: None,
            // The worker's own binary parses each pair's exports, as in production.
            analyzer: Arc::new(qed_verify::pipeline::Analyzer::child(
                env!("CARGO_BIN_EXE_qed-worker").into(),
                qed_verify::pipeline::analyze::DEFAULT_MEMORY_BYTES,
                qed_verify::pipeline::analyze::DEFAULT_AT_ONCE,
            )),
            sent_alone: Default::default(),
            pool: pool.clone(),
            config: config(
                root.join("work"),
                root.join("blobs"),
                lease_secs,
                module_cache_secs,
            ),
            environments: Environments {
                by_id: BTreeMap::from([(env.id.clone(), (env.clone(), reference, "fake".into()))]),
            },
            executor: Arc::new(AsJobs(LocalExecutor::new(Sandbox::None))),
            kube: None,
            blobs: blobs.clone(),
            signer: None,
            rekor: None,
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        Some(Harness {
            pool,
            app,
            blobs,
            env,
            dir,
        })
    }

    /// A queued pair candidate with two challenge modules.
    async fn candidate(&self, external_id: &str) -> Uuid {
        let spec = json!({"kind": "pair", "source": "s", "external_id": external_id, "origin": null,
            "challenge": [file("QedDefs", "-- definitions\n"),
                          file("QedStatement", "import QedDefs\n-- statement: A\n")],
            "solution": file("QedSubmission", "import QedStatement\n-- proves: A\n"),
            "target": "QED.Statement.main", "target_module": "QedStatement",
            "candidates": ["QED.solution"], "style": "statement", "theorem_names": []});
        sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, payload, state)
             values ('s', $1, 'pair', $2, 'queued') returning id",
        )
        .bind(external_id)
        .bind(json!({"spec": spec}))
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    /// Queue a verify job for `candidate` in the environment and claim it.
    async fn queue_and_claim(&self, candidate: Uuid) -> jobs::Job {
        sqlx::query("insert into jobs (kind, payload) values ('verify', $1)")
            .bind(json!({"candidate": candidate.to_string(), "environment": self.env.id}))
            .execute(&self.pool)
            .await
            .unwrap();
        self.claim().await
    }

    async fn claim(&self) -> jobs::Job {
        jobs::claim(
            &self.pool,
            &self.app.config.worker_id,
            &["verify".to_string()],
            &["M".to_string()],
            self.app.config.lease_secs,
        )
        .await
        .unwrap()
        .expect("the job")
    }

    async fn count(&self, sql: &str, candidate: Uuid) -> i64 {
        sqlx::query_scalar::<_, i64>(sql)
            .bind(candidate)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn records(&self, candidate: Uuid) -> i64 {
        self.count(
            "select count(*) from module_records m join verifications v on v.id = m.verification_id where v.candidate_id = $1",
            candidate,
        )
        .await
    }

    fn work_is_empty(&self) -> bool {
        std::fs::read_dir(self.dir.path().join("work"))
            .unwrap()
            .next()
            .is_none()
    }

    /// The challenge build steps of the latest verification of `candidate`.
    async fn builds(&self, candidate: Uuid) -> Vec<StepRecord> {
        let att: serde_json::Value = sqlx::query_scalar(
            "select v.attestation from verifications v
             join log_entries l on l.verification_id = v.id
             where v.candidate_id = $1 order by l.seq desc limit 1",
        )
        .bind(candidate)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        let att: qed_core::attestation::Attestation = serde_json::from_value(att).unwrap();
        att.steps
            .into_iter()
            .filter(|s| s.name.starts_with(module::BUILD_STEP_PREFIX))
            .collect()
    }
}

#[tokio::test]
async fn a_slow_module_cache_never_costs_a_completed_run_its_verdict() {
    let _one = ONE_AT_A_TIME.lock().await;
    // Two challenge modules, each upload slower than the whole lease.
    let lease_secs = 3;
    let Some(h) = Harness::new(lease_secs, Duration::from_millis(3_500), 120).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let candidate = h.candidate("pair").await;
    let job = h.queue_and_claim(candidate).await;

    // Housekeeping releases expired leases all the while, as the worker's loop does.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let released = Arc::new(AtomicUsize::new(0));
    let housekeeping = {
        let (pool, stop, released) = (h.pool.clone(), stop.clone(), released.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                if let Ok(n) = jobs::release_expired(&pool, false).await {
                    released.fetch_add(n as usize, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    let result = qed_worker::verify::run(&h.app, &job).await;
    stop.store(true, Ordering::SeqCst);
    housekeeping.await.unwrap();
    result.expect("the run is recorded");

    assert_eq!(released.load(Ordering::SeqCst), 0, "no lease ran out");
    assert_eq!(
        h.count(
            "select count(*) from verifications where candidate_id = $1 and result = 'pass'",
            candidate
        )
        .await,
        1,
        "the verdict is recorded exactly once"
    );
    assert_eq!(
        h.count("select count(*) from log_entries l join verifications v on v.id = l.verification_id where v.candidate_id = $1", candidate).await,
        1
    );
    assert_eq!(
        h.count(
            "select count(*) from runs where candidate_id = $1 and state = 'finished'",
            candidate
        )
        .await,
        1
    );
    assert_eq!(
        h.count(
            "select count(*) from runs where candidate_id = $1 and state <> 'finished'",
            candidate
        )
        .await,
        0,
        "no run abandoned"
    );
    let (state, attempts): (String, i32) =
        sqlx::query_as("select state, attempts from jobs where id = $1")
            .bind(job.id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), attempts), ("done", 1));
    assert_eq!(h.blobs.uploads.load(Ordering::SeqCst), 2);
    assert_eq!(
        h.records(candidate).await,
        2,
        "the modules are recorded after the verdict"
    );
    assert!(h.work_is_empty(), "the run's directory is gone");
}

/// Each module is recorded once its own upload is done, and storing stops at the budget
/// (`QED_MODULE_CACHE_SECS`): what was recorded by then stays, and the rest is left out.
#[tokio::test]
async fn the_module_cache_budget_keeps_what_it_recorded_and_leaves_out_the_rest() {
    let _one = ONE_AT_A_TIME.lock().await;
    // The first upload ends at 0.7 s, inside the budget of 1 s; the second would end at 1.4 s.
    let Some(h) = Harness::new(60, Duration::from_millis(700), 1).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let candidate = h.candidate("pair").await;
    let job = h.queue_and_claim(candidate).await;
    let started = std::time::Instant::now();
    qed_worker::verify::run(&h.app, &job)
        .await
        .expect("the run is recorded");
    let after_verdict = started.elapsed();
    assert_eq!(
        h.count(
            "select count(*) from verifications where candidate_id = $1 and result = 'pass'",
            candidate
        )
        .await,
        1
    );
    assert_eq!(
        h.blobs.uploads.load(Ordering::SeqCst),
        1,
        "one upload ended in time"
    );
    assert_eq!(
        h.records(candidate).await,
        1,
        "the module stored in time is recorded"
    );
    assert!(h.work_is_empty(), "the run's directory is gone");
    assert!(
        after_verdict < Duration::from_secs(30),
        "storing stopped at its budget, after {after_verdict:?}"
    );
}

/// A database lock may delay the optional module insert, but never the recorded verdict or
/// the cache phase past its budget.
#[tokio::test]
async fn the_module_cache_budget_bounds_database_recording() {
    let _one = ONE_AT_A_TIME.lock().await;
    let Some(h) = Harness::new(60, Duration::ZERO, 1).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let candidate = h.candidate("pair").await;
    let job = h.queue_and_claim(candidate).await;
    // A regular maintenance lock allows lookups but delays module inserts until it is released.
    let mut maintenance = h.pool.begin().await.unwrap();
    sqlx::query("lock table module_records in share mode")
        .execute(&mut *maintenance)
        .await
        .unwrap();
    let release = async {
        // Wait until the pipeline has recorded the verdict and started its cache phase.
        tokio::time::timeout(Duration::from_secs(20), async {
            while h.blobs.uploads.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the cache phase began");
        let cache_started = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_secs(3)).await;
        maintenance.rollback().await.unwrap();
        cache_started
    };
    let run = async {
        let result = qed_worker::verify::run(&h.app, &job).await;
        (result, tokio::time::Instant::now())
    };
    let ((result, finished), cache_started) = tokio::join!(run, release);
    result.expect("the verdict is recorded");
    assert!(
        finished.saturating_duration_since(cache_started) < Duration::from_secs(2),
        "the worker must stop well before the maintenance lock is released"
    );
    assert_eq!(
        h.records(candidate).await,
        0,
        "the insert exceeded its budget"
    );
    assert_eq!(
        h.count(
            "select count(*) from verifications where candidate_id = $1 and result = 'pass'",
            candidate
        )
        .await,
        1
    );
    assert_eq!(h.blobs.uploads.load(Ordering::SeqCst), 1);
    assert!(h.work_is_empty());
    // Check every currently open connection, including the one whose insert timed out.
    let mut connections = Vec::new();
    for _ in 0..h.pool.size() {
        let mut conn = h.pool.acquire().await.unwrap();
        let timeout: String = sqlx::query_scalar("show statement_timeout")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(
            timeout, "1min",
            "the cache timeout is not retained in the pool"
        );
        connections.push(conn);
    }
}

/// A run of inputs that already have a verdict, as a sweep queues it, builds every module from
/// source and reuses none, not even its own earlier run's; another candidate with the same
/// challenge still reuses them. A rebuild to other bytes is reported.
#[tokio::test]
async fn a_run_that_rechecks_a_verdict_builds_every_module_from_source() {
    let _one = ONE_AT_A_TIME.lock().await;
    let Some(h) = Harness::new(60, Duration::ZERO, 120).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let first = h.candidate("first").await;
    let job = h.queue_and_claim(first).await;
    qed_worker::verify::run(&h.app, &job).await.unwrap();
    assert_eq!(h.records(first).await, 2);

    // Another candidate with the same challenge reuses both modules.
    let other = h.candidate("other").await;
    let job = h.queue_and_claim(other).await;
    qed_worker::verify::run(&h.app, &job).await.unwrap();
    let builds = h.builds(other).await;
    assert_eq!(builds.len(), 2);
    assert!(
        builds
            .iter()
            .all(|s| s.outputs.contains_key(module::REUSED_FROM) && s.sandbox == "trusted"),
        "{builds:?}"
    );

    // The daily sample picks the first candidate again; its `lean` now writes other bytes.
    let lean = h.app.environments.by_id[&h.env.id]
        .0
        .toolchain_dir
        .join("bin/lean");
    script(&lean, "{ echo compiled; echo again; cat \"$5\"; } > \"$4\"");
    sqlx::query("update candidates set state = 'verified' where id = $1")
        .bind(first)
        .execute(&h.pool)
        .await
        .unwrap();
    let queued =
        qed_worker::sweep::enqueue_verify(&h.pool, &[first], "sweep-test", 200, Some(&h.env.id))
            .await
            .unwrap();
    assert_eq!(queued, 1);
    let job = h.claim().await;
    qed_worker::verify::run(&h.app, &job).await.unwrap();
    assert_eq!(
        h.count(
            "select count(*) from verifications where candidate_id = $1 and result = 'pass'",
            first
        )
        .await,
        2
    );
    let builds = h.builds(first).await;
    assert_eq!(builds.len(), 2);
    for s in &builds {
        assert!(
            !s.outputs.contains_key(module::REUSED_FROM)
                && !s.outputs.contains_key(module::REUSE_REFUSED)
                && s.sandbox == "job:fake",
            "built from source, with no lookup: {s:?}"
        );
    }
    let metrics = qed_worker::metrics::render();
    assert!(
        metrics
            .lines()
            .any(|l| l.starts_with("qed_module_rebuilds_total{bytes=\"different\"}")),
        "the rebuild to other bytes is reported:\n{metrics}"
    );
    // The first record of the key stays.
    let defs_key = builds[0].outputs[module::MODULE_KEY].as_str().unwrap();
    let kept: String =
        sqlx::query_scalar("select compiled_sha256 from module_records where key = $1")
            .bind(defs_key)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_ne!(
        Some(kept.as_str()),
        builds[0].outputs["olean_sha256"].as_str()
    );
}

/// Make the harness's environment the library environment `id` on library image `image`: two
/// modules of a library, compiled into the image, under the run's own.
fn library_environment(h: &mut Harness, id: &str, image: &str) {
    let lib = h.dir.path().join("library/lib/lean");
    std::fs::create_dir_all(lib.join("Lib")).unwrap();
    std::fs::write(lib.join("Lib.olean"), b"lib").unwrap();
    std::fs::write(lib.join("Lib/A.olean"), b"lib").unwrap();
    let (mut env, reference, sha) = h.app.environments.by_id.remove(&h.env.id).unwrap();
    env.id = id.into();
    env.lean_path = vec![lib];
    env.packages = BTreeMap::from([("lib".to_string(), "0".repeat(40))]);
    env.images.insert("environment".into(), image.to_string());
    env.module_check_parts = true;
    h.app
        .environments
        .by_id
        .insert(env.id.clone(), (env.clone(), reference, sha));
    h.env = env;
}

/// A run on the library image QED takes as given (ADR 0058) records that basis in its sealed
/// attestation, from the environment the worker loaded, and both counted kernels judge its
/// declaration without a replay set. The same run on an image the table does not name records
/// none, and its kernels count for nothing (ADR 0021).
#[tokio::test]
async fn a_library_run_counts_its_kernels_only_on_an_image_taken_as_given() {
    let _one = ONE_AT_A_TIME.lock().await;
    let given = &qed_core::library_basis::GIVEN[0];
    let given_image = format!("ghcr.io/stubbi/qed-env@sha256:{}", given.image_sha256);
    let other_image = format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64));
    for (image, counted) in [(&given_image, true), (&other_image, false)] {
        let Some(mut h) = Harness::new(60, Duration::ZERO, 0).await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        library_environment(&mut h, given.environment, image);
        let candidate = h.candidate("library").await;
        let job = h.queue_and_claim(candidate).await;
        qed_worker::verify::run(&h.app, &job).await.unwrap();
        let (kernels, attestation): (serde_json::Value, serde_json::Value) = sqlx::query_as(
            "select d.kernels, v.attestation from declarations d
             join verifications v on v.id = d.verification_id
             where v.candidate_id = $1 order by v.finished_at desc limit 1",
        )
        .bind(candidate)
        .fetch_one(&h.pool)
        .await
        .unwrap();
        assert!(attestation.get("library_replay").is_none(), "no replay set");
        let library = &attestation["environment"]["library"];
        if counted {
            assert_eq!(library["basis"], "given");
            assert_eq!(library["image"], image.as_str());
            assert_eq!(library["decision"], qed_core::library_basis::DECISION);
            assert_eq!(
                kernels,
                json!({"kernel:kernel-a": "accepted", "kernel:kernel-b": "accepted"}),
                "both counted kernels judge the declaration"
            );
        } else {
            assert!(library.is_null(), "{library}");
            assert_eq!(kernels, json!({}), "no kernel counts");
        }
    }
}

/// A public candidate whose run passed in the environment of a library QED now takes as given,
/// but was recorded without a basis for that library, runs once more (ADR 0058): housekeeping
/// queues one `library-given` sweep for the image, under a key that names it, and that sweep job
/// queues one verify job for the candidate, whose run records the basis and lists. A second
/// pass, or a candidate a verify job already works on, queues nothing, and a private candidate is
/// left to its client. The sweep reads candidates a page at a time (review of #343, round 3).
#[tokio::test]
async fn a_public_run_recorded_without_a_basis_runs_once_more() {
    let _one = ONE_AT_A_TIME.lock().await;
    let Some(mut h) = Harness::new(60, Duration::ZERO, 0).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let given = &qed_core::library_basis::GIVEN[0];
    let given_image = format!("ghcr.io/stubbi/qed-env@sha256:{}", given.image_sha256);
    // Runs recorded before the change: the record names no basis for the library.
    library_environment(
        &mut h,
        given.environment,
        &format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64)),
    );
    let mut before = Vec::new();
    for name in ["public", "private", "busy", "second"] {
        let candidate = h.candidate(name).await;
        let job = h.queue_and_claim(candidate).await;
        qed_worker::verify::run(&h.app, &job).await.unwrap();
        before.push(candidate);
    }
    let [public, private, busy, second] = before[..] else {
        unreachable!()
    };
    sqlx::query("update candidates set visibility = 'private' where id = $1")
        .bind(private)
        .execute(&h.pool)
        .await
        .unwrap();
    sqlx::query("insert into jobs (kind, payload, run_after) values ('verify', $1, now() + interval '1 hour')")
        .bind(json!({"candidate": busy.to_string(), "environment": h.env.id}))
        .execute(&h.pool)
        .await
        .unwrap();

    library_environment(&mut h, given.environment, &given_image);
    let queued = |candidate: Uuid| {
        let pool = h.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from jobs where kind = 'verify' and state = 'queued'
                 and payload->>'candidate' = $1",
            )
            .bind(candidate.to_string())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // Housekeeping queues the sweep once for the image, under a key that names it.
    let key = format!(
        "sweep:library-given:{}:{}",
        given.environment, given.image_sha256
    );
    let keyed = || {
        let pool = h.pool.clone();
        let key = key.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "select count(*) from jobs where kind = 'sweep' and idempotency_key = $1
                 and payload = $2",
            )
            .bind(key)
            .bind(json!({
                "reason": "library-given",
                "environment": given.environment,
                "digest": given.image_sha256,
            }))
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    qed_worker::sweep::schedule(&h.app).await.unwrap();
    qed_worker::sweep::schedule(&h.app).await.unwrap();
    assert_eq!(keyed().await, 1, "one sweep for the image");
    // The other sweeps housekeeping queues are not this test's.
    sqlx::query("delete from jobs where kind = 'sweep' and idempotency_key <> $1")
        .bind(&key)
        .execute(&h.pool)
        .await
        .unwrap();
    // A page of one candidate reads them all, one page after another, and queues each once.
    assert_eq!(
        qed_worker::sweep::library_given(
            &h.pool,
            given.environment,
            given.image_sha256,
            "paged",
            1
        )
        .await
        .unwrap(),
        2,
        "the two public candidates without a job"
    );
    assert_eq!((queued(public).await, queued(second).await), (1, 1));
    sqlx::query(
        "delete from jobs where kind = 'verify' and idempotency_key like 'verify:%:paged:%'",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let sweep = jobs::claim(
        &h.pool,
        &h.app.config.worker_id,
        &["sweep".to_string()],
        &["S".to_string()],
        h.app.config.lease_secs,
    )
    .await
    .unwrap()
    .expect("the sweep");
    qed_worker::sweep::run(&h.app, &sweep).await.unwrap();
    let state: String = sqlx::query_scalar("select state from jobs where id = $1")
        .bind(sweep.id)
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(state, "done");
    assert_eq!(queued(public).await, 1);
    assert_eq!(queued(private).await, 0, "a private item is its client's");
    assert_eq!(queued(busy).await, 1, "only the job it had");
    assert_eq!(queued(second).await, 1);
    assert_eq!(
        qed_worker::sweep::library_given(
            &h.pool,
            given.environment,
            given.image_sha256,
            &format!("sweep-{}", sweep.id),
            qed_worker::sweep::LIBRARY_GIVEN_PAGE
        )
        .await
        .unwrap(),
        0,
        "the same sweep again queues nothing"
    );
    // The rest of the test follows the public candidate's job alone; the job of the run before
    // the change stays, since its run refers to it.
    sqlx::query(
        "delete from jobs where kind = 'verify' and state = 'queued' and payload->>'candidate' = $1",
    )
        .bind(second.to_string())
        .execute(&h.pool)
        .await
        .unwrap();

    let job = h.claim().await;
    assert_eq!(job.payload["candidate"], public.to_string());
    qed_worker::verify::run(&h.app, &job).await.unwrap();
    let runs: i64 =
        sqlx::query_scalar("select count(*) from verifications where candidate_id = $1")
            .bind(public)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(runs, 2, "the run before the change and the new one");
    // A run's finished_at has whole seconds, and both runs of the candidate may end in one.
    let (kernels, basis): (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "select d.kernels, v.attestation->'environment'->'library'->'basis' from declarations d
         join verifications v on v.id = d.verification_id
         where v.candidate_id = $1 order by v.created_at desc limit 1",
    )
    .bind(public)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(basis, "given");
    assert_eq!(
        kernels,
        json!({"kernel:kernel-a": "accepted", "kernel:kernel-b": "accepted"})
    );
    assert_eq!(
        qed_worker::sweep::library_given(
            &h.pool,
            given.environment,
            given.image_sha256,
            "s2",
            qed_worker::sweep::LIBRARY_GIVEN_PAGE
        )
        .await
        .unwrap(),
        1,
        "the second candidate, whose job this test took away, and not the public one"
    );
    assert_eq!(
        queued(public).await,
        0,
        "its latest run names the basis, so SQL leaves it out"
    );
    assert_eq!(queued(second).await, 1);
}

/// [`AsJobs`], but every kernel step says a slot served it, under a lease `slot_leases` never made.
struct UnleasedSlots(AsJobs);

#[async_trait::async_trait]
impl Executor for UnleasedSlots {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        // A kernel of several modules runs them in one shell script: its binary is an argument.
        let kernel = cmd.argv.iter().any(|a| a.contains("/tools/kernel-"));
        let mut outcome = self.0.run(cmd, log).await?;
        if kernel {
            outcome.slot = Some(qed_verify::slot::Placement {
                sandbox: "slot:gvisor-qed".into(),
                role: "kernel".into(),
                pool: "0123456789abcdef".into(),
                pod: "qed-slot-unleased".into(),
                lease: Uuid::new_v4(),
                generation: 1,
                ready_ms: 0,
                attach_ms: 0,
                exit_to_watch_ms: 0,
            });
        }
        Ok(outcome)
    }
    fn sandbox(&self) -> String {
        self.0.sandbox()
    }
    fn image(&self) -> String {
        self.0.image()
    }
    fn host(&self) -> String {
        self.0.host()
    }
}

/// A run whose steps name a slot lease is recorded only with that lease recorded in the same
/// transaction (`slot_leases::record` in `verify::record_run`): one that `slot_leases` does not
/// hold, ended, for this claim, step and pod, leaves the run unrecorded.
#[tokio::test]
async fn a_run_naming_a_slot_lease_it_does_not_hold_is_not_recorded() {
    let _one = ONE_AT_A_TIME.lock().await;
    let Some(mut h) = Harness::new(120, Duration::ZERO, 120).await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    h.app.executor = Arc::new(UnleasedSlots(AsJobs(LocalExecutor::new(Sandbox::None))));
    let candidate = h.candidate("unleased").await;
    let job = h.queue_and_claim(candidate).await;
    let refused = qed_worker::verify::run(&h.app, &job)
        .await
        .expect_err("a record naming an unheld lease");
    assert!(format!("{refused:#}").contains("no lease"), "{refused:#}");
    assert_eq!(
        h.count(
            "select count(*) from verifications where candidate_id = $1",
            candidate
        )
        .await,
        0
    );
}
