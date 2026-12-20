//! The `publish` job (ADR 0045): check a public source once, decide every item that waits for
//! it, and apply the withdrawals of its items. The check runs one fetch step through the worker's
//! executor; the decisions read only hashes and the sealed private evidence, and publish a passing
//! item by recording a public copy of its private verification.

use std::future::Future;
use std::path::PathBuf;

use qed_core::db::batch_publications::{self as db, Begin};
use qed_core::db::jobs;
use qed_verify::source_check::Checked;
use uuid::Uuid;

use crate::app::App;
use crate::verify::{Leases, WorkDir};

/// Items decided in one transaction.
const PAGE: i64 = 500;
/// How long a job waits while another job of its source checks it.
const BUSY_SECS: i64 = 60;

/// Run a `publish` job with the verifier's source check.
pub async fn run(app: &App, job: &jobs::Job) -> anyhow::Result<()> {
    run_with(app, job, |work, source| {
        let executor = app.executor.clone();
        async move {
            qed_verify::source_check::check(
                executor.as_ref(),
                &work,
                &source.repository,
                &source.commit,
            )
            .await
        }
    })
    .await
}

/// Run a `publish` job with `check`, which checks a source in a fresh work directory. An error is
/// a fault: the job is tried again with backoff, and its items wait. A check the cluster had no
/// room for waits for room without using an attempt, as a run does.
pub(crate) async fn run_with<F, Fut>(app: &App, job: &jobs::Job, check: F) -> anyhow::Result<()>
where
    F: FnOnce(PathBuf, db::Source) -> Fut,
    Fut: Future<Output = anyhow::Result<Checked>>,
{
    let id: Uuid = job.payload["source"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("a publish job names its source"))?
        .parse()?;
    let Some(source) = db::source(&app.pool, id).await? else {
        jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
        return Ok(());
    };
    // Renew the lease until the job is done: the check, its record, and the decisions of every
    // item, which take a transaction per page. Every way out of this function stops the renewal,
    // a panic included.
    let lease = Leases::renew(app, &[job]);
    // Every job asks, whatever the source's state: `begin_check` is what queues again a source
    // refused for what GitHub showed, and what takes up again an item asked for again since its
    // refusal. A source that is not queued answers `Settled`.
    match db::begin_check(&app.pool, id, job.id).await? {
        Begin::Busy => {
            // The job that checks the source settles what it finds; this one comes back for
            // what was asked after it began.
            anyhow::ensure!(
                db::defer_job(
                    &app.pool,
                    job.id,
                    &app.config.worker_id,
                    job.locked_at,
                    BUSY_SECS
                )
                .await?,
                "the job's lease was lost while another job checked its source"
            );
            return Ok(());
        }
        Begin::Settled => {}
        Begin::Check(check_id) => {
            let work = WorkDir::create(app.config.work_root.join(format!("qed-run-{check_id}")))?;
            let checked = check(work.path().to_path_buf(), source.clone()).await;
            app.executor.finish(work.path()).await;
            anyhow::ensure!(
                !lease.lost(0),
                "the job's lease was lost during the source check; another worker has it"
            );
            if !record(app, job, id, check_id, checked).await? {
                return Ok(());
            }
        }
    }
    // Another job may have settled the source meanwhile; decide with what is recorded now.
    let source = db::source(&app.pool, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("publication source {id} is gone"))?;
    for (state, n) in db::settle(&app.pool, &source, PAGE).await? {
        crate::metrics::publication_items(state, n);
    }
    let withdrawn = db::apply_withdrawals(&app.pool, id).await?;
    if withdrawn > 0 {
        crate::metrics::publication_items("withdrawn", withdrawn);
    }
    jobs::complete_claimed(&app.pool, job.id, &app.config.worker_id, job.locked_at).await?;
    Ok(())
}

/// Record what a check found. False when the job waits for room instead and is done for now.
async fn record(
    app: &App,
    job: &jobs::Job,
    id: Uuid,
    check_id: Uuid,
    checked: anyhow::Result<Checked>,
) -> anyhow::Result<bool> {
    match checked {
        Ok(Checked::Confirmed(c)) => {
            let notice = c
                .notice
                .as_ref()
                .map(|n| (n.path.as_str(), n.text.as_str(), n.blob.as_str()));
            let recorded = db::confirm(
                &app.pool,
                id,
                check_id,
                &db::Confirmation {
                    licence: c.licence.spdx,
                    licence_path: &c.licence.path,
                    licence_blob: &c.licence.blob,
                    licence_sha256: &c.licence.sha256,
                    notice,
                    files: c.files,
                    lean_files: &c.lean_files,
                },
            )
            .await?;
            if recorded {
                crate::metrics::publication_source_checked("confirmed");
                tracing::info!(source = %id, files = c.files, licence = c.licence.spdx, "publication source confirmed");
            } else {
                tracing::info!(source = %id, "publication source settled by another check meanwhile");
            }
        }
        Ok(Checked::Refused { reason, detail }) => {
            if db::refuse(&app.pool, id, check_id, reason, &detail).await? {
                crate::metrics::publication_source_checked("refused");
                tracing::info!(source = %id, reason, detail, "publication source refused");
            } else {
                tracing::info!(source = %id, "publication source settled by another check meanwhile");
            }
        }
        Err(error) => {
            if let Some(refusal) = crate::room::no_room(&error) {
                let why = refusal.why.as_str();
                let refused_secs = i64::try_from(refusal.waited.as_secs()).unwrap_or(i64::MAX);
                let waited = jobs::wait_for_room_claimed(
                    &app.pool,
                    job.id,
                    &app.config.worker_id,
                    job.locked_at,
                    why,
                    refused_secs,
                    app.config.room_wait_secs,
                )
                .await?;
                anyhow::ensure!(
                    waited.is_some(),
                    "the job's lease was lost while its source check waited for room"
                );
                tracing::info!(source = %id, why, "no room in the cluster for a source check; the job waits");
                return Ok(false);
            }
            crate::metrics::publication_source_checked("fault");
            return Err(error);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_verify::local::Sandbox;
    use qed_verify::pipeline::LocalExecutor;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn repository(dir: &Path, licence: &str) -> String {
        std::fs::create_dir_all(dir.join("proofs")).unwrap();
        std::fs::write(dir.join("LICENSE"), licence).unwrap();
        std::fs::write(dir.join("proofs/x.lean"), "theorem x : True := trivial\n").unwrap();
        git(dir, &["init", "--quiet", "-b", "main"]);
        git(dir, &["add", "."]);
        git(dir, &["commit", "--quiet", "-m", "first"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// A publish job whose claim's lease ran out, and that this worker claimed again since,
    /// completes nothing and defers nothing: the job is the later claim's (ADR 0053, decision 10).
    #[tokio::test]
    async fn a_publish_job_whose_lease_ran_out_completes_nothing() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        // A source that is gone: the job completes without a check.
        let (stale, later) = crate::testing::claimed_twice(
            &pool,
            "publish",
            serde_json::json!({"source": Uuid::new_v4()}),
        )
        .await;
        let no_check = |_: PathBuf, _: db::Source| async {
            Err::<Checked, _>(anyhow::anyhow!("no source to check"))
        };
        run_with(&app, &stale, no_check).await.unwrap();
        assert_eq!(crate::testing::job_state(&pool, later.id).await, "running");
        assert!(
            !db::defer_job(&pool, later.id, "w", stale.locked_at, BUSY_SECS)
                .await
                .unwrap()
        );
        assert_eq!(crate::testing::job_state(&pool, later.id).await, "running");
        run_with(&app, &later, no_check).await.unwrap();
        assert_eq!(crate::testing::job_state(&pool, later.id).await, "done");
    }

    async fn queued(app: &App, commit: &str) -> (Uuid, jobs::Job) {
        let source: Uuid = sqlx::query_scalar(
            "insert into publication_sources (repository, repo_key, commit)
             values ('https://github.com/o/r', 'github.com/o/r', $1) returning id",
        )
        .bind(commit)
        .fetch_one(&app.pool)
        .await
        .unwrap();
        let queued = jobs::enqueue(
            &app.pool,
            jobs::NewJob::new("publish", serde_json::json!({"source": source})),
        )
        .await
        .unwrap();
        sqlx::query("insert into publication_source_jobs (job_id, source_id) values ($1, $2)")
            .bind(queued)
            .bind(source)
            .execute(&app.pool)
            .await
            .unwrap();
        let job = jobs::claim(
            &app.pool,
            "w",
            &["publish".to_string()],
            &["M".to_string()],
            60,
        )
        .await
        .unwrap()
        .unwrap();
        (source, job)
    }

    /// The source's repository, read from a local copy instead of GitHub.
    async fn check_local(app: &App, job: &jobs::Job, repo: &Path) -> anyhow::Result<()> {
        let executor = app.executor.clone();
        let repo = repo.to_path_buf();
        let running = app.pool.clone();
        run_with(app, job, |work, source| async move {
            // While the check runs, the reaper counts its work directory as a running run's.
            let under_way: Vec<String> = sqlx::query_scalar(db::CHECKS_UNDER_WAY_SQL)
                .fetch_all(&running)
                .await?;
            assert_eq!(
                under_way,
                vec![
                    work.file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .trim_start_matches("qed-run-")
                        .to_string()
                ]
            );
            qed_verify::source_check::check_local(executor.as_ref(), &work, &repo, &source.commit)
                .await
        })
        .await
    }

    #[tokio::test]
    async fn a_source_is_checked_once_and_its_result_recorded() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = repository(
            &repo,
            include_str!("../../qed-core/tests/fixtures/licences/MIT.txt"),
        );
        let (source, job) = queued(&app, &commit).await;
        check_local(&app, &job, &repo).await.unwrap();
        let (state, licence, files): (String, Option<String>, Option<i32>) =
            sqlx::query_as("select state, licence, files from publication_sources where id = $1")
                .bind(source)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            (state.as_str(), licence.as_deref(), files),
            ("confirmed", Some("MIT"), Some(2))
        );
        let blob: String = sqlx::query_scalar(
            "select blob from publication_source_files where source_id = $1 and path = 'proofs/x.lean'",
        )
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            blob,
            qed_core::git::blob_id(b"theorem x : True := trivial\n")
        );
        let done: String = sqlx::query_scalar("select state from jobs where id = $1")
            .bind(job.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(done, "done");
        assert!(!root.path().join("work").join("qed-run-").exists());
    }

    #[tokio::test]
    async fn an_unknown_licence_is_refused_and_a_fault_leaves_the_source_queued() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = repository(&repo, "All rights reserved.\n");
        let (source, job) = queued(&app, &commit).await;
        check_local(&app, &job, &repo).await.unwrap();
        let (state, reason): (String, Option<String>) =
            sqlx::query_as("select state, reason from publication_sources where id = $1")
                .bind(source)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            (state.as_str(), reason.as_deref()),
            ("refused", Some("licence_unrecognised"))
        );

        let (other, job) = queued(&app, &"0".repeat(40)).await;
        let error = run_with(&app, &job, |_, _| async { anyhow::bail!("no network") })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no network"));
        let state: String =
            sqlx::query_scalar("select state from publication_sources where id = $1")
                .bind(other)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "queued");
    }

    /// A client's batch of two items, `a` and `b` (ordinals 0 and 1), that publication rows can
    /// name.
    async fn batch(pool: &sqlx::PgPool) -> Uuid {
        sqlx::query(
            "insert into environments (id, toolchain) values ('test', 'leanprover/lean4:v4.36.0')
             on conflict do nothing",
        )
        .execute(pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name)
             values ('agent', 'qed:observer', 'Observer') returning id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let token = format!("qedv_{}", "a".repeat(64));
        qed_core::db::verification_batches::issue(
            pool,
            qed_core::db::verification_batches::Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(100),
                in_flight: Some(100),
                bytes_per_hour: Some(1 << 20),
                by: "test",
            },
            &qed_core::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        let items: Vec<_> = ["a", "b"]
            .iter()
            .map(|k| {
                serde_json::json!({
                    "key": k, "environment": "test",
                    "input": {"kind": "pair",
                        "challenge": [{"module": "Stmt", "path": format!("statements/{k}.lean"),
                                       "text": "theorem main : True := sorry"}],
                        "solution": {"path": format!("proofs/{k}.lean"),
                                     "text": "import Stmt\ntheorem solution : True := True.intro"},
                        "comparison": {"kind": "statement", "module": "Stmt", "target": "main",
                                       "result": "solution", "polarity": "proof"}}
                })
            })
            .collect();
        let (id, _) = qed_core::db::verification_batches::submit(
            pool,
            &token,
            &serde_json::from_value(serde_json::json!({
                "schema": "qed.verification-batch/v1",
                "request_id": "5d0c9a7e-3b1f-4c2d-8e6a-0f9b8c7d6e5a",
                "items": items,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        id
    }

    /// The state and reason of each publication row of `source`, by ordinal.
    async fn rows(pool: &sqlx::PgPool, source: Uuid) -> Vec<(i32, String, Option<String>)> {
        sqlx::query_as(
            "select ordinal, state, reason from batch_publications where source_id = $1
             order by ordinal",
        )
        .bind(source)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// A source refused for what GitHub showed is checked again by the job that a request after
    /// the refusal queued: an item asked for since, and one asked for again, take that check's
    /// result. A confirmed source decides an item asked for again without a check, and a source
    /// refused for its own files is not checked again.
    #[tokio::test]
    async fn a_source_refused_for_what_github_showed_is_checked_again() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        let batch = batch(&pool).await;
        let refused = |source: Uuid, reason: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "update publication_sources set state = 'refused', reason = $2, detail = 'x',
                         checked_at = now() - interval '1 hour'
                     where id = $1",
                )
                .bind(source)
                .bind(reason)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        // An hour ago the check found no repository and refused `a`. Then `a` was asked for
        // again, and `b` for the first time.
        let (source, job) = queued(&app, &"2".repeat(40)).await;
        refused(source, "repository_not_found").await;
        sqlx::query(
            "insert into batch_publications
                 (batch_id, ordinal, source_id, state, reason, detail, requested_at, updated_at)
             values ($1, 0, $2, 'source_refused', 'repository_not_found', 'x', now(),
                     now() - interval '1 hour'),
                    ($1, 1, $2, 'checking_source', null, null, now(), now())",
        )
        .bind(batch)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
        let checked = Arc::new(AtomicBool::new(false));
        let flag = checked.clone();
        run_with(&app, &job, |_, _| async move {
            flag.store(true, Ordering::SeqCst);
            Ok(Checked::Refused {
                reason: "commit_not_found",
                detail: "the repository has no commit 2222222".into(),
            })
        })
        .await
        .unwrap();
        assert!(
            checked.load(Ordering::SeqCst),
            "the source is checked again"
        );
        let found = Some("commit_not_found".to_string());
        assert_eq!(
            rows(&pool, source).await,
            [
                (0, "source_refused".to_string(), found.clone()),
                (1, "source_refused".to_string(), found)
            ]
        );
        let done: String = sqlx::query_scalar("select state from jobs where id = $1")
            .bind(job.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(done, "done");
        // Refused for what GitHub showed with nothing asked for since: the next job does not
        // check it.
        let again = jobs::enqueue(
            &app.pool,
            jobs::NewJob::new("publish", serde_json::json!({"source": source})),
        )
        .await
        .unwrap();
        let again = jobs::claim(
            &app.pool,
            "w",
            &["publish".to_string()],
            &["M".to_string()],
            60,
        )
        .await
        .unwrap()
        .filter(|j| j.id == again)
        .unwrap();
        run_with(&app, &again, |_, _| async {
            panic!("nothing was asked for since the refusal")
        })
        .await
        .unwrap();

        // A confirmed source: `a`, refused there before the source was confirmed and asked for
        // again, is decided with no check (it has no sealed pass).
        let (source, job) = queued(&app, &"3".repeat(40)).await;
        sqlx::query("update publication_sources set state = 'confirmed' where id = $1")
            .bind(source)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into batch_publications
                 (batch_id, ordinal, source_id, state, reason, detail, requested_at, updated_at)
             values ($1, 0, $2, 'source_refused', 'repository_moved', 'x', now(),
                     now() - interval '1 hour')",
        )
        .bind(batch)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
        run_with(&app, &job, |_, _| async {
            panic!("a confirmed source is not checked")
        })
        .await
        .unwrap();
        assert_eq!(
            rows(&pool, source).await,
            [(
                0,
                "not_listable".to_string(),
                Some("not_passed".to_string())
            )]
        );

        // A source refused for its own files is not checked again, and its items stay refused.
        let (source, job) = queued(&app, &"4".repeat(40)).await;
        refused(source, "licence_unrecognised").await;
        sqlx::query(
            "insert into batch_publications
                 (batch_id, ordinal, source_id, state, reason, detail, requested_at, updated_at)
             values ($1, 1, $2, 'source_refused', 'licence_unrecognised', 'x', now(),
                     now() - interval '1 hour')",
        )
        .bind(batch)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
        run_with(&app, &job, |_, _| async {
            panic!("a final refusal is not checked again")
        })
        .await
        .unwrap();
        assert_eq!(
            rows(&pool, source).await,
            [(
                1,
                "source_refused".to_string(),
                Some("licence_unrecognised".to_string())
            )]
        );
    }

    /// One job checks a source at a time: a second job of the same source waits without using an
    /// attempt, and a check the cluster had no room for waits for room the same way.
    #[tokio::test]
    async fn a_second_job_and_a_check_without_room_wait_without_an_attempt() {
        let Some(pool) = crate::testing::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let app = crate::testing::app(
            &pool,
            root.path(),
            Arc::new(LocalExecutor::new(Sandbox::None)),
            None,
            "M=1",
        );
        let (source, first) = queued(&app, &"1".repeat(40)).await;
        assert!(matches!(
            db::begin_check(&app.pool, source, first.id).await.unwrap(),
            Begin::Check(_)
        ));
        let second = jobs::enqueue(
            &app.pool,
            jobs::NewJob::new("publish", serde_json::json!({"source": source})),
        )
        .await
        .unwrap();
        let second = jobs::claim(
            &app.pool,
            "w",
            &["publish".to_string()],
            &["M".to_string()],
            60,
        )
        .await
        .unwrap()
        .filter(|j| j.id == second)
        .unwrap();
        run_with(&app, &second, |_, _| async {
            panic!("only one check runs")
        })
        .await
        .unwrap();
        let (state, attempts): (String, i32) =
            sqlx::query_as("select state, attempts from jobs where id = $1")
                .bind(second.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), attempts), ("queued", 0));

        // The first job's check finds no room: it waits too, and the source stays queued.
        let refusal = crate::room::NoRoom::new(
            "the quota of qed-verify has no room",
            std::time::Duration::from_secs(1),
        );
        run_with(&app, &first, |_, _| async move { Err(refusal.into()) })
            .await
            .unwrap();
        let (state, attempts): (String, i32) =
            sqlx::query_as("select state, attempts from jobs where id = $1")
                .bind(first.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), attempts), ("queued", 0));
        let state: String =
            sqlx::query_scalar("select state from publication_sources where id = $1")
                .bind(source)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "queued");
    }
}
