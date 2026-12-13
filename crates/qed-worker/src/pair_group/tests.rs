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
/// `batch fails` no outcome.
#[derive(Default)]
struct Steps {
    dirs: Mutex<Vec<PathBuf>>,
    root: PathBuf,
    shared: bool,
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
    async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let dir = cmd
            .rw
            .iter()
            .chain(&cmd.ro)
            .chain(cmd.stdout_to.iter())
            .find_map(|p| {
                let first = p.strip_prefix(&self.root).ok()?.components().next()?;
                Some(self.root.join(first))
            });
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
        Ok(outcome)
    }
    async fn run_batch(
        &self,
        batch: Vec<qed_verify::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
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
        "insert into jobs (kind, payload, cost_class, priority) values ('verify', $1, 'M', 120)
         returning id",
    )
    .bind(json!({"candidate": candidate, "via": "verification-batch"}))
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
        ..Default::default()
    });
    let mut app = crate::testing::app(&pool, root.path(), steps.clone(), None, "M=4");
    app.config.pair_groups = Settings {
        size,
        environments: ["room-test".to_string()].into(),
        window: std::time::Duration::from_secs(5),
        settle: std::time::Duration::from_millis(20),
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

/// A member that a batch sharing a sandbox gave no outcome of its own runs again alone at once,
/// in a run and a work directory of its own, and gets what its pair alone gets. Its group run is
/// abandoned; the other members keep what they got in the group.
#[tokio::test]
async fn a_member_a_shared_batch_failed_runs_again_alone_at_once() {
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
    let mut results = Vec::new();
    for (k, job) in jobs.into_iter().enumerate() {
        let (state, attempts, result, run) = ended(&s.pool, job).await;
        assert_eq!((state.as_str(), attempts), ("done", 1), "member {k}");
        let run = run.unwrap();
        let att = attestation(&s.pool, run).await;
        let (abandoned, all): (i64, i64) = sqlx::query_as(
            "select count(*) filter (where state = 'abandoned'), count(*) from runs where job_id = $1",
        )
        .bind(job)
        .fetch_one(&s.pool)
        .await
        .unwrap();
        if k == 1 {
            assert_eq!(batch_size(&att, "build:solution"), None, "{att}");
            assert_eq!((abandoned, all), (1, 2));
            let alone = s.steps.root.join(format!("qed-run-{run}"));
            assert!(s.steps.dirs.lock().unwrap().contains(&alone));
        } else {
            assert_eq!(batch_size(&att, "build:solution"), Some(3), "{att}");
            assert_eq!((abandoned, all), (0, 1));
        }
        results.push(result.unwrap());
    }
    assert_eq!(results, ["pass", "pass", "fail"]);
}

/// While the library replay of the environment is pending (ADR 0048), no grouped run bypasses
/// the hold: the job leads no group, and a group claimed anyway holds every member, with no run
/// and no step, and without using an attempt.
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
        let held: i64 =
            sqlx::query_scalar("select count(*) from library_replay_holds where job_id = $1")
                .bind(job)
                .fetch_one(&s.pool)
                .await
                .unwrap();
        assert_eq!(held, 1, "{job}");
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
