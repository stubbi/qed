//! Verify jobs in pair groups, against a real Postgres, with an executor that runs no process:
//! each command writes what its step would and ends as the member's solution says.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qed_core::db::jobs;
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::Executor;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use super::Settings;

/// The theorem `name : ∀ (x : Prop), x → x`: the challenge states it as `T`, a solution proves it
/// as `S`.
fn identity(name: &str) -> String {
    let decl = r#"{"thm":{"name":3,"levelParams":[],"type":4,"value":6,"all":[3]}}"#;
    format!(
        r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"h"}}}}
{{"in":3,"str":{{"pre":0,"str":"{name}"}}}}
{{"ie":0,"sort":0}}
{{"ie":1,"bvar":0}}
{{"ie":2,"bvar":1}}
{{"ie":3,"forallE":{{"name":2,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":4,"forallE":{{"name":1,"type":0,"body":3,"binderInfo":"default"}}}}
{{"ie":5,"lam":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{{"ie":6,"lam":{{"name":1,"type":0,"body":5,"binderInfo":"default"}}}}
{decl}
"#
    )
}

/// Writes each step's file and ends each command as the solution it builds says: `rejected`
/// does not compile, `crashes` ends by a signal. Remembers the run directory of every command.
/// With `shared`, its batches share a sandbox, and a batch gives the solution build of
/// `batch fails` no outcome. With a pool, it notes for each command of a run alone the group its
/// job names while it runs, which must be none: a run alone counts as the run it is. `finish`
/// takes `finish_takes`. Each command that reads a `loud` solution logs `log_chunks` chunks of
/// 64 KiB. After a batch failed,
/// the next batch is refused for room with `refuse_after_failure`; with a job in `watched`, it
/// first waits up to 10 s for that job to leave its group and notes what the job shows.
#[derive(Default)]
struct Steps {
    dirs: Mutex<Vec<PathBuf>>,
    root: PathBuf,
    shared: bool,
    pool: Option<PgPool>,
    alone_groups: Mutex<Vec<Option<Uuid>>>,
    finish_takes: std::time::Duration,
    log_chunks: usize,
    refuse_after_failure: bool,
    watched: Mutex<Option<Uuid>>,
    batch_failed: std::sync::atomic::AtomicBool,
    seen_during_group: Mutex<Vec<Shown>>,
}

/// What a job shows: its state, attempts, group, mark, and its abandoned runs.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
struct Shown {
    state: String,
    attempts: i32,
    run_group: Option<Uuid>,
    alone_only: bool,
    abandoned: i64,
}

async fn shown(pool: &PgPool, job: Uuid) -> Shown {
    sqlx::query_as(
        "select state, attempts, run_group, alone_only,
                (select count(*) from runs r where r.job_id = j.id and r.state = 'abandoned')
                    as abandoned
         from jobs j where id = $1",
    )
    .bind(job)
    .fetch_one(pool)
    .await
    .unwrap()
}

impl Steps {
    fn solution(cmd: &Command) -> String {
        cmd.ro
            .iter()
            .find(|p| p.ends_with("in/solution"))
            .and_then(|p| std::fs::read_to_string(p.join("QedSubmission.lean")).ok())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Executor for Steps {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let dir = cmd
            .rw
            .iter()
            .chain(&cmd.ro)
            .chain(cmd.stdout_to.iter())
            .find_map(|p| {
                let first = p.strip_prefix(&self.root).ok()?.components().next()?;
                Some(self.root.join(first))
            });
        if let (Some(pool), Some(dir)) = (&self.pool, &dir) {
            let id = dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("qed-run-"))
                .and_then(|n| n.parse::<Uuid>().ok());
            if let Some(id) = id {
                let group: Option<Option<Uuid>> = sqlx::query_scalar(
                    "select j.run_group from runs r join jobs j on j.id = r.job_id where r.id = $1",
                )
                .bind(id)
                .fetch_optional(pool)
                .await?;
                self.alone_groups.lock().unwrap().extend(group);
            }
        }
        self.dirs.lock().unwrap().extend(dir);
        let mut outcome = Outcome {
            exit_code: Some(0),
            ..Default::default()
        };
        if let Some(i) = cmd.argv.iter().position(|a| a == "-o") {
            let out = &cmd.argv[i + 1];
            std::fs::write(out, b"compiled")?;
            if out.ends_with("build/solution/out.olean") {
                let text = Self::solution(&cmd);
                if text.contains("rejected") {
                    outcome.exit_code = Some(1);
                } else if text.contains("crashes") {
                    outcome = Outcome {
                        signal: Some(11),
                        ..Default::default()
                    };
                }
            }
        }
        if let Some(p) = &cmd.stdout_to {
            let name = if p.ends_with("challenge.ndjson") {
                "T"
            } else {
                "S"
            };
            std::fs::write(p, identity(name))?;
        }
        if Self::solution(&cmd).contains("loud") {
            for _ in 0..self.log_chunks {
                let _ = log.send(vec![b'x'; 64 << 10]).await;
            }
        }
        Ok(outcome)
    }
    async fn run_batch(
        &self,
        batch: Vec<qed_verify::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        use std::sync::atomic::Ordering;
        if self.batch_failed.load(Ordering::SeqCst) {
            let watched = *self.watched.lock().unwrap();
            if let (Some(pool), Some(job)) = (&self.pool, watched)
                && self.seen_during_group.lock().unwrap().is_empty()
            {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                let seen = loop {
                    let seen = shown(pool, job).await;
                    if seen.state != "running" || std::time::Instant::now() > deadline {
                        break seen;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                };
                self.seen_during_group.lock().unwrap().push(seen);
            }
            if self.refuse_after_failure {
                let refusal = crate::room::NoRoom::new(
                    "the quota has no room for a pod",
                    std::time::Duration::from_secs(1),
                );
                return batch.iter().map(|_| Err(refusal.clone().into())).collect();
            }
        }
        let mut out = Vec::new();
        for c in batch {
            let builds_solution = c
                .cmd
                .argv
                .iter()
                .any(|a| a.ends_with("build/solution/out.olean"));
            out.push(
                if self.shared && builds_solution && Self::solution(&c.cmd).contains("batch fails")
                {
                    self.batch_failed.store(true, Ordering::SeqCst);
                    Err(anyhow::anyhow!("the batch pod failed"))
                } else {
                    self.run(c.cmd, c.log).await
                },
            );
        }
        out
    }
    fn batches_share_a_sandbox(&self) -> bool {
        self.shared
    }
    async fn finish(&self, _work: &std::path::Path) {
        tokio::time::sleep(self.finish_takes).await;
    }
    fn sandbox(&self) -> String {
        "test".into()
    }
    fn image(&self) -> String {
        "test".into()
    }
    fn host(&self) -> String {
        "test".into()
    }
}

/// An account that sends verification batches.
async fn account(pool: &PgPool, handle: &str) -> Uuid {
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_clients (owner_id, environments, items_per_hour, in_flight, bytes_per_hour, enabled)
         values ($1, array['room-test'], 1000, 1000, 1000000, true)",
    )
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into sources (id, name, kind) values ('verification-requests', 'r', 'submissions')
         on conflict (id) do nothing",
    )
    .execute(pool)
    .await
    .unwrap();
    owner
}

/// A batch item of `owner` whose solution text is `solution`; returns its job.
async fn item(pool: &PgPool, owner: Uuid, solution: &str) -> Uuid {
    let batch: Uuid = sqlx::query_scalar(
        "insert into verification_batches (owner_id, request_id, request_sha256, item_count, body_bytes)
         values ($1, gen_random_uuid(), repeat('0', 64), 1, 1) returning id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let candidate = Uuid::new_v4();
    let spec = json!({"kind": "pair", "source": "verification-requests",
        "external_id": candidate.to_string(),
        "challenge": [{"module": "Challenge", "path": "Challenge.lean",
            "text": "theorem T : ∀ (x : Prop), x → x := sorry\n"}],
        "solution": {"module": "QedSubmission", "path": "Solution.lean",
            "text": format!("import Challenge\n-- {solution}\ntheorem S : ∀ (x : Prop), x → x := fun _ h => h\n")},
        "target": "T", "target_module": "Challenge", "candidates": ["S"]});
    sqlx::query(
        "insert into candidates (id, source_id, external_id, kind, owner_id, payload, state, visibility)
         values ($1, 'verification-requests', $1::text, 'pair', $2, $3, 'queued', 'private')",
    )
    .bind(candidate)
    .bind(owner)
    .bind(json!({"environment": "room-test", "spec": spec}))
    .execute(pool)
    .await
    .unwrap();
    let job: Uuid = sqlx::query_scalar(
        "insert into jobs (kind, payload, cost_class, priority, group_owner, group_environment)
         values ('verify', $1, 'M', 120, $2, 'room-test')
         returning id",
    )
    .bind(json!({"candidate": candidate, "via": "verification-batch"}))
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verification_batch_items (batch_id, ordinal, client_key, candidate_id, job_id)
         values ($1, 0, 'k', $2, $3)",
    )
    .bind(batch)
    .bind(candidate)
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    job
}

struct Setup {
    _root: tempfile::TempDir,
    pool: PgPool,
    app: crate::app::App,
    steps: Arc<Steps>,
}

async fn setup(size: usize) -> Option<Setup> {
    setup_with(size, false).await
}

async fn setup_with(size: usize, shared: bool) -> Option<Setup> {
    let pool = crate::testing::pool().await?;
    let root = tempfile::tempdir().unwrap();
    let steps = Arc::new(Steps {
        root: root.path().join("work"),
        shared,
        pool: Some(pool.clone()),
        ..Default::default()
    });
    let mut app = crate::testing::app(&pool, root.path(), steps.clone(), None, "M=4");
    app.config.pair_groups = Settings {
        size,
        environments: ["room-test".to_string()].into(),
        window: std::time::Duration::from_secs(5),
        settle: std::time::Duration::from_millis(20),
        ..Settings::default()
    };
    Some(Setup {
        _root: root,
        pool,
        app,
        steps,
    })
}

async fn claim(s: &Setup) -> jobs::Job {
    jobs::claim(
        &s.pool,
        "w",
        &["verify".to_string()],
        &["M".to_string()],
        60,
    )
    .await
    .unwrap()
    .unwrap()
}

/// The job's state, its attempts, and its latest run's result and run directory name.
async fn ended(pool: &PgPool, job: Uuid) -> (String, i32, Option<String>, Option<Uuid>) {
    let (state, attempts): (String, i32) =
        sqlx::query_as("select state, attempts from jobs where id = $1")
            .bind(job)
            .fetch_one(pool)
            .await
            .unwrap();
    let run: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "select r.id, v.result from runs r left join verifications v on v.id = r.verification_id
         where r.job_id = $1 order by r.started_at desc limit 1",
    )
    .bind(job)
    .fetch_optional(pool)
    .await
    .unwrap();
    (
        state,
        attempts,
        run.as_ref().and_then(|r| r.1.clone()),
        run.map(|r| r.0),
    )
}

async fn attestation(pool: &PgPool, run: Uuid) -> Value {
    sqlx::query_scalar(
        "select v.attestation from runs r join verifications v on v.id = r.verification_id
         where r.id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn batch_size(attestation: &Value, step: &str) -> Option<u64> {
    attestation["steps"]
        .as_array()?
        .iter()
        .find(|s| s["name"] == step)?["outputs"]["batch"]["members"]
        .as_u64()
}

/// One claim verifies three items of one account as one group run in one run directory, and
/// records each with its own run, verdict and attestation.
#[tokio::test]
async fn a_group_verifies_its_members_and_records_each() {
    let Some(s) = setup(3).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "also proves it").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let mut results = Vec::new();
    for job in jobs {
        let (state, attempts, result, run) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), attempts), ("done", 1), "{job}");
        let att = attestation(&s.pool, run.unwrap()).await;
        assert_eq!(batch_size(&att, "build:solution"), Some(3), "{att}");
        results.push(result.unwrap());
    }
    assert_eq!(results, ["pass", "pass", "fail"]);
    let groups: Vec<Option<Uuid>> =
        sqlx::query_scalar("select distinct run_group from jobs where id = any($1)")
            .bind(&jobs[..])
            .fetch_all(&s.pool)
            .await
            .unwrap();
    assert_eq!(groups.len(), 1);
    let group = groups[0].expect("the members name their group");
    let dirs = s.steps.dirs.lock().unwrap().clone();
    assert!(!dirs.is_empty());
    let one = s.steps.root.join(format!("qed-run-{group}"));
    assert!(
        dirs.iter().all(|d| d == &one),
        "one volume for the group: {dirs:?}"
    );
}

/// A member that faults in a group is queued again, and its next attempt runs alone.
#[tokio::test]
async fn a_member_that_faults_runs_alone_next_time() {
    let Some(s) = setup(2).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let fine = item(&s.pool, a, "proves it").await;
    let crashes = item(&s.pool, a, "crashes").await;
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    assert_eq!(ended(&s.pool, fine).await.2.as_deref(), Some("pass"));
    let (state, attempts, result, _) = ended(&s.pool, crashes).await;
    assert_eq!(
        (state.as_str(), attempts, result.as_deref()),
        ("queued", 1, Some("fault"))
    );
    sqlx::query("update jobs set run_after = now() where id = $1")
        .bind(crashes)
        .execute(&s.pool)
        .await
        .unwrap();
    s.steps.dirs.lock().unwrap().clear();
    let again = claim(&s).await;
    assert_eq!((again.id, again.attempts), (crashes, 2));
    crate::verify::run(&s.app, &again).await.unwrap();
    let (_, _, _, run) = ended(&s.pool, crashes).await;
    let run = run.unwrap();
    let alone = s.steps.root.join(format!("qed-run-{run}"));
    let dirs = s.steps.dirs.lock().unwrap().clone();
    assert!(
        dirs.iter().all(|d| d == &alone),
        "the retry runs alone: {dirs:?}"
    );
}

/// A member that a batch sharing a sandbox gave no outcome of its own goes back to the queue
/// without using its attempt, leaves its group and never joins one again; its group run is
/// abandoned. The next claim runs it alone, and it gets what its pair alone gets. The other
/// members keep what they got in the group.
#[tokio::test]
async fn a_member_a_shared_batch_failed_goes_back_to_run_alone() {
    let Some(s) = setup_with(3, true).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "batch fails").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let (state, attempts, _, _) = ended(&s.pool, jobs[1]).await;
    assert_eq!((state.as_str(), attempts), ("queued", 0));
    assert_eq!(member_state(&s.pool, jobs[1]).await, (None, true));
    assert_eq!(
        runs_of(&s.pool, jobs[1]).await,
        (1, 1),
        "its group run is abandoned"
    );
    let again = claim(&s).await;
    assert_eq!((again.id, again.attempts), (jobs[1], 1));
    assert_eq!(super::lead(&s.app, &again).await, None);
    crate::verify::run(&s.app, &again).await.unwrap();
    let mut results = Vec::new();
    for (k, job) in jobs.into_iter().enumerate() {
        let (state, attempts, result, run) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), attempts), ("done", 1), "member {k}");
        let att = attestation(&s.pool, run.unwrap()).await;
        if k == 1 {
            assert_eq!(batch_size(&att, "build:solution"), None, "{att}");
            assert_eq!(runs_of(&s.pool, job).await, (1, 2));
        } else {
            assert_eq!(batch_size(&att, "build:solution"), Some(3), "{att}");
            assert_eq!(runs_of(&s.pool, job).await, (0, 1));
        }
        results.push(result.unwrap());
    }
    assert_eq!(results, ["pass", "pass", "fail"]);
    assert_no_run_alone_counted_in_a_group(&s);
}

/// Review of #274, round 2 (correctness L2, security L2): a member that a shared batch gave no
/// outcome of its own goes back to the queue, marked to run alone, as soon as the group sends it
/// alone, while the other members' runs go on. Its group run is abandoned then too.
#[tokio::test]
async fn a_member_a_shared_batch_failed_goes_back_before_its_group_ends() {
    let Some(s) = setup_with(3, true).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "batch fails").await,
        item(&s.pool, a, "rejected").await,
    ];
    *s.steps.watched.lock().unwrap() = Some(jobs[1]);
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let seen = s.steps.seen_during_group.lock().unwrap().clone();
    assert_eq!(
        seen,
        [Shown {
            state: "queued".into(),
            attempts: 0,
            run_group: None,
            alone_only: true,
            abandoned: 1,
        }],
        "while the group still ran"
    );
    for job in [jobs[0], jobs[2]] {
        assert_eq!(ended(&s.pool, job).await.0, "done");
    }
    assert!(
        s.app.sent_alone.held().is_empty(),
        "it is back in the queue"
    );
}

/// Review of #274, round 2 (security L2): a worker that stops while a member its group sent alone
/// is not back in the queue yet puts it back with its mark. The others go back as they would.
#[tokio::test]
async fn a_worker_that_stops_keeps_the_mark_of_a_member_sent_alone() {
    let Some(s) = setup(2).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "proves it").await,
    ];
    for _ in jobs {
        claim(&s).await;
    }
    s.app.sent_alone.note(jobs[0]);
    assert_eq!(
        crate::app::release_held(&s.app, "stopped").await.unwrap(),
        2
    );
    for (k, job) in jobs.into_iter().enumerate() {
        let (state, attempts, _, _) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), attempts), ("queued", 0), "job {k}");
        assert_eq!(member_state(&s.pool, job).await.1, k == 0, "job {k}");
    }
}

/// The group's news reaches the worker at once: a member sent alone for a cause other than the
/// room is noted before anything is awaited, once, and waits to be put back. A refusal for room
/// is the cluster's: that member waits for room with the others, unless another batch failed it
/// too.
#[test]
fn a_member_sent_alone_is_noted_at_once_and_a_room_refusal_is_not() {
    use qed_verify::group::SentAlone as _;
    let jobs: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
    let noted = super::SentAlone::default();
    let sending = super::SendBack::new(jobs.clone(), &noted);
    let no_room: anyhow::Error =
        crate::room::NoRoom::new("no room", std::time::Duration::from_secs(1)).into();
    sending.sent_alone(0, "the batch gave no outcome: no room", Some(&no_room));
    assert!(noted.held().is_empty());
    let failed = anyhow::anyhow!("the batch pod failed");
    sending.sent_alone(1, "the batch gave no outcome", Some(&failed));
    sending.sent_alone(1, "its sandbox in the batch did not run", None);
    assert_eq!(noted.held(), [jobs[1]]);
    sending.sent_alone(0, "it reached the batch's time limit", None);
    let mut held = noted.held();
    held.sort();
    let mut expected = vec![jobs[0], jobs[1]];
    expected.sort();
    assert_eq!(held, expected);
    assert_eq!(sending.alone(), [true, true, false]);
    let waiting: Vec<usize> = sending.lock().waiting.iter().map(|(k, _)| *k).collect();
    assert_eq!(waiting, [1, 0]);
}

/// A worker holds at most 1 GiB of members' logs, half of production's 2 GiB `/tmp`, whatever
/// its slots: each group run gets an equal share.
#[test]
fn held_logs_stay_within_the_workers_bound() {
    let production: std::collections::BTreeMap<String, usize> = [
        ("S".to_string(), 1),
        ("M".to_string(), 6),
        ("L".to_string(), 1),
        ("XL".to_string(), 0),
    ]
    .into();
    assert_eq!(super::held_log_share(&production), 128 << 20);
    for slots in [0, 1, 3, 8, 100, 4096] {
        let classes = [("M".to_string(), slots)].into();
        let share = super::held_log_share(&classes);
        assert!(
            share * slots.max(1) as u64 <= super::HELD_LOGS_PER_WORKER,
            "{slots}"
        );
    }
}

/// Review of #274, round 2 (correctness L3, security L2): a room refusal later in the group run
/// puts the other members back to wait for room, and the member a shared batch sent alone keeps
/// its mark: it goes back to run alone, without a wait for room.
#[tokio::test]
async fn a_room_refusal_keeps_the_mark_of_a_member_sent_alone() {
    let Some(mut s) = setup_with(3, true).await else {
        return;
    };
    s.steps = Arc::new(Steps {
        root: s.steps.root.clone(),
        shared: true,
        pool: Some(s.pool.clone()),
        refuse_after_failure: true,
        ..Default::default()
    });
    s.app.executor = s.steps.clone();
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "batch fails").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    for (k, job) in jobs.into_iter().enumerate() {
        let (state, attempts, alone_only, room_waits): (String, i32, bool, i32) = sqlx::query_as(
            "select state, attempts, alone_only, room_waits from jobs where id = $1",
        )
        .bind(job)
        .fetch_one(&s.pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), attempts), ("queued", 0), "member {k}");
        if k == 1 {
            assert_eq!((alone_only, room_waits), (true, 0), "member {k}");
        } else {
            assert_eq!((alone_only, room_waits), (false, 1), "member {k}");
        }
    }
}

/// Review of #274, round 2 (correctness L5, security L3(b)), and of #278, round 1 (security L1):
/// a worker holds at most its share of members' logs per group run, an equal slice per member. A
/// log that would pass its member's slice cannot be held, and that member goes back to run
/// alone; the quiet member beside it keeps its group run.
#[tokio::test]
async fn a_loud_member_runs_alone_and_a_quiet_one_keeps_its_group() {
    let Some(mut s) = setup_with(2, true).await else {
        return;
    };
    s.steps = Arc::new(Steps {
        root: s.steps.root.clone(),
        shared: true,
        pool: Some(s.pool.clone()),
        log_chunks: 3,
        ..Default::default()
    });
    s.app.executor = s.steps.clone();
    // 4,096 slots leave each group run 256 KiB of the worker's held logs: 128 KiB per member,
    // less than the loud member's 192 KiB log.
    s.app.config.classes = [("M".to_string(), 4096)].into();
    let a = account(&s.pool, "a").await;
    let quiet = item(&s.pool, a, "proves it").await;
    let loud = item(&s.pool, a, "loud, proves it").await;
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let (state, attempts, result, _) = ended(&s.pool, quiet).await;
    let (_, alone_only) = member_state(&s.pool, quiet).await;
    assert_eq!(
        (state.as_str(), attempts, result.as_deref(), alone_only),
        ("done", 1, Some("pass"), false)
    );
    let (state, attempts, result, _) = ended(&s.pool, loud).await;
    let (_, alone_only) = member_state(&s.pool, loud).await;
    assert_eq!(
        (state.as_str(), attempts, result, alone_only),
        ("queued", 0, None, true)
    );
}

/// The group a job names and whether it must run alone.
async fn member_state(pool: &PgPool, job: Uuid) -> (Option<Uuid>, bool) {
    sqlx::query_as("select run_group, alone_only from jobs where id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The job's abandoned runs and all its runs.
async fn runs_of(pool: &PgPool, job: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "select count(*) filter (where state = 'abandoned'), count(*) from runs where job_id = $1",
    )
    .bind(job)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// QED has given the job's candidate a verdict, so that a run of it re-checks QED's build and
/// runs alone.
async fn has_verdict(pool: &PgPool, job: Uuid) {
    sqlx::query(
        "insert into verifications (candidate_id, candidate_input_generation, runner, result,
             verifier_version, started_at, finished_at, attestation, attestation_sha256)
         select (payload->>'candidate')::uuid, 0, 'qed', 'pass', 'test', now(), now(), '{}',
                repeat('0', 64)
         from jobs where id = $1",
    )
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
}

fn assert_no_run_alone_counted_in_a_group(s: &Setup) {
    let groups = s.steps.alone_groups.lock().unwrap().clone();
    assert!(!groups.is_empty(), "a run alone ran");
    assert!(
        groups.iter().all(Option::is_none),
        "a run alone ran while its job named a group: {groups:?}"
    );
}

/// A follower that cannot run in the group goes back to the queue to run alone, without using an
/// attempt and without running beside the group; the group runs without it. A run alone never
/// counts inside a group: the follower's next claim runs it as a run of its own.
#[tokio::test]
async fn a_follower_that_cannot_group_goes_back_to_the_queue() {
    let Some(s) = setup(3).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "also proves it").await,
        item(&s.pool, a, "rejected").await,
    ];
    has_verdict(&s.pool, jobs[1]).await;
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let (state, attempts, _, run) = ended(&s.pool, jobs[1]).await;
    assert_eq!((state.as_str(), attempts, run), ("queued", 0, None));
    assert_eq!(member_state(&s.pool, jobs[1]).await, (None, true));
    for job in [jobs[0], jobs[2]] {
        let (state, _, _, run) = ended(&s.pool, job).await;
        assert_eq!(state, "done");
        let att = attestation(&s.pool, run.unwrap()).await;
        assert_eq!(batch_size(&att, "build:solution"), Some(2), "{att}");
    }
    let again = claim(&s).await;
    assert_eq!(again.id, jobs[1]);
    crate::verify::run(&s.app, &again).await.unwrap();
    assert_eq!(ended(&s.pool, jobs[1]).await.0, "done");
    assert_no_run_alone_counted_in_a_group(&s);
}

/// A lead whose followers all went back runs alone, out of its group. A lead that cannot group
/// claims no follower at all.
#[tokio::test]
async fn a_lead_left_alone_leaves_its_group_and_one_that_cannot_group_claims_none() {
    let Some(s) = setup(2).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let lead = item(&s.pool, a, "proves it").await;
    let follower = item(&s.pool, a, "also proves it").await;
    has_verdict(&s.pool, follower).await;
    let claimed = claim(&s).await;
    assert_eq!(claimed.id, lead);
    crate::verify::run(&s.app, &claimed).await.unwrap();
    assert_eq!(ended(&s.pool, lead).await.0, "done");
    assert_eq!(ended(&s.pool, follower).await.0, "queued");
    assert_no_run_alone_counted_in_a_group(&s);

    let other = item(&s.pool, a, "proves it").await;
    let next = claim(&s).await;
    assert_eq!(next.id, follower);
    sqlx::query("update jobs set alone_only = false where id = $1")
        .bind(follower)
        .execute(&s.pool)
        .await
        .unwrap();
    let key = jobs::group_key(&s.pool, "w", &next).await.unwrap().unwrap();
    super::run(&s.app, &next, key).await.unwrap();
    assert_eq!(ended(&s.pool, follower).await.0, "done");
    let (state, attempts, _, _) = ended(&s.pool, other).await;
    assert_eq!(
        (state.as_str(), attempts),
        ("queued", 0),
        "no follower was claimed"
    );
    assert_eq!(member_state(&s.pool, other).await, (None, false));
}

/// Each member's lease is renewed until its own record is written: a slow end of the group run
/// (here the executor's `finish`) outlasts the lease while the reaper runs, and every member is
/// still recorded.
#[tokio::test]
async fn every_member_keeps_its_lease_until_its_record_is_written() {
    let Some(mut s) = setup(3).await else {
        return;
    };
    s.app.config.lease_secs = 3;
    s.steps = Arc::new(Steps {
        root: s.steps.root.clone(),
        finish_takes: std::time::Duration::from_secs(6),
        ..Default::default()
    });
    s.app.executor = s.steps.clone();
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "also proves it").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = jobs::claim(&s.pool, "w", &["verify".to_string()], &["M".to_string()], 3)
        .await
        .unwrap()
        .unwrap();
    let reaper = {
        let pool = s.pool.clone();
        tokio::spawn(async move {
            loop {
                jobs::release_expired(&pool, false).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        })
    };
    crate::verify::run(&s.app, &lead).await.unwrap();
    reaper.abort();
    for job in jobs {
        let (state, attempts, result, _) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), attempts), ("done", 1), "{job}");
        assert!(result.is_some(), "{job}");
    }
}

/// A run alone keeps its lease until its record is written too: an end of the run (here the
/// executor's `finish`) slower than the whole lease, while the reaper runs, still records the
/// verdict, and the job used one attempt and no interruption.
#[tokio::test]
async fn a_run_alone_keeps_its_lease_until_its_record_is_written() {
    let Some(mut s) = setup(1).await else {
        return;
    };
    s.app.config.lease_secs = 3;
    s.steps = Arc::new(Steps {
        root: s.steps.root.clone(),
        finish_takes: std::time::Duration::from_secs(6),
        ..Default::default()
    });
    s.app.executor = s.steps.clone();
    let a = account(&s.pool, "a").await;
    let job = item(&s.pool, a, "proves it").await;
    let claimed = jobs::claim(&s.pool, "w", &["verify".to_string()], &["M".to_string()], 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, job);
    assert_eq!(super::lead(&s.app, &claimed).await, None, "it runs alone");
    let reaper = {
        let pool = s.pool.clone();
        tokio::spawn(async move {
            loop {
                jobs::release_expired(&pool, false).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        })
    };
    crate::verify::run(&s.app, &claimed).await.unwrap();
    reaper.abort();
    let (state, attempts, result, _) = ended(&s.pool, job).await;
    assert_eq!(
        (state.as_str(), attempts, result.as_deref()),
        ("done", 1, Some("pass"))
    );
    let interruptions: i32 = sqlx::query_scalar("select interruptions from jobs where id = $1")
        .bind(job)
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(interruptions, 0);
}

/// While the library replay of the environment is pending (ADR 0048), no grouped run bypasses
/// the hold: the job leads no group, and a group run started anyway holds its lead before it
/// claims any follower, with no run and no step, and without using an attempt.
#[tokio::test]
async fn a_pending_library_replay_holds_every_member_of_a_group() {
    let Some(mut s) = setup(3).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "also proves it").await,
        item(&s.pool, a, "rejected").await,
    ];
    let (env, _, _) = s.app.environments.by_id.get_mut("room-test").unwrap();
    env.images.insert(
        "environment".into(),
        format!("ghcr.io/example/library@sha256:{}", "a".repeat(64)),
    );
    s.app.library_replay = Some(crate::library_replay::Runtime::pending_for(env));
    let lead = claim(&s).await;
    assert_eq!(super::lead(&s.app, &lead).await, None);
    let key = jobs::group_key(&s.pool, "w", &lead).await.unwrap().unwrap();
    super::run(&s.app, &lead, key).await.unwrap();
    for job in jobs {
        let (state, attempts, _, run) = ended(&s.pool, job).await;
        assert_eq!(
            (state.as_str(), attempts, run),
            ("queued", 0, None),
            "{job}"
        );
        assert_eq!(member_state(&s.pool, job).await, (None, false), "{job}");
        let held: i64 =
            sqlx::query_scalar("select count(*) from library_replay_holds where job_id = $1")
                .bind(job)
                .fetch_one(&s.pool)
                .await
                .unwrap();
        assert_eq!(held, i64::from(job == lead.id), "{job}");
    }
    assert!(s.steps.dirs.lock().unwrap().is_empty(), "no step ran");
}

/// With nothing else ready, or with groups off, an item runs as a run of its own.
#[tokio::test]
async fn a_lone_item_and_groups_that_are_off_run_alone() {
    for size in [1, 3] {
        let Some(s) = setup(size).await else {
            return;
        };
        let a = account(&s.pool, "a").await;
        let job = item(&s.pool, a, "proves it").await;
        let lead = claim(&s).await;
        crate::verify::run(&s.app, &lead).await.unwrap();
        let (state, _, result, run) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), result.as_deref()), ("done", Some("pass")));
        let att = attestation(&s.pool, run.unwrap()).await;
        assert_eq!(batch_size(&att, "build:solution"), None, "size {size}");
        let alone = s.steps.root.join(format!("qed-run-{}", run.unwrap()));
        assert!(s.steps.dirs.lock().unwrap().iter().all(|d| d == &alone));
    }
}

/// Two accounts' items never share a group.
#[tokio::test]
async fn items_of_two_accounts_run_apart() {
    let Some(s) = setup(3).await else {
        return;
    };
    let a = account(&s.pool, "a").await;
    let b = account(&s.pool, "b").await;
    let first = item(&s.pool, a, "proves it").await;
    let other = item(&s.pool, b, "proves it").await;
    let lead = claim(&s).await;
    assert_eq!(lead.id, first);
    crate::verify::run(&s.app, &lead).await.unwrap();
    let (state, attempts, _, _) = ended(&s.pool, other).await;
    assert_eq!((state.as_str(), attempts), ("queued", 0));
}

/// Fail the first put-back of a member in this test's schema. A sequence counts the tries, since
/// a failed statement rolls back any table write.
async fn fail_the_first_put_back(pool: &PgPool) {
    for sql in [
        "create sequence put_back_tries",
        "create function fail_the_first_put_back() returns trigger language plpgsql as $$
         begin
           if new.alone_only and not old.alone_only
              and nextval('put_back_tries') = 1 then
             raise exception 'injected failure of the first put-back';
           end if;
           return new;
         end $$",
        "create trigger fail_the_first_put_back before update on jobs for each row
         execute function fail_the_first_put_back()",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
}

/// Review of #278, round 2 (correctness L1): a member whose early put-back failed goes back marked
/// when the group run ends.
#[tokio::test]
async fn a_failed_early_put_back_is_retried_when_the_group_ends() {
    let Some(s) = setup_with(3, true).await else {
        return;
    };
    fail_the_first_put_back(&s.pool).await;
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "batch fails").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    let tries: i64 = sqlx::query_scalar("select last_value from put_back_tries")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(tries, 2, "the early put-back and its retry");
    assert_eq!(
        shown(&s.pool, jobs[1]).await,
        Shown {
            state: "queued".into(),
            attempts: 0,
            run_group: None,
            alone_only: true,
            abandoned: 1,
        }
    );
    for job in [jobs[0], jobs[2]] {
        assert_eq!(ended(&s.pool, job).await.0, "done");
    }
    assert!(s.app.sent_alone.held().is_empty());
}

/// Review of #278, round 2 (correctness L1): with a room refusal later in the group run, a member
/// whose early put-back failed still goes back marked, without a wait for room.
#[tokio::test]
async fn a_failed_early_put_back_keeps_its_mark_through_a_room_refusal() {
    let Some(mut s) = setup_with(3, true).await else {
        return;
    };
    s.steps = Arc::new(Steps {
        root: s.steps.root.clone(),
        shared: true,
        pool: Some(s.pool.clone()),
        refuse_after_failure: true,
        ..Default::default()
    });
    s.app.executor = s.steps.clone();
    fail_the_first_put_back(&s.pool).await;
    let a = account(&s.pool, "a").await;
    let jobs = [
        item(&s.pool, a, "proves it").await,
        item(&s.pool, a, "batch fails").await,
        item(&s.pool, a, "rejected").await,
    ];
    let lead = claim(&s).await;
    crate::verify::run(&s.app, &lead).await.unwrap();
    for (k, job) in jobs.into_iter().enumerate() {
        let (state, attempts, alone_only, room_waits): (String, i32, bool, i32) = sqlx::query_as(
            "select state, attempts, alone_only, room_waits from jobs where id = $1",
        )
        .bind(job)
        .fetch_one(&s.pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), attempts), ("queued", 0), "member {k}");
        let expected = if k == 1 { (true, 0) } else { (false, 1) };
        assert_eq!((alone_only, room_waits), expected, "member {k}");
    }
    assert!(s.app.sent_alone.held().is_empty());
}
