//! Exercise shutdown against Postgres with a real worker process and active jobs.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use qed_core::db::{self, jobs};
use serde_json::json;
use sqlx::PgPool;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, Command};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(10);

struct Worker {
    child: Child,
    stderr: Lines<BufReader<ChildStderr>>,
    _dir: tempfile::TempDir,
}

impl Worker {
    fn start(url: &str, command: &str, grace_secs: u64) -> Self {
        Self::start_in(
            tempfile::tempdir().unwrap(),
            url,
            command,
            grace_secs,
            false,
        )
    }

    fn start_in(
        dir: tempfile::TempDir,
        url: &str,
        command: &str,
        grace_secs: u64,
        elastic: bool,
    ) -> Self {
        // As the worker's access role, as in production: it may append evidence, never change it.
        let url = format!("{url}&options=-crole%3Dqed_worker_access");
        let mut child = Command::new(env!("CARGO_BIN_EXE_qed-worker"))
            .arg(command)
            .env_clear()
            .env("DATABASE_URL", url)
            .env("QED_EXECUTOR", "local")
            .env("QED_SANDBOX", "none")
            .env("QED_ENVIRONMENTS", dir.path().join("environments"))
            .env("QED_BLOB_DIR", dir.path().join("blobs"))
            .env("QED_WORK_ROOT", dir.path())
            .env("QED_CLASSES", "M=1")
            .env(
                "QED_ELASTIC_SMALL_CLASSES",
                if elastic { "on" } else { "off" },
            )
            .env("QED_SHUTDOWN_GRACE_SECS", grace_secs.to_string())
            .env("RUST_LOG", "info")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stderr = BufReader::new(child.stderr.take().unwrap()).lines();
        Self {
            child,
            stderr,
            _dir: dir,
        }
    }

    fn signal(&mut self, number: libc::c_int) {
        let pid = self.child.id().unwrap() as libc::pid_t;
        // SAFETY: the child is ours and has not been reaped.
        assert_eq!(unsafe { libc::kill(pid, number) }, 0);
    }

    async fn wait_for_stop(&mut self, signal: &str) {
        let mut log = Vec::new();
        let stopped = timeout(WAIT, async {
            while let Some(line) = self.stderr.next_line().await.unwrap() {
                log.push(line);
                if log.last().unwrap().contains(signal) {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(stopped.ok(), Some(true), "shutdown log missing: {log:#?}");
    }

    async fn wait_for_exit(&mut self, limit: Duration) {
        let status = timeout(limit, self.child.wait())
            .await
            .expect("worker did not exit in time")
            .unwrap();
        assert!(status.success(), "worker exited with {status}");
    }
}

struct Queue {
    admin: PgPool,
    pool: PgPool,
    schema: String,
    url: String,
    first: Uuid,
    second: Uuid,
}

impl Queue {
    async fn prepare() -> Option<Self> {
        let url = std::env::var("DATABASE_URL").ok()?;
        let admin = db::connect(&url, 2, 10_000).await.unwrap();
        db::create_trgm(&admin).await.unwrap();
        let schema = format!("shutdown_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("create schema {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let sep = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{sep}options=-csearch_path%3D{schema},public");
        let pool = db::connect(&url, 4, 10_000).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let mut first = jobs::NewJob::new("sweep", json!({}));
        first.priority = 1;
        let first = jobs::enqueue(&pool, first).await.unwrap();
        let second = jobs::enqueue(&pool, jobs::NewJob::new("sweep", json!({})))
            .await
            .unwrap();
        Some(Self {
            admin,
            pool,
            schema,
            url,
            first,
            second,
        })
    }

    async fn block_sweep(&self) -> sqlx::Transaction<'_, sqlx::Postgres> {
        let mut lock = self.pool.begin().await.unwrap();
        sqlx::query("lock table theorems in access exclusive mode")
            .execute(&mut *lock)
            .await
            .unwrap();
        lock
    }

    async fn state(&self, id: Uuid) -> (String, i32) {
        sqlx::query_as("select state, attempts from jobs where id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn interruptions(&self, id: Uuid) -> i32 {
        sqlx::query_scalar("select interruptions from jobs where id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn wait_for_first_claim(&self) {
        timeout(WAIT, async {
            while self.state(self.first).await.0 != "running" {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("worker did not claim the first job");
    }

    async fn drop(self) {
        self.pool.close().await;
        sqlx::query(&format!("drop schema {} cascade", self.schema))
            .execute(&self.admin)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn serve_drains_the_running_job_on_sigterm() {
    assert_drains("serve", libc::SIGTERM, "SIGTERM").await;
}

#[tokio::test]
async fn drain_drains_the_running_job_on_sigint() {
    assert_drains("drain", libc::SIGINT, "SIGINT").await;
}

/// A real elastic worker process, using the production worker database role,
/// drains enabled work and leaves an omitted class parked.
#[tokio::test]
async fn elastic_drain_leaves_omitted_classes_parked() {
    let Some(queue) = Queue::prepare().await else {
        return;
    };
    let mut parked_job = jobs::NewJob::new("verify", json!({}));
    parked_job.cost_class = "S";
    let parked = jobs::enqueue(&queue.pool, parked_job).await.unwrap();
    let mut worker = Worker::start_in(tempfile::tempdir().unwrap(), &queue.url, "drain", 15, true);
    worker.wait_for_exit(Duration::from_secs(20)).await;
    assert_eq!(queue.state(queue.first).await, ("done".into(), 1));
    assert_eq!(queue.state(queue.second).await, ("done".into(), 1));
    assert_eq!(queue.state(parked).await, ("queued".into(), 0));
    queue.drop().await;
}

async fn assert_drains(command: &str, number: libc::c_int, signal: &str) {
    let Some(queue) = Queue::prepare().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let lock = queue.block_sweep().await;
    let mut worker = Worker::start(&queue.url, command, 15);
    queue.wait_for_first_claim().await;

    worker.signal(number);
    worker.wait_for_stop(signal).await;
    lock.commit().await.unwrap();
    worker.wait_for_exit(WAIT).await;

    assert_eq!(queue.state(queue.first).await, ("done".into(), 1));
    assert_eq!(queue.state(queue.second).await, ("queued".into(), 0));
    queue.drop().await;
}

/// 19 Dec 2026: each release restarted the worker, which gave its jobs 25 seconds and then put
/// them back, so every deploy cut off every run under way. Production now gives them minutes to
/// end (stubbi/cloud deploy/apps/qed/worker.yaml). The worker keeps house while they drain: a job
/// of a worker that died meanwhile goes back once its lease ran out, as it would at any other
/// time, and `/healthz` and the queue snapshot stay current. The job that ran when the stop came
/// ends once, on the attempt it was claimed for, with no interruption, and the next worker,
/// started after this one exited, runs only the job that went back.
#[tokio::test]
async fn serve_finishes_its_job_on_sigterm_and_keeps_house_meanwhile() {
    let Some(queue) = Queue::prepare().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let lock = queue.block_sweep().await;
    let mut worker = Worker::start(&queue.url, "serve", 60);
    queue.wait_for_first_claim().await;

    worker.signal(libc::SIGTERM);
    worker.wait_for_stop("SIGTERM").await;
    // A job of a worker that died: its lease ran out while this one drains.
    sqlx::query(
        "update jobs set state = 'running', locked_by = 'worker-gone', locked_at = now(),
                attempts = 1, lease_expires_at = now() - interval '1 second'
         where id = $1",
    )
    .bind(queue.second)
    .execute(&queue.pool)
    .await
    .unwrap();
    // Housekeeping passes every 15 seconds.
    timeout(Duration::from_secs(25), async {
        while queue.state(queue.second).await.0 != "queued" {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the draining worker put back the job whose lease ran out");
    assert_eq!(queue.state(queue.first).await, ("running".into(), 1));

    lock.commit().await.unwrap();
    worker.wait_for_exit(WAIT).await;
    assert_eq!(queue.state(queue.first).await, ("done".into(), 1));
    assert_eq!(queue.interruptions(queue.first).await, 0);
    // The draining worker claimed nothing.
    assert_eq!(queue.state(queue.second).await, ("queued".into(), 0));

    let mut next = Worker::start(&queue.url, "drain", 15);
    next.wait_for_exit(WAIT * 2).await;
    assert_eq!(queue.state(queue.first).await, ("done".into(), 1));
    assert_eq!(queue.interruptions(queue.first).await, 0);
    assert_eq!(queue.state(queue.second).await, ("done".into(), 1));
    assert_eq!(queue.interruptions(queue.second).await, 1);
    queue.drop().await;
}

/// A second SIGTERM ends a long wait for running jobs: the worker puts back what still runs, as
/// at the end of the grace period, and exits.
#[tokio::test]
async fn a_second_sigterm_cuts_the_wait_short_and_puts_back_the_job() {
    let Some(queue) = Queue::prepare().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let started = blocking_environment(dir.path());
    let verify = enqueue_pair(&queue.pool).await;
    let mut worker = Worker::start_in(dir, &queue.url, "serve", 600, false);
    timeout(WAIT, async {
        while !started.exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the local build did not start");

    worker.signal(libc::SIGTERM);
    worker.wait_for_stop("SIGTERM").await;
    let second = Instant::now();
    worker.signal(libc::SIGTERM);
    worker.wait_for_exit(WAIT).await;
    assert!(second.elapsed() < WAIT);
    drop(worker);

    // Back without using an attempt, as at the end of the grace period.
    assert_eq!(queue.state(verify).await, ("queued".into(), 0));
    assert_eq!(queue.interruptions(verify).await, 1);
    queue.drop().await;
}

/// 7 Dec 2026: a rollout stopped the worker mid-run, and the job used an attempt when its lease
/// ran out; one pair ended `fault` that way. A worker that stops puts back what it still runs
/// after the grace period: the job is queued at once with its attempts as they were, its run is
/// abandoned and its candidate queued with the reason.
#[tokio::test]
async fn serve_puts_back_a_job_still_running_after_grace() {
    let Some(queue) = Queue::prepare().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let started = blocking_environment(dir.path());
    let verify = enqueue_pair(&queue.pool).await;
    let mut worker = Worker::start_in(dir, &queue.url, "serve", 1, false);

    timeout(WAIT, async {
        while !started.exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the local build did not start");

    let signaled = Instant::now();
    worker.signal(libc::SIGTERM);
    worker.wait_for_exit(Duration::from_secs(5)).await;
    assert!(signaled.elapsed() >= Duration::from_secs(1));
    drop(worker);

    let (locked_by, ready): (Option<String>, bool) =
        sqlx::query_as("select locked_by, run_after <= now() from jobs where id = $1")
            .bind(verify)
            .fetch_one(&queue.pool)
            .await
            .unwrap();
    assert_eq!((locked_by, ready), (None, true));
    assert_eq!(queue.state(verify).await, ("queued".into(), 0));
    let (run, candidate, reason): (String, String, String) = sqlx::query_as(
        "select r.state, c.state, c.reason from runs r join candidates c on c.id = r.candidate_id
         where r.job_id = $1",
    )
    .bind(verify)
    .fetch_one(&queue.pool)
    .await
    .unwrap();
    assert_eq!((run.as_str(), candidate.as_str()), ("abandoned", "queued"));
    assert!(
        reason.starts_with("the worker stopped before the run ended"),
        "{reason}"
    );
    assert_eq!(queue.state(queue.first).await, ("queued".into(), 0));
    queue.drop().await;
}

fn blocking_environment(root: &Path) -> PathBuf {
    let env = root.join("environments");
    let toolchain = root.join("toolchain");
    std::fs::create_dir_all(&env).unwrap();
    std::fs::create_dir_all(toolchain.join("bin")).unwrap();
    std::fs::create_dir_all(toolchain.join("lib/lean")).unwrap();
    let lean = toolchain.join("bin/lean");
    // Exit when the test removes its temporary directory, even after the worker has gone.
    std::fs::write(
        &lean,
        r#"#!/bin/sh
printf 'started' > "$LEAN_SYSROOT/started"
i=0
while [ -d "$LEAN_SYSROOT" ] && [ "$i" -lt 200 ]; do
    i=$((i + 1))
    /bin/sleep 0.1
done
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&lean, std::fs::Permissions::from_mode(0o755)).unwrap();
    let reference = env.join("reference.json");
    std::fs::write(
        &reference,
        r#"{"toolchain":"test","lean_githash":"","export_sha256":"","constants":{}}"#,
    )
    .unwrap();
    std::fs::write(
        env.join("env-shutdown-test.json"),
        json!({
            "id": "shutdown-test",
            "toolchain": "test",
            "toolchain_dir": toolchain,
            "exporter": lean,
            "reference": reference,
            "kernel_profile": "test",
            "kernels": [],
        })
        .to_string(),
    )
    .unwrap();
    toolchain.join("started")
}

async fn enqueue_pair(pool: &PgPool) -> Uuid {
    sqlx::query("insert into sources (id, name, kind) values ('shutdown', 'Shutdown', 'library')")
        .execute(pool)
        .await
        .unwrap();
    let candidate: Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, payload, state)
         values ('shutdown', 'pair', 'pair', $1, 'queued') returning id",
    )
    .bind(json!({
        "environment": "shutdown-test",
        "spec": {
            "kind": "pair",
            "source": "shutdown",
            "external_id": "pair",
            "challenge": [{"module": "Challenge", "path": "Challenge.lean", "text": ""}],
            "solution": {"module": "QedSubmission", "path": "Solution.lean", "text": ""},
            "target": "target",
            "target_module": "Challenge",
        }
    }))
    .fetch_one(pool)
    .await
    .unwrap();
    let mut job = jobs::NewJob::new("verify", json!({"candidate": candidate}));
    job.priority = 0;
    jobs::enqueue(pool, job).await.unwrap()
}

#[tokio::test]
async fn serve_exits_on_sigterm_while_waiting_for_the_schema() {
    let Some(queue) = Queue::prepare().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let mut lock = queue.pool.begin().await.unwrap();
    sqlx::query("lock table _sqlx_migrations in access exclusive mode")
        .execute(&mut *lock)
        .await
        .unwrap();
    let mut worker = Worker::start(&queue.url, "serve", 1);
    timeout(WAIT, async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "select exists (
                    select 1 from pg_locks
                    where relation = '_sqlx_migrations'::regclass and not granted
                )",
            )
            .fetch_one(&queue.pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker did not wait to read the applied migrations");

    worker.signal(libc::SIGTERM);
    worker.wait_for_exit(Duration::from_secs(5)).await;
    assert_eq!(queue.state(queue.first).await, ("queued".into(), 0));
    lock.commit().await.unwrap();
    queue.drop().await;
}
