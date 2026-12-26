//! Checks of submitted exports end to end against Postgres, with test doubles for the seams whose
//! work has not landed (`seams`): the paths and the fallback, the limits and the budget, the
//! attestation's fields, reuse, known declarations, and the lease fences.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::{
    Attestation, DeclarationsDigest, EnvironmentRecord, ReusedEntry, ReusedKernel, Subject,
};
use qed_core::blob::{BlobStore, LocalBlobStore};
use qed_core::db::export_checks::{self as db, Created};
use qed_core::db::jobs;
use qed_core::export_check::rules::{Ended, Limit};
use qed_core::export_check::{
    Accounts, JOB_KIND, KernelTime, Request, Serving, Stored, Subject as Asks, Target, Via,
    Visibility, budget,
};
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::seams::{
    Declared, Hit, KernelJob, KernelRun, Kernels, Read, ReadClaim, ReadError, Reader, Registry,
    Reuse,
};
use super::*;

const ENV: &str = "v4.33.1-fc-9097e2f9";
const IMAGE: &str = "ghcr.io/stubbi/qed-env@sha256:ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654";

/// The environment's counted kernels, by name and binary.
fn counted_kernels() -> Vec<(String, String)> {
    vec![
        ("leanchecker".into(), "b1".repeat(32)),
        ("lean4lean".into(), "b3".repeat(32)),
    ]
}

/// A request in `env` from nobody in particular, as the intake would make it.
pub(crate) fn request_in(env: &str) -> Request {
    Request {
        owner: Uuid::nil(),
        candidate: None,
        environment: env.into(),
        export: Stored {
            sha256: "00".repeat(32),
            bytes: 0,
        },
        source: None,
        module: "Submission".into(),
        imports: Vec::new(),
        subject: Asks::Pair {
            target: Target::Library {
                name: "Erdos.erdos_1".into(),
            },
            expected: vec!["OMA.solution".into(), "OMA.disproof".into()],
            style: "theorem".into(),
        },
        namespace: "lefttosolve/pr-1".into(),
        visibility: Visibility::Private,
        kernel_time: KernelTime::Check,
        fresh: false,
        via: Via::Rest,
    }
}

fn analyze_step(verdict: StepVerdict) -> StepRecord {
    StepRecord {
        idx: 0,
        name: "analyze".into(),
        kind: StepKind::Analyze,
        command: Vec::new(),
        image: String::new(),
        sandbox: "worker".into(),
        started_at: steps::now(),
        finished_at: steps::now(),
        wall_ms: 3,
        cpu_ms: 3,
        peak_memory_bytes: 0,
        exit_code: None,
        signal: None,
        verdict,
        counts: true,
        reason: if verdict == StepVerdict::Rejected {
            "OMA.solution does not state Erdos.erdos_1".into()
        } else {
            String::new()
        },
        log: None,
        outputs: BTreeMap::new(),
    }
}

/// What a reader makes of the test export: a canonical file in `work` and one theorem.
pub(crate) fn read_of(work: &Path) -> Read {
    let canonical = work.join("canonical");
    std::fs::write(&canonical, b"canonical lines\n").unwrap();
    Read {
        resolved: None,
        entries: Vec::new(),
        canonical,
        canonical_sha256: qed_core::sha256_hex(b"canonical lines\n"),
        canonical_bytes: 16,
        form: "qed.canonical-export/v1".into(),
        library_modules: vec!["FormalConjectures.ErdosProblems.1".into()],
        image: IMAGE.into(),
        name_table_sha256: "4e".repeat(32),
        target_sha256: Some("c1".repeat(32)),
        declarations: vec![Declared {
            name: "OMA.solution".into(),
            kind: "theorem".into(),
            statement_sha256: "5a".repeat(32),
            closure_sha256: "c2".repeat(32),
            entry_sha256: "e1".repeat(32),
            axioms: vec!["propext".into()],
        }],
        digest: DeclarationsDigest {
            count: 1,
            sha256: "d1".repeat(32),
        },
        claim: ReadClaim {
            theorem: Some("OMA.solution".into()),
            polarity: Some("proof".into()),
            target: Some("Erdos.erdos_1".into()),
            axioms: vec!["propext".into()],
            conditional: false,
        },
        step: analyze_step(StepVerdict::Ok),
    }
}

/// The canonical export the reader double writes for the export with SHA-256 `export_sha256`:
/// one per export, as a real reader's is.
fn canonical_of(export_sha256: &str) -> Vec<u8> {
    format!("canonical lines of {export_sha256}\n").into_bytes()
}

/// The reader double: the verdict or refusal it holds, for every export, and a change to what it
/// reads.
struct FakeReader(
    Mutex<Result<StepVerdict, ReadError>>,
    Mutex<Option<fn(&mut Read)>>,
);

#[async_trait]
impl Reader for FakeReader {
    async fn read(&self, _: &Request, export: &Path, work: &Path) -> Result<Read, ReadError> {
        assert!(export.is_file(), "the reader reads the stored export");
        let verdict = self.0.lock().unwrap().clone()?;
        let mut read = read_of(work);
        let canonical = canonical_of(&qed_core::sha256_hex(&std::fs::read(export).unwrap()));
        std::fs::write(&read.canonical, &canonical).unwrap();
        read.canonical_sha256 = qed_core::sha256_hex(&canonical);
        read.canonical_bytes = canonical.len() as u64;
        read.step = analyze_step(verdict);
        if let Some(change) = *self.1.lock().unwrap() {
            change(&mut read);
        }
        Ok(read)
    }
}

type During = Box<dyn FnOnce() -> futures::future::BoxFuture<'static, ()> + Send>;

/// A kernel double: each `run` takes the next scripted list of ends, one per counted kernel.
struct FakeKernels {
    ready: bool,
    script: Mutex<VecDeque<Vec<Ended>>>,
    /// Each run's limit, and whether a fence came with it.
    calls: Mutex<Vec<Limit>>,
    /// Run before the kernels end: a test's way to lose the lease mid-run.
    during: Mutex<Option<During>>,
    /// The names the next run reports its kernels by, instead of the environment's two.
    names: Mutex<Option<Vec<&'static str>>>,
    /// The next run finds no room in the cluster.
    no_room: Mutex<Option<crate::room::NoRoom>>,
    /// How many more looks find it not ready.
    waits: Mutex<usize>,
    /// How often a check asked for it, and looked again.
    asked: Mutex<(usize, usize)>,
}

impl FakeKernels {
    fn new(ready: bool, script: Vec<Vec<Ended>>) -> Arc<FakeKernels> {
        Arc::new(FakeKernels {
            ready,
            script: Mutex::new(script.into()),
            calls: Mutex::new(Vec::new()),
            during: Mutex::new(None),
            names: Mutex::new(None),
            no_room: Mutex::new(None),
            waits: Mutex::new(0),
            asked: Mutex::new((0, 0)),
        })
    }
    fn ready_after(self: Arc<Self>, looks: usize) -> Arc<Self> {
        *self.waits.lock().unwrap() = looks;
        self
    }
    fn asked(&self) -> (usize, usize) {
        *self.asked.lock().unwrap()
    }
    fn limits(&self) -> Vec<Limit> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Kernels for FakeKernels {
    async fn ready(&self, _: &Request) -> bool {
        self.ready
    }
    async fn ready_for(&self, _: &Request, _: &Read, _: Uuid) -> bool {
        self.asked.lock().unwrap().0 += 1;
        self.ready && *self.waits.lock().unwrap() == 0
    }
    async fn still_ready_for(&self, _: &Request, _: &Read, _: Uuid) -> bool {
        self.asked.lock().unwrap().1 += 1;
        let mut waits = self.waits.lock().unwrap();
        *waits = waits.saturating_sub(1);
        self.ready && *waits == 0
    }
    async fn run(&self, job: KernelJob<'_>) -> Attempted {
        assert!(
            job.read.canonical.starts_with(job.work),
            "the kernels read the run's copy"
        );
        assert!(job.fence.is_some());
        self.calls.lock().unwrap().push(job.limit);
        let during = self.during.lock().unwrap().take();
        if let Some(f) = during {
            f().await;
        }
        let ends = self.script.lock().unwrap().pop_front().unwrap_or_default();
        let names = self.names.lock().unwrap().take();
        let no_room = self.no_room.lock().unwrap().take();
        let runs = ends
            .into_iter()
            .enumerate()
            .map(|(i, ended)| {
                let mut step = analyze_step(StepVerdict::Skipped);
                step.idx = job.first_idx + i as u32;
                let name = names
                    .as_ref()
                    .map_or(["leanchecker", "lean4lean"][i % 2], |n| n[i]);
                step.name = format!("kernel:{name}");
                step.kind = StepKind::Kernel;
                if !job.read.entries.is_empty() {
                    step.image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a1".repeat(32));
                    step.outputs
                        .insert("parser".into(), super::builds::fixture(name).1.into());
                }
                step.cpu_ms = ended.cpu_ms;
                step.exit_code = ended.exit_code;
                step.reason = String::new();
                KernelRun {
                    step,
                    ended,
                    slot: self.ready.then(|| "generic".to_string()),
                    finalize: self.ready.then(|| Duration::from_millis(400)),
                }
            })
            .collect();
        Attempted { runs, no_room }
    }
}

fn accepted(cpu_ms: u64) -> Ended {
    Ended {
        exit_code: Some(0),
        cpu_ms,
        ..Ended::default()
    }
}

fn rejected() -> Ended {
    Ended {
        exit_code: Some(1),
        cpu_ms: 800,
        ..Ended::default()
    }
}

fn timed_out() -> Ended {
    Ended {
        exit_code: None,
        cpu_ms: 30_000,
        wall_ms: 30_000,
        timed_out: true,
        fault: false,
    }
}

fn faulted() -> Ended {
    Ended {
        fault: true,
        ..Ended::default()
    }
}

/// ADR 0058's table: the test image of the test environment, while it holds `true`.
struct FakeGiven(Mutex<bool>);

impl seams::Given for FakeGiven {
    fn given(&self, environment: &str, image: &str) -> bool {
        *self.0.lock().unwrap() && environment == ENV && image == IMAGE
    }
}

#[derive(Default)]
struct FakeRegistry {
    known: Mutex<Option<Vec<ReusedEntry>>>,
    recorded: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl Registry for FakeRegistry {
    async fn known(&self, _: &Request, _: &Read) -> anyhow::Result<Option<Vec<ReusedEntry>>> {
        Ok(self.known.lock().unwrap().clone())
    }
    async fn record(&self, _: &Request, _: &Read, v: Uuid, _: &[KernelRun]) -> anyhow::Result<()> {
        self.recorded.lock().unwrap().push(v);
        Ok(())
    }
}

/// #325's table, in memory.
#[derive(Default)]
struct FakeReuse(Mutex<HashMap<(Uuid, String, String), Uuid>>);

#[async_trait]
impl Reuse for FakeReuse {
    async fn lookup(&self, owner: Uuid, spec: &str, table: &str) -> anyhow::Result<Option<Hit>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&(owner, spec.to_string(), table.to_string()))
            .map(|v| Hit {
                verification_id: *v,
                result: "pass".into(),
            }))
    }
    async fn record(&self, owner: Uuid, spec: &str, table: &str, v: Uuid) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap()
            .insert((owner, spec.to_string(), table.to_string()), v);
        Ok(())
    }
}

struct Setup {
    pool: PgPool,
    _root: tempfile::TempDir,
    blobs: Arc<LocalBlobStore>,
    owner: Uuid,
    reader: Arc<FakeReader>,
    slots: Arc<FakeKernels>,
    steps: Arc<FakeKernels>,
    registry: Arc<FakeRegistry>,
    reuse: Arc<FakeReuse>,
    given: Arc<FakeGiven>,
    /// The environment's counted kernels as the checker knows them.
    counted: Mutex<Vec<(String, String)>>,
    serving: Serving,
}

pub(super) fn environment() -> EnvironmentRecord {
    EnvironmentRecord {
        id: ENV.into(),
        toolchain: "leanprover/lean4:v4.33.1".into(),
        lean_githash: "9097e2f9".into(),
        packages: BTreeMap::new(),
        images: BTreeMap::from([(LIBRARY_ROLE.into(), IMAGE.into())]),
        tools: counted_kernels()
            .into_iter()
            .map(|(name, sha256)| qed_core::attestation::Tool {
                name,
                version: "1".into(),
                sha256,
                from: "test".into(),
            })
            .collect(),
        verifier: "qed-verify test".into(),
        verifier_sha256: "ee".repeat(32),
        kernel_profile: "fc".into(),
        library: qed_core::library_basis::LibraryRecord::of(ENV, Some(IMAGE)),
    }
}

async fn setup(slots: Arc<FakeKernels>, steps: Arc<FakeKernels>) -> Option<Setup> {
    let pool = crate::testing::pool().await?;
    sqlx::query("insert into environments (id, toolchain, image_digest) values ($1, 'leanprover/lean4:v4.33.1', $2)")
        .bind(ENV)
        .bind(IMAGE)
        .execute(&pool)
        .await
        .unwrap();
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, display_name) values ('agent', 'checks') returning id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let blobs = Arc::new(LocalBlobStore::new(root.path().join("blobs")));
    Some(Setup {
        pool,
        _root: root,
        blobs,
        owner,
        reader: Arc::new(FakeReader(
            Mutex::new(Ok(StepVerdict::Ok)),
            Mutex::new(None),
        )),
        slots,
        steps,
        registry: Arc::new(FakeRegistry::default()),
        reuse: Arc::new(FakeReuse::default()),
        given: Arc::new(FakeGiven(Mutex::new(true))),
        counted: Mutex::new(counted_kernels()),
        serving: Serving::only([ENV]),
    })
}

impl Setup {
    fn checker(&self) -> Checker {
        let work = self._root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        Checker {
            pool: self.pool.clone(),
            worker: "w".into(),
            lease_secs: 60,
            work_root: work,
            serving: self.serving.clone(),
            blobs: self.blobs.clone(),
            environments: BTreeMap::from([(ENV.to_string(), {
                let mut record = environment();
                for (tool, (name, binary)) in record
                    .tools
                    .iter_mut()
                    .zip(self.counted.lock().unwrap().iter())
                {
                    tool.name.clone_from(name);
                    tool.sha256.clone_from(binary);
                }
                record
            })]),
            counted: BTreeMap::from([(ENV.to_string(), self.counted.lock().unwrap().clone())]),
            given: self.given.clone(),
            room_wait_secs: 3600,
            reserved: 0,
            defects: &[],
            reader: self.reader.clone(),
            slots: self.slots.clone(),
            steps: self.steps.clone(),
            registry: self.registry.clone(),
            reuse: self.reuse.clone(),
            advisory: Arc::new(seams::NoAdvisory),
            journal: Arc::new(seams::WaitForSeal),
            trimmed_qualified: false,
        }
    }

    /// A request of the owner's for an export stored as the intake stores it.
    async fn request(&self) -> Request {
        let bytes = format!("{{\"qed\":\"delta {}\"}}\n", Uuid::new_v4()).into_bytes();
        let mut r = request_in(ENV);
        r.owner = self.owner;
        r.export = Stored {
            sha256: self.blobs.put(bytes.clone()).await.unwrap(),
            bytes: bytes.len() as u64,
        };
        r
    }

    /// Make a check of `r` and run its job to the end with this setup's checker.
    async fn check(&self, r: &Request) -> Uuid {
        let id = match db::create(&self.pool, &self.serving, r).await.unwrap() {
            Created::Started { id, .. } => id,
            other => panic!("the check did not start: {other:?}"),
        };
        let job = self.claim().await;
        assert_eq!(job.payload["check"], id.to_string());
        self.checker().run(&job).await.unwrap();
        id
    }

    async fn claim(&self) -> jobs::Job {
        jobs::claim(
            &self.pool,
            "w",
            &[JOB_KIND.into()],
            &["S".into(), "L".into()],
            60,
        )
        .await
        .unwrap()
        .expect("a check job")
    }

    async fn ended(&self, id: Uuid) -> db::Status {
        db::status(&self.pool, self.owner, id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn attestation(&self, id: Uuid) -> (Attestation, Value) {
        let row: (Value, String, String, Option<Uuid>) = sqlx::query_as(
            "select v.attestation, v.kind, v.visibility, v.owner_id from verifications v
             join export_checks c on c.verification_id = v.id where c.id = $1",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!(row.1, "export");
        assert_eq!(row.2, "private");
        assert_eq!(row.3, Some(self.owner));
        let a: Attestation = serde_json::from_value(row.0.clone()).unwrap();
        assert!(a.check_seal(), "the stored attestation is sealed");
        (a, row.0)
    }
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

macro_rules! setup_or_skip {
    ($slots:expr, $steps:expr) => {
        match setup($slots, $steps).await {
            Some(s) => s,
            None => {
                eprintln!("DATABASE_URL not set; skipped");
                return;
            }
        }
    };
}

#[tokio::test]
async fn with_slots_off_a_check_runs_as_step_pods_and_seals_every_field() {
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(true, vec![vec![accepted(1500), accepted(2500)]])
    );
    let r = s.request().await;
    let id = s.check(&r).await;
    let status = s.ended(id).await;
    assert_eq!(status.state, "ended");
    assert_eq!(status.outcome.as_deref(), Some("pass"));
    assert_eq!(status.code, None);
    assert!(s.slots.limits().is_empty(), "no slot was asked");
    assert_eq!(s.steps.limits(), vec![Limit::Check]);
    let (a, raw) = s.attestation(id).await;
    assert_eq!(a.claim.result, qed_core::run::RunResult::Pass);
    let Subject::Export(subject) = &a.subject else {
        panic!("the subject is not of the kind export");
    };
    // The library: the image by digest, its name table, and the basis `given`.
    assert_eq!(raw["subject"]["kind"], "export");
    assert_eq!(raw["subject"]["library"]["image"], IMAGE);
    assert_eq!(
        raw["subject"]["library"]["name_table_sha256"],
        "4e".repeat(32)
    );
    assert_eq!(raw["subject"]["library"]["basis"], "given");
    assert_eq!(subject.submitted, r.export);
    assert_eq!(subject.canonical.form, "qed.canonical-export/v1");
    assert_eq!(subject.module, "Submission");
    assert_eq!(subject.namespace, "lefttosolve/pr-1");
    assert_eq!(subject.asks, r.subject);
    assert_eq!(
        subject.target_sha256.as_deref(),
        Some("c1".repeat(32).as_str())
    );
    // How it ran: the path, the limit, each kernel's CPU.
    let record = a.export_check.as_ref().unwrap();
    assert_eq!(record.check, id.to_string());
    assert_eq!(record.via, "rest");
    assert_eq!(record.kernel_time, "check");
    assert_eq!(record.counted_result, "at_seal");
    // No advisory kernel ran: the record says so, and a step that does not count says why.
    assert_eq!(record.advisory, "none");
    assert_eq!(record.attempts.len(), 1);
    let attempt = &record.attempts[0];
    assert_eq!((attempt.number, attempt.path.as_str()), (1, "batch"));
    assert_eq!(attempt.why, "no_slot");
    assert_eq!(attempt.cpu_limit_s, 30);
    assert_eq!(
        attempt
            .kernels
            .iter()
            .map(|k| (k.end.as_str(), k.cpu_ms))
            .collect::<Vec<_>>(),
        vec![("accepted", 1500), ("accepted", 2500)]
    );
    assert_eq!(a.run.limits["kernel_cpu_s"], 30);
    assert_eq!(a.run.limits["advisory_cpu_s"], 30);
    let names: Vec<_> = a
        .steps
        .iter()
        .map(|s| (s.idx, s.name.as_str(), s.counts))
        .collect();
    assert_eq!(
        names,
        vec![
            (0, "analyze", true),
            (1, "kernel:leanchecker", true),
            (2, "kernel:lean4lean", true),
            (3, seams::NO_ADVISORY_STEP, false),
        ]
    );
    assert_eq!(a.steps[3].verdict, StepVerdict::Fault);
    // The log, the run, the job, the registry and the table.
    assert_eq!(count(&s.pool, "select count(*) from log_entries").await, 1);
    let run: (String, Option<String>) =
        sqlx::query_as("select state, result from runs where id = $1")
            .bind(status.run_id.unwrap())
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(run, ("finished".into(), Some("pass".into())));
    assert_eq!(
        count(&s.pool, "select count(*) from jobs where state = 'done'").await,
        1
    );
    assert_eq!(s.registry.recorded.lock().unwrap().len(), 1);
    assert_eq!(s.reuse.0.lock().unwrap().len(), 1);
}

fn assert_only_advisory_fault(a: &Attestation) {
    let advisory: Vec<_> = a
        .steps
        .iter()
        .filter(|s| !s.counts && s.kind == StepKind::Kernel)
        .map(|s| (s.name.as_str(), s.verdict))
        .collect();
    assert_eq!(
        advisory,
        vec![(seams::NO_ADVISORY_STEP, StepVerdict::Fault)]
    );
}

#[tokio::test]
async fn a_lane_fault_runs_again_as_step_pods() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![faulted(), accepted(900)]]),
        FakeKernels::new(true, vec![vec![accepted(1000), accepted(1100)]])
    );
    let id = s.check(&s.request().await).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    assert_eq!(s.slots.limits(), vec![Limit::Check]);
    assert_eq!(s.steps.limits(), vec![Limit::Check]);
    let (a, _) = s.attestation(id).await;
    let attempts = &a.export_check.as_ref().unwrap().attempts;
    assert_eq!(
        attempts
            .iter()
            .map(|t| (t.path.as_str(), t.why.as_str(), t.kernels[0].end.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("lane", "request", "fault"),
            ("batch", "lane_fault", "accepted")
        ]
    );
    assert_eq!(attempts[0].kernels[0].slot.as_deref(), Some("generic"));
    // Only the deciding attempt contributes counted kernels. The advisory fault is separate.
    assert_only_advisory_fault(&a);
    assert_eq!(
        a.steps
            .iter()
            .filter(|s| s.counts && s.kind == StepKind::Kernel)
            .count(),
        2
    );
    let status = s.ended(id).await;
    let path: String = sqlx::query_scalar("select path from export_checks where id = $1")
        .bind(id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(path, "batch");
    assert_eq!(status.state, "ended");
}

#[tokio::test]
async fn a_kernel_at_30_s_without_the_opt_in_ends_with_kernel_time_limit() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), timed_out()]]),
        FakeKernels::new(true, vec![])
    );
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    assert_eq!(status.code.as_deref(), Some("kernel_time_limit"));
    assert!(status.next_step.unwrap().contains("kernel_time \"batch\""));
    assert!(s.steps.limits().is_empty(), "no retry without the opt-in");
    let (a, _) = s.attestation(id).await;
    assert_eq!(a.claim.result, qed_core::run::RunResult::Fault);
    assert!(a.claim.reason.contains("30 s of CPU"), "{}", a.claim.reason);
    assert!(s.registry.recorded.lock().unwrap().is_empty());
    // A fault is no answer to a repeated request.
    assert!(s.reuse.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn with_the_opt_in_a_lane_time_limit_reserves_and_runs_with_the_step_limit() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![timed_out(), accepted(900)]]),
        // Kubernetes reports no CPU time: the first kernel took 95 s of its container's time.
        FakeKernels::new(
            true,
            vec![vec![
                Ended {
                    exit_code: Some(0),
                    wall_ms: 95_000,
                    ..Ended::default()
                },
                accepted(20_000)
            ]]
        )
    );
    // The owner's budget for the account (`qed-worker limits set`).
    qed_core::db::account_limits::set(
        &s.pool,
        &qed_core::db::account_limits::Target::Account {
            id: s.owner,
            handle: None,
        },
        &qed_core::db::account_limits::Change {
            values: vec![(
                qed_core::db::account_limits::Limit::KernelSecondsPast30sPerMonth,
                2 * budget::RESERVATION_SECS,
            )],
            ..Default::default()
        },
        "test",
    )
    .await
    .unwrap();
    let mut r = s.request().await;
    r.kernel_time = KernelTime::Batch;
    let id = s.check(&r).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    assert_eq!(s.slots.limits(), vec![Limit::Check]);
    assert_eq!(s.steps.limits(), vec![Limit::Step]);
    // Charged 65 s past the 30 s of the first kernel; nothing past the second's; nothing held.
    let ledger: (i64, i64) = sqlx::query_as(
        "select reserved_secs, charged_secs from export_check_budgets where account_id = $1",
    )
    .bind(s.owner)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(ledger, (0, 65));
    let (a, _) = s.attestation(id).await;
    let attempts = &a.export_check.as_ref().unwrap().attempts;
    assert_eq!(
        attempts
            .iter()
            .map(|t| (t.path.as_str(), t.why.as_str(), t.cpu_limit_s))
            .collect::<Vec<_>>(),
        vec![("lane", "request", 30), ("batch", "lane_time_limit", 1800)]
    );
}

#[tokio::test]
async fn with_the_opt_in_and_no_budget_left_the_check_ends_with_kernel_budget() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![timed_out(), accepted(900)]]),
        FakeKernels::new(true, vec![vec![accepted(1000), accepted(1000)]])
    );
    let mut r = s.request().await;
    r.kernel_time = KernelTime::Batch;
    let id = s.check(&r).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("refused"));
    assert_eq!(status.code.as_deref(), Some("kernel_budget"));
    assert!(status.verification_id.is_none());
    assert!(s.steps.limits().is_empty(), "nothing ran past the budget");
    let run: String = sqlx::query_scalar("select state from runs where id = $1")
        .bind(status.run_id.unwrap())
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(run, "abandoned");
}

#[tokio::test]
async fn a_rejection_fails_and_makes_no_entry() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), rejected()]]),
        FakeKernels::new(true, vec![])
    );
    let id = s.check(&s.request().await).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("fail"));
    let (a, _) = s.attestation(id).await;
    assert_eq!(a.claim.result, qed_core::run::RunResult::Fail);
    assert!(
        a.claim.reason.starts_with("kernel:lean4lean"),
        "{}",
        a.claim.reason
    );
    assert!(s.registry.recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn no_counted_kernel_is_never_a_pass() {
    // The path ran none of the environment's counted kernels: each is a fault.
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(true, vec![vec![], vec![]])
    );
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    let (a, _) = s.attestation(id).await;
    assert_eq!(a.claim.result, qed_core::run::RunResult::Fault);
    let missing: Vec<_> = a
        .steps
        .iter()
        .filter(|s| s.counts && s.kind == StepKind::Kernel)
        .map(|s| (s.name.as_str(), s.verdict, s.reason.as_str()))
        .collect();
    assert_eq!(
        missing,
        vec![
            (
                "kernel:leanchecker",
                StepVerdict::Fault,
                "the attempt did not run it"
            ),
            (
                "kernel:lean4lean",
                StepVerdict::Fault,
                "the attempt did not run it"
            ),
        ]
    );
    // An environment with no counted kernel: nothing runs, and a step says so.
    *s.counted.lock().unwrap() = Vec::new();
    let id = s.check(&s.request().await).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("fault"));
    let (a, _) = s.attestation(id).await;
    assert!(a.steps.iter().any(|s| s.name == "kernel:none"));
}

#[tokio::test]
async fn a_path_that_reports_one_of_two_counted_kernels_is_no_pass() {
    // Each path reports leanchecker alone, which accepts: lean4lean never ran.
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900)]]),
        FakeKernels::new(true, vec![vec![accepted(900)]])
    );
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    let (a, _) = s.attestation(id).await;
    assert_ne!(a.claim.result, qed_core::run::RunResult::Pass);
    let attempts = &a.export_check.as_ref().unwrap().attempts;
    assert_eq!(
        attempts.len(),
        2,
        "the lane's missing kernel is a fault, retried"
    );
    assert!(
        attempts[1]
            .kernels
            .iter()
            .any(|k| k.name == "kernel:lean4lean" && k.end == "fault")
    );
}

#[tokio::test]
async fn a_kernel_reported_twice_or_not_counted_is_a_fault() {
    for names in [
        vec!["leanchecker", "leanchecker"],
        vec!["leanchecker", "nanoda"],
    ] {
        let s = setup_or_skip!(
            FakeKernels::new(false, vec![]),
            FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]])
        );
        *s.steps.names.lock().unwrap() = Some(names.clone());
        let id = s.check(&s.request().await).await;
        let status = s.ended(id).await;
        assert_eq!(status.outcome.as_deref(), Some("fault"), "{names:?}");
        let reason = status.reason.unwrap();
        assert!(
            reason.contains("not a counted kernel of the environment, or ran twice"),
            "{reason}"
        );
    }
}

#[tokio::test]
async fn a_conditional_claim_or_another_axiom_is_refused_without_a_run() {
    let changes: [fn(&mut Read); 2] = [
        |r| r.claim.conditional = true,
        |r| r.claim.axioms.push("sorryAx".into()),
    ];
    for change in changes {
        let s = setup_or_skip!(
            FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]]),
            FakeKernels::new(true, vec![])
        );
        *s.reader.1.lock().unwrap() = Some(change);
        let id = s.check(&s.request().await).await;
        let status = s.ended(id).await;
        assert_eq!(status.outcome.as_deref(), Some("refused"));
        assert_eq!(status.code.as_deref(), Some("axiom_not_allowed"));
        assert!(status.run_id.is_none());
        assert!(s.slots.limits().is_empty());
    }
}

#[tokio::test]
async fn the_library_image_is_the_environments_and_must_be_taken_as_given() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]]),
        FakeKernels::new(true, vec![])
    );
    // Not in ADR 0058's table: refused, no run.
    *s.given.0.lock().unwrap() = false;
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("refused"));
    assert_eq!(status.code.as_deref(), Some("library_not_given"));
    assert!(status.run_id.is_none());
    // A reader that resolved names against another image: a fault, never an attestation of it.
    *s.given.0.lock().unwrap() = true;
    *s.reader.1.lock().unwrap() = Some(|r| {
        r.image = "ghcr.io/stubbi/qed-env@sha256:".to_string() + &"cd".repeat(32);
    });
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    assert!(
        status
            .reason
            .unwrap()
            .contains("not the environment's image")
    );
    assert_eq!(
        count(&s.pool, "select count(*) from verifications").await,
        0
    );
    assert!(s.slots.limits().is_empty());
}

#[tokio::test]
async fn a_cluster_with_no_room_puts_the_job_back_and_the_check_waits_started() {
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(
            true,
            vec![
                vec![accepted(900), accepted(900)],
                vec![accepted(900), accepted(900)]
            ]
        )
    );
    *s.steps.no_room.lock().unwrap() = Some(crate::room::NoRoom::new(
        "the quota allows no more pods",
        Duration::from_secs(3),
    ));
    let r = s.request().await;
    let id = db::create(&s.pool, &s.serving, &r).await.unwrap().id();
    let job = s.claim().await;
    s.checker().run(&job).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.state, "started", "a busy cluster ends no check");
    assert_eq!(status.wait, Some(qed_core::export_check::Wait::Room));
    assert!(status.next_step.unwrap().contains("room"));
    let first_run = status.run_id.unwrap();
    let job_state: String = sqlx::query_scalar("select state from jobs where id = $1")
        .bind(job.id)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(job_state, "queued");
    assert_eq!(
        count(&s.pool, "select count(*) from verifications").await,
        0
    );
    // Once there is room it runs again from the start.
    sqlx::query("update jobs set run_after = now() where id = $1")
        .bind(job.id)
        .execute(&s.pool)
        .await
        .unwrap();
    let again = s.claim().await;
    s.checker().run(&again).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("pass"));
    let abandoned: String = sqlx::query_scalar("select state from runs where id = $1")
        .bind(first_run)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(abandoned, "abandoned");
}

#[tokio::test]
async fn an_analysis_that_rejects_fails_without_a_kernel() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    *s.reader.0.lock().unwrap() = Ok(StepVerdict::Rejected);
    let id = s.check(&s.request().await).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("fail"));
    assert!(s.slots.limits().is_empty() && s.steps.limits().is_empty());
    let (a, _) = s.attestation(id).await;
    assert!(
        a.claim.reason.contains("does not state"),
        "{}",
        a.claim.reason
    );
}

#[tokio::test]
async fn a_reader_refusal_ends_the_check_without_a_run() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    *s.reader.0.lock().unwrap() = Err(ReadError::Refused {
        code: "name_unresolved".into(),
        message: "Mathlib.Foo is in no module the header imports".into(),
        next_step: "Import the module that declares it.".into(),
    });
    let id = s.check(&s.request().await).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("refused"));
    assert_eq!(status.code.as_deref(), Some("name_unresolved"));
    assert!(status.run_id.is_none());
    assert_eq!(count(&s.pool, "select count(*) from runs").await, 0);
    assert_eq!(
        count(&s.pool, "select count(*) from verifications").await,
        0
    );
}

#[tokio::test]
async fn an_export_whose_stored_bytes_differ_is_a_fault() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    let mut r = s.request().await;
    r.export.bytes += 1;
    let id = s.check(&r).await;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    assert!(status.reason.unwrap().contains("the request names"));
}

#[tokio::test]
async fn a_check_whose_environment_stopped_serving_while_it_waited_is_refused() {
    let mut s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    let r = s.request().await;
    let id = db::create(&s.pool, &s.serving, &r).await.unwrap().id();
    s.serving = Serving::default();
    let job = s.claim().await;
    s.checker().run(&job).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("refused"));
    assert_eq!(status.code.as_deref(), Some("export_checks_off"));
}

#[tokio::test]
async fn a_repeated_private_request_is_answered_from_the_table() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]]),
        FakeKernels::new(true, vec![])
    );
    let r = s.request().await;
    let first = s.check(&r).await;
    let sealed = s.ended(first).await.verification_id.unwrap();
    let again = s.check(&r).await;
    let status = s.ended(again).await;
    assert_eq!(status.outcome.as_deref(), Some("reused"));
    assert_eq!(status.verification_id, Some(sealed));
    assert_eq!(s.slots.limits().len(), 1, "the repeat ran no kernel");
    // A worker without the pod executable's checksum cannot serve even a repeated request.
    let Created::Started { id, .. } = db::create(&s.pool, &s.serving, &r).await.unwrap() else {
        panic!("request did not start");
    };
    let mut missing = s.checker();
    missing
        .environments
        .get_mut(ENV)
        .unwrap()
        .verifier_sha256
        .clear();
    missing.run(&s.claim().await).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    assert!(status.verification_id.is_none());
    assert_eq!(s.slots.limits().len(), 1);
    // A valid executable checksum alone cannot qualify a broken profile. This request would
    // otherwise reuse a sealed answer without running a kernel pod.
    let Created::Started { id, .. } = db::create(&s.pool, &s.serving, &r).await.unwrap() else {
        panic!("request did not start");
    };
    let mut unqualified = s.checker();
    unqualified.counted.clear();
    *s.reader.1.lock().unwrap() = Some(|_| panic!("the reader ran without a registered profile"));
    unqualified.run(&s.claim().await).await.unwrap();
    *s.reader.1.lock().unwrap() = None;
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("fault"));
    assert!(status.verification_id.is_none());
    assert_eq!(s.slots.limits().len(), 1);
    // A fresh request takes no answer and runs.
    let mut fresh = r.clone();
    fresh.fresh = true;
    s.slots
        .script
        .lock()
        .unwrap()
        .push_back(vec![accepted(900), accepted(900)]);
    let id = s.check(&fresh).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    assert_eq!(s.slots.limits().len(), 2);
}

#[tokio::test]
async fn a_public_request_is_checked_private_until_work_9() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]]),
        FakeKernels::new(true, vec![])
    );
    let mut r = s.request().await;
    r.visibility = Visibility::Public;
    let id = s.check(&r).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    // `attestation` asserts the verification is private and the owner's.
    let (a, _) = s.attestation(id).await;
    let Subject::Export(subject) = &a.subject else {
        panic!("the subject is not of the kind export");
    };
    assert_eq!(subject.visibility, Visibility::Private);
}

#[tokio::test]
async fn known_declarations_run_no_kernel_and_name_what_they_reuse() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    let earlier = Uuid::new_v4().to_string();
    *s.registry.known.lock().unwrap() = Some(vec![ReusedEntry {
        entry_sha256: "e1".repeat(32),
        verification: earlier.clone(),
        kernels: counted_kernels()
            .into_iter()
            .map(|(kernel, binary_sha256)| ReusedKernel {
                kernel,
                binary_sha256,
                kernel_build_sha256: "b2".repeat(32),
            })
            .collect(),
    }]);
    let id = s.check(&s.request().await).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    assert!(s.slots.limits().is_empty() && s.steps.limits().is_empty());
    let (a, _) = s.attestation(id).await;
    let record = a.export_check.as_ref().unwrap();
    assert_eq!(record.reused.len(), 1);
    assert_eq!(record.reused[0].verification, earlier);
    assert!(record.attempts.is_empty());
    assert_only_advisory_fault(&a);
    let kernels: Vec<_> = a
        .steps
        .iter()
        .filter(|s| s.counts && s.kind == StepKind::Kernel)
        .map(|s| (s.name.as_str(), s.outputs["reused"].clone()))
        .collect();
    assert_eq!(
        kernels,
        vec![
            ("kernel:lean4lean", true.into()),
            ("kernel:leanchecker", true.into())
        ]
    );
    // Entries that do not cover the declaration with exactly the environment's kernels are no
    // reason to run none: none at all; another binary; the kernels of two entries merged; another
    // declaration's entry.
    let entry = |entry: String, kernels: &[(&str, String)]| ReusedEntry {
        entry_sha256: entry,
        verification: earlier.clone(),
        kernels: kernels
            .iter()
            .map(|(k, b)| ReusedKernel {
                kernel: k.to_string(),
                binary_sha256: b.clone(),
                kernel_build_sha256: "b2".repeat(32),
            })
            .collect(),
    };
    let (b1, b3) = ("b1".repeat(32), "b3".repeat(32));
    let short: Vec<Vec<ReusedEntry>> = vec![
        vec![],
        vec![entry(
            "e1".repeat(32),
            &[("leanchecker", b1.clone()), ("lean4lean", "b9".repeat(32))],
        )],
        vec![
            entry("e1".repeat(32), &[("leanchecker", b1.clone())]),
            entry("e1".repeat(32), &[("lean4lean", b3.clone())]),
        ],
        vec![entry(
            "e7".repeat(32),
            &[("leanchecker", b1.clone()), ("lean4lean", b3.clone())],
        )],
    ];
    for (i, entries) in short.into_iter().enumerate() {
        *s.registry.known.lock().unwrap() = Some(entries);
        s.slots
            .script
            .lock()
            .unwrap()
            .push_back(vec![accepted(900), accepted(900)]);
        let id = s.check(&s.request().await).await;
        assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
        assert_eq!(s.slots.limits().len(), i + 1, "case {i} ran its kernels");
    }
}

#[tokio::test]
async fn a_worker_that_lost_its_lease_mid_check_writes_nothing() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(900), accepted(900)]]),
        FakeKernels::new(true, vec![])
    );
    let r = s.request().await;
    let id = db::create(&s.pool, &s.serving, &r).await.unwrap().id();
    let job = s.claim().await;
    let pool = s.pool.clone();
    let job_id = job.id;
    *s.slots.during.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            sqlx::query(
                "update jobs set lease_expires_at = now() - interval '1 second' where id = $1",
            )
            .bind(job_id)
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(jobs::release_expired(&pool, false).await.unwrap(), 1);
        })
    }));
    s.checker().run(&job).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.state, "started", "the stopped claim ended nothing");
    assert_eq!(
        count(&s.pool, "select count(*) from verifications").await,
        0
    );
    assert_eq!(count(&s.pool, "select count(*) from log_entries").await, 0);
    // The next claim runs it again from the start, with a run of its own.
    let first_run = status.run_id.unwrap();
    s.slots
        .script
        .lock()
        .unwrap()
        .push_back(vec![accepted(900), accepted(900)]);
    let again = s.claim().await;
    s.checker().run(&again).await.unwrap();
    let status = s.ended(id).await;
    assert_eq!(status.outcome.as_deref(), Some("pass"));
    assert_ne!(status.run_id, Some(first_run));
    let abandoned: String = sqlx::query_scalar("select state from runs where id = $1")
        .bind(first_run)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(abandoned, "abandoned");
}

#[tokio::test]
async fn the_lease_is_renewed_while_a_check_runs_and_a_lost_one_revokes_the_fence() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    let r = s.request().await;
    db::create(&s.pool, &s.serving, &r).await.unwrap();
    let job = s.claim().await;
    // Without a renewal the lease runs out in 1.2 s.
    sqlx::query(
        "update jobs set lease_expires_at = now() + interval '1200 milliseconds' where id = $1",
    )
    .bind(job.id)
    .execute(&s.pool)
    .await
    .unwrap();
    let mut checker = s.checker();
    checker.lease_secs = 3;
    let lease = Lease::hold(&checker, &job);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let left: f64 = sqlx::query_scalar(
        "select extract(epoch from lease_expires_at - now())::float8 from jobs where id = $1",
    )
    .bind(job.id)
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert!(left > 2.0, "the lease was renewed: {left}");
    sqlx::query("update jobs set locked_by = 'other' where id = $1")
        .bind(job.id)
        .execute(&s.pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(lease.lost());
}

#[tokio::test]
async fn the_loop_does_not_claim_checks_while_verification_is_paused() {
    let s = setup_or_skip!(
        FakeKernels::new(true, vec![]),
        FakeKernels::new(true, vec![])
    );
    let checker = Arc::new(s.checker());
    let (stop, stopped) = watch::channel(false);
    let (_cancel, cancelled) = watch::channel(false);
    let wake = Arc::new(Notify::new());
    let (_room, rooms) = watch::channel(crate::room::Lease::Any);
    let looping = tokio::spawn(check_loop(
        checker,
        Arc::new(|| true),
        1,
        rooms,
        stopped,
        cancelled,
        wake.clone(),
    ));
    db::create(&s.pool, &s.serving, &s.request().await)
        .await
        .unwrap();
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(250)).await;

    assert_eq!(
        count(
            &s.pool,
            "select count(*) from jobs where state <> 'queued' or locked_by is not null",
        )
        .await,
        0,
        "a paused verifier must leave export-check jobs queued and unclaimed"
    );
    assert!(s.slots.limits().is_empty() && s.steps.limits().is_empty());

    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), looping)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn the_loop_runs_checks_as_they_come_and_stops() {
    let s = setup_or_skip!(
        FakeKernels::new(
            true,
            (0..5).map(|_| vec![accepted(900), accepted(900)]).collect()
        ),
        FakeKernels::new(true, vec![])
    );
    let checker = Arc::new(s.checker());
    let (stop, stopped) = watch::channel(false);
    let (_cancel, cancelled) = watch::channel(false);
    let wake = Arc::new(Notify::new());
    let (_room, rooms) = watch::channel(crate::room::Lease::Any);
    let looping = tokio::spawn(check_loop(
        checker,
        Arc::new(|| false),
        2,
        rooms,
        stopped.clone(),
        cancelled,
        wake.clone(),
    ));
    let keeping = tokio::spawn(housekeeping(s.pool.clone(), stopped));
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(
            db::create(&s.pool, &s.serving, &s.request().await)
                .await
                .unwrap()
                .id(),
        );
        wake.notify_one();
    }
    // The fifth queued behind the cap of 4 and starts when one ends.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let ended = count(
            &s.pool,
            "select count(*) from export_checks where state = 'ended'",
        )
        .await;
        if ended == 5 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{ended} of 5 checks ended"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for id in ids {
        assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    }
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), looping)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), keeping)
        .await
        .unwrap()
        .unwrap();
}

/// The time of a check from its claim to its end, as CI measures it with kernels that take no
/// time: what the worker adds to the kernels themselves. Written to the job's log and summary.
#[tokio::test]
async fn latency_of_a_check() {
    let rounds = 60;
    let s = setup_or_skip!(
        FakeKernels::new(
            true,
            (0..rounds)
                .map(|_| vec![accepted(900), accepted(900)])
                .collect()
        ),
        FakeKernels::new(true, vec![])
    );
    let checker = s.checker();
    let mut took = Vec::new();
    for _ in 0..rounds {
        let r = s.request().await;
        let id = db::create(&s.pool, &s.serving, &r).await.unwrap().id();
        let start = std::time::Instant::now();
        let job = s.claim().await;
        checker.run(&job).await.unwrap();
        took.push(start.elapsed());
        assert_eq!(s.ended(id).await.outcome.as_deref(), Some("pass"));
    }
    took.sort();
    let at = |q: f64| took[((took.len() as f64 - 1.0) * q).round() as usize].as_secs_f64() * 1000.0;
    report(&format!(
        "export check, claim to sealed end with kernels of no time ({rounds} rounds): p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
        at(0.5),
        at(0.95),
        at(1.0)
    ));
    assert!(at(0.95) < 2000.0, "p95 {:.1} ms", at(0.95));
}

fn report(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY")
        && let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path)
    {
        let _ = writeln!(f, "{line}\n");
    }
}

#[test]
fn the_number_of_checks_at_once_is_a_whole_number_from_1_to_64() {
    let var = |v: Option<&str>| {
        let v = v.map(str::to_string);
        move |_: &str| v.clone()
    };
    assert_eq!(runs_at_once(&var(None)).unwrap(), 4);
    assert_eq!(runs_at_once(&var(Some(" 12 "))).unwrap(), 12);
    for bad in ["0", "65", "-1", "four"] {
        assert!(runs_at_once(&var(Some(bad))).is_err(), "{bad}");
    }
}

#[test]
fn checks_with_the_opt_in_take_at_most_a_quarter_of_the_places() {
    assert_eq!(opt_in_places(1), 1);
    assert_eq!(opt_in_places(4), 1);
    assert_eq!(opt_in_places(16), 4);
    assert_eq!(classes(false), vec!["S".to_string()]);
    assert_eq!(classes(true), vec!["S".to_string(), "L".to_string()]);
}

#[tokio::test]
async fn a_worker_without_a_cluster_does_not_spin_waiting_for_room() {
    // The room's sender is gone, as on a worker with no cluster: the loop still sleeps.
    let (room, mut rooms) = watch::channel(crate::room::Lease::Any);
    drop(room);
    let woke = tokio::time::timeout(Duration::from_millis(200), room_read(&mut rooms)).await;
    assert!(woke.is_err());
    // A new reading wakes it.
    let (room, mut rooms) = watch::channel(crate::room::Lease::Any);
    room.send(crate::room::Lease::Within(3)).unwrap();
    tokio::time::timeout(Duration::from_millis(200), room_read(&mut rooms))
        .await
        .unwrap();
}

#[tokio::test]
async fn private_direct_export_registers_under_its_owner_without_a_candidate() {
    use qed_core::registry_entries::Scope;
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(true, vec![vec![accepted(10), accepted(20)]; 2])
    );
    let names = ["lean-4.33.1", "lean4lean-4.33.1"];
    *s.steps.names.lock().unwrap() = Some(names.to_vec());
    *s.counted.lock().unwrap() = names
        .into_iter()
        .map(|n| (n.to_string(), super::builds::fixture(n).0))
        .collect();
    sqlx::query("update identities set handle='qed:lefttosolve' where id=$1")
        .bind(s.owner)
        .execute(&s.pool)
        .await
        .unwrap();
    *s.reader.1.lock().unwrap() = Some(|r| {
        add_test_entry(r);
    });
    let r = s.request().await;
    assert!(r.candidate.is_none());
    let id = s.check(&r).await;
    let (a, _) = s.attestation(id).await;
    let facts = qed_core::registry_entries::RunFacts::of(&a).unwrap();
    assert_eq!(facts.kernels.len(), 2);
    for (scope, visible) in [
        (Scope::Owner(s.owner), true),
        (Scope::Owner(Uuid::new_v4()), false),
        (Scope::Public, false),
    ] {
        let found =
            qed_core::db::registry_entries::find_module(&s.pool, scope, &facts.module_sha256)
                .await
                .unwrap();
        assert_eq!(found.is_some(), visible);
    }

    let conflict = s.check(&s.request().await).await;
    let end = s.ended(conflict).await;
    assert_eq!(end.outcome.as_deref(), Some("refused"));
    assert_eq!(end.code.as_deref(), Some("name_taken"));
    assert_eq!(s.steps.limits().len(), 1);
    assert!(end.verification_id.is_none());
    assert_eq!(
        count(&s.pool, "select count(*) from verifications").await,
        1
    );
    assert_eq!(
        count(&s.pool, "select count(*) from registry_modules").await,
        1
    );
}

fn add_test_entry(r: &mut Read) {
    use qed_core::registry_entries::{Constant, ConstantKind, Entry, EntryKind};
    let c = &r.declarations[0];
    let e = Entry {
        environment: ENV.into(),
        kind: EntryKind::Theorem,
        levels: vec![],
        constants: vec![Constant {
            name: c.name.clone(),
            kind: ConstantKind::Theorem,
            type_sha256: "42".repeat(32),
            value_sha256: Some("43".repeat(32)),
            statement_sha256: Some(c.statement_sha256.clone()),
        }],
        lines: format!("{{\"digest\":\"{}\"}}\n", r.canonical_sha256),
        form: r.form.clone(),
        library: vec![],
        entries: vec![],
        closure_sha256: c.closure_sha256.clone(),
        axioms: c.axioms.clone(),
        statement: r.claim.conditional,
        copy: false,
    };
    r.declarations[0].entry_sha256 = e.key();
    r.entries.push(e);
}

fn make_challenge(r: &mut Read) {
    r.target_sha256 = None;
    r.declarations[0].axioms = vec!["sorryAx".into()];
    r.claim = ReadClaim {
        axioms: r.declarations[0].axioms.clone(),
        conditional: true,
        ..Default::default()
    };
    add_test_entry(r);
}

#[test]
fn statements_cannot_be_substituted_or_sealed_as_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let mut read = read_of(dir.path());
    make_challenge(&mut read);
    let mut req = request_in(ENV);
    req.fresh = true;
    req.subject = Asks::Challenge {
        statements: vec!["OMA.solution".into()],
    };
    assert!(super::entries::statements_match(&req, &read));
    for change in [
        (|r: &mut Read| r.claim.theorem = Some("OMA.solution".into())) as fn(&mut Read),
        |r| r.claim.conditional = false,
        |r| r.entries[0].statement = false,
        |r| r.declarations[0].name = "another".into(),
        |r| r.entries[0].copy = true,
        |r| r.claim.axioms.push("another".into()),
        |r| r.declarations[0].axioms.clear(),
        |r| r.entries.clear(),
    ] {
        let mut bad = read.clone();
        change(&mut bad);
        assert!(!super::entries::statements_match(&req, &bad));
    }
}

#[tokio::test]
async fn private_challenge_keeps_its_placeholder_in_the_sealed_evidence() {
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(true, vec![vec![accepted(10), accepted(20)]])
    );
    let names = ["lean-4.33.1", "lean4lean-4.33.1"];
    *s.steps.names.lock().unwrap() = Some(names.to_vec());
    *s.counted.lock().unwrap() = names
        .into_iter()
        .map(|n| (n.to_string(), super::builds::fixture(n).0))
        .collect();
    sqlx::query("update identities set handle='qed:lefttosolve' where id=$1")
        .bind(s.owner)
        .execute(&s.pool)
        .await
        .unwrap();
    *s.reader.1.lock().unwrap() = Some(make_challenge);
    let mut req = s.request().await;
    req.subject = Asks::Challenge {
        statements: vec!["OMA.solution".into()],
    };
    req.fresh = true;
    let id = s.check(&req).await;
    let evidence = qed_core::db::checks::evidence::get(&s.pool, s.owner, id, &[ENV.into()])
        .await
        .unwrap()
        .unwrap();
    let claim = &evidence.attestation["claim"];
    assert_eq!(claim["result"], "pass");
    assert_eq!(claim["conditional"], true);
    assert_eq!(claim["axioms"][0], "sorryAx");
    assert!(claim["theorem"].is_null());
    assert_eq!(
        count(
            &s.pool,
            "select count(*) from registry_entries where statement"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn inconsistent_request_owner_faults_before_reading_private_data() {
    let s = setup_or_skip!(
        FakeKernels::new(false, vec![]),
        FakeKernels::new(true, vec![])
    );
    let req = s.request().await;
    let Created::Started { id, .. } = db::create(&s.pool, &s.serving, &req).await.unwrap() else {
        panic!("missing check")
    };
    sqlx::query("update export_checks set request=jsonb_set(request,'{owner}',to_jsonb($1::uuid)) where id=$2")
        .bind(Uuid::new_v4()).bind(id).execute(&s.pool).await.unwrap();
    let job = s.claim().await;
    s.checker().run(&job).await.unwrap();
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("fault"));
    assert_eq!(count(&s.pool, "select count(*) from runs").await, 0);
}

#[tokio::test]
async fn account_checks_never_fall_back_to_one_shot_pods() {
    let mut s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![faulted(), accepted(10)]]),
        FakeKernels::new(true, vec![])
    );
    s.serving = Serving::only([ENV])
        .fc_access(None, Some("accounts-init-v1"))
        .unwrap();
    *s.reader.1.lock().unwrap() = Some(|r| {
        r.library_modules = vec!["Init".into()];
        r.target_sha256 = None;
    });
    let mut req = s.request().await;
    req.subject = Asks::Module;
    req.fresh = true;
    req.source = Some(Stored {
        sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
        bytes: 6,
    });
    let id = s.check(&req).await;
    assert_eq!(s.ended(id).await.outcome.as_deref(), Some("fault"));
    assert_eq!(s.slots.limits(), vec![Limit::Check]);
    assert!(s.steps.limits().is_empty());
    assert_eq!(s.slots.asked(), (1, 0), "one check is one demand");
}

/// A check that waits for its pair looks many times, and is one demand all the same.
#[tokio::test]
async fn an_account_check_that_waits_asks_for_its_pair_once() {
    let mut s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![faulted(), accepted(10)]]).ready_after(3),
        FakeKernels::new(true, vec![])
    );
    s.serving = Serving::only([ENV])
        .fc_access(None, Some("accounts-init-v1"))
        .unwrap();
    *s.reader.1.lock().unwrap() = Some(|r| {
        r.library_modules = vec!["Init".into()];
        r.target_sha256 = None;
    });
    let mut req = s.request().await;
    req.subject = Asks::Module;
    req.fresh = true;
    req.source = Some(Stored {
        sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
        bytes: 6,
    });
    s.check(&req).await;
    assert_eq!(s.slots.asked(), (1, 3));
    assert_eq!(s.slots.limits(), vec![Limit::Check]);
}

/// Each mode runs the closures it names and refuses every other before it asks for a slot.
#[tokio::test]
async fn an_account_check_runs_only_the_closures_its_mode_names() {
    for (mode, imports, runs) in [
        ("accounts-init-v1", &["Init", "Mathlib"][..], false),
        ("accounts-library-v1", &["Init", "Mathlib.Tactic"], false),
        ("accounts-library-v1", &["Mathlib"], false),
        ("accounts-library-v1", &["Init", "Mathlib"], true),
    ] {
        let mut s = setup_or_skip!(
            FakeKernels::new(true, vec![vec![accepted(10), accepted(10)]]),
            FakeKernels::new(true, vec![])
        );
        s.serving = Serving::only([ENV]).fc_access(None, Some(mode)).unwrap();
        *s.reader.1.lock().unwrap() = Some(match (mode, imports) {
            (_, ["Init", "Mathlib"]) => |r: &mut Read| {
                r.library_modules = vec!["Init".into(), "Mathlib".into()];
                r.target_sha256 = None;
            },
            (_, ["Mathlib"]) => |r: &mut Read| {
                r.library_modules = vec!["Mathlib".into()];
                r.target_sha256 = None;
            },
            _ => |r: &mut Read| {
                r.library_modules = vec!["Init".into(), "Mathlib.Tactic".into()];
                r.target_sha256 = None;
            },
        });
        let mut req = s.request().await;
        req.subject = Asks::Module;
        req.fresh = true;
        req.source = Some(Stored {
            sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
            bytes: 6,
        });
        let id = s.check(&req).await;
        let outcome = s.ended(id).await.outcome;
        if runs {
            assert_eq!(outcome.as_deref(), Some("pass"), "{mode} {imports:?}");
        } else {
            assert_eq!(outcome.as_deref(), Some("refused"), "{mode} {imports:?}");
            assert_eq!(s.slots.asked(), (0, 0), "{mode} {imports:?}");
        }
        assert!(s.steps.limits().is_empty());
    }
}

/// An account check registers nothing, so the registry's size limit does not refuse it: entries
/// repeat what they share, and those of a small export can be over that limit.
#[tokio::test]
async fn an_account_check_is_not_held_to_the_registry_size() {
    let mut s = setup_or_skip!(
        FakeKernels::new(true, vec![vec![accepted(10), accepted(10)]]),
        FakeKernels::new(true, vec![])
    );
    s.serving = Serving::only([ENV])
        .fc_access(None, Some("accounts-library-v1"))
        .unwrap();
    let names = ["lean-4.33.1", "lean4lean-4.33.1"];
    *s.slots.names.lock().unwrap() = Some(names.to_vec());
    *s.counted.lock().unwrap() = names
        .into_iter()
        .map(|n| (n.to_string(), super::builds::fixture(n).0))
        .collect();
    // The account owns the namespace of the request.
    sqlx::query("update identities set handle='qed:lefttosolve' where id=$1")
        .bind(s.owner)
        .execute(&s.pool)
        .await
        .unwrap();
    *s.reader.1.lock().unwrap() = Some(|r| {
        r.library_modules = vec!["Init".into(), "Mathlib".into()];
        r.target_sha256 = None;
        add_test_entry(r);
        let line = r.entries[0].lines.clone();
        r.entries[0].lines = line.repeat((17 << 20) / line.len() + 1);
        r.declarations[0].entry_sha256 = r.entries[0].key();
    });
    let mut req = s.request().await;
    req.subject = Asks::Module;
    req.fresh = true;
    req.source = Some(Stored {
        sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
        bytes: 6,
    });
    let id = s.check(&req).await;
    let ended = s.ended(id).await;
    assert_eq!(ended.outcome.as_deref(), Some("pass"), "{:?}", ended.reason);
    for table in ["registry_modules", "registry_entries"] {
        assert_eq!(
            count(&s.pool, &format!("select count(*) from {table}")).await,
            0
        );
    }
    assert_eq!(s.slots.asked(), (1, 0));
}

/// What a direct account check says at a limit is something its service accepts.
#[tokio::test]
async fn an_account_check_at_a_limit_never_advises_the_batch_path() {
    for (end, code) in [(timed_out(), "kernel_time_limit"), (faulted(), "fault")] {
        let mut s = setup_or_skip!(
            FakeKernels::new(true, vec![vec![accepted(900), end]]),
            FakeKernels::new(true, vec![])
        );
        s.serving = Serving::only([ENV])
            .fc_access(None, Some("accounts-library-v1"))
            .unwrap();
        *s.reader.1.lock().unwrap() = Some(|r| {
            r.library_modules = vec!["Init".into(), "Mathlib".into()];
            r.target_sha256 = None;
        });
        let mut req = s.request().await;
        req.subject = Asks::Module;
        req.fresh = true;
        req.source = Some(Stored {
            sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
            bytes: 6,
        });
        let id = s.check(&req).await;
        let ended = s.ended(id).await;
        assert_eq!(ended.outcome.as_deref(), Some("fault"));
        assert_eq!(ended.code.as_deref(), Some(code));
        let next = ended.next_step.unwrap();
        assert!(next.contains("Split the module"), "{next}");
        let all = format!("{next} {}", ended.reason.unwrap_or_default());
        assert!(!all.contains("batch"), "{all}");
        assert!(s.steps.limits().is_empty());
    }
}

/// Just over each size limit of its mode a check is refused before it asks for a slot.
#[tokio::test]
async fn an_account_check_over_its_modes_sizes_is_refused() {
    let over: [fn(&mut Read); 2] = [
        |r| {
            r.library_modules = vec!["Init".into(), "Mathlib".into()];
            r.target_sha256 = None;
            r.canonical_bytes = Accounts::Library.canonical_bytes() + 1;
        },
        |r| {
            r.library_modules = vec!["Init".into(), "Mathlib".into()];
            r.target_sha256 = None;
            let one = r.declarations[0].clone();
            r.declarations = vec![one; Accounts::Library.declarations() as usize + 1];
        },
    ];
    for change in over {
        let mut s = setup_or_skip!(
            FakeKernels::new(true, vec![vec![accepted(10), accepted(10)]]),
            FakeKernels::new(true, vec![])
        );
        s.serving = Serving::only([ENV])
            .fc_access(None, Some("accounts-library-v1"))
            .unwrap();
        *s.reader.1.lock().unwrap() = Some(change);
        let mut req = s.request().await;
        req.subject = Asks::Module;
        req.fresh = true;
        req.source = Some(Stored {
            sha256: s.blobs.put(b"source".to_vec()).await.unwrap(),
            bytes: 6,
        });
        let id = s.check(&req).await;
        let ended = s.ended(id).await;
        assert_eq!(ended.outcome.as_deref(), Some("refused"));
        assert_eq!(
            ended.reason.as_deref(),
            Some("Unsupported standalone module.")
        );
        assert_eq!(s.slots.asked(), (0, 0));
    }
}
