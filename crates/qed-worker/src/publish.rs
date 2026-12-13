//! The `publish` job (ADR 0045): check a public source once, decide every item that waits for
//! it, and apply the withdrawals of its items. The check runs one fetch step through the worker's
//! executor; the decisions read only hashes and the sealed private evidence.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use qed_core::db::batch_publications as db;
use qed_core::db::jobs;
use qed_verify::source_check::Checked;
use uuid::Uuid;

use crate::app::App;
use crate::verify::WorkDir;

/// Items decided in one transaction.
const PAGE: i64 = 500;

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
/// a fault: the job is tried again with backoff, and its items wait.
pub(crate) async fn run_with<F, Fut>(app: &App, job: &jobs::Job, check: F) -> anyhow::Result<()>
where
    F: FnOnce(PathBuf, db::Source) -> Fut,
    Fut: Future<Output = anyhow::Result<Checked>>,
{
    let id: Uuid = job.payload["source"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("a publish job names its source"))?
        .parse()?;
    let Some(mut source) = db::source(&app.pool, id).await? else {
        jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
        return Ok(());
    };
    if source.state == "queued"
        && let Some(check_id) = db::begin_check(&app.pool, id).await?
    {
        let work = WorkDir::create(app.config.work_root.join(format!("qed-run-{check_id}")))?;
        let (lost, heartbeat) = keep_lease(app, job.id);
        let checked = check(work.path().to_path_buf(), source.clone()).await;
        heartbeat.abort();
        app.executor.finish(work.path()).await;
        anyhow::ensure!(
            !lost.load(Ordering::SeqCst),
            "the job's lease was lost during the source check; another worker has it"
        );
        match checked {
            Ok(Checked::Confirmed(c)) => {
                let notice = c
                    .notice
                    .as_ref()
                    .map(|n| (n.path.as_str(), n.text.as_str()));
                db::confirm(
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
                crate::metrics::publication_source_checked("confirmed");
                tracing::info!(source = %id, files = c.files, licence = c.licence.spdx, "publication source confirmed");
            }
            Ok(Checked::Refused { reason, detail }) => {
                db::refuse(&app.pool, id, check_id, reason, &detail).await?;
                crate::metrics::publication_source_checked("refused");
                tracing::info!(source = %id, reason, detail, "publication source refused");
            }
            Err(error) => {
                crate::metrics::publication_source_checked("fault");
                return Err(error);
            }
        }
    }
    // Another job may have settled the source meanwhile; decide with what is recorded now.
    source = db::source(&app.pool, id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("publication source {id} is gone"))?;
    for (state, n) in db::settle(&app.pool, &source, PAGE).await? {
        crate::metrics::publication_items(state, n);
    }
    let withdrawn = db::apply_withdrawals(&app.pool, id).await?;
    if withdrawn > 0 {
        crate::metrics::publication_items("withdrawn", withdrawn);
    }
    jobs::complete(&app.pool, job.id, &app.config.worker_id).await?;
    Ok(())
}

/// Renew the job's lease while the check runs; the flag says whether it was lost.
fn keep_lease(app: &App, job: Uuid) -> (Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    let lost = Arc::new(AtomicBool::new(false));
    let pool = app.pool.clone();
    let worker = app.config.worker_id.clone();
    let lease = app.config.lease_secs;
    let flag = lost.clone();
    let handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs((lease / 3).max(1) as u64)).await;
            match jobs::heartbeat(&pool, job, &worker, lease).await {
                Ok(true) => {}
                Ok(false) => {
                    flag.store(true, Ordering::SeqCst);
                    break;
                }
                Err(error) => tracing::warn!(%error, "lease renewal failed; retrying"),
            }
        }
    });
    (lost, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_verify::local::Sandbox;
    use qed_verify::pipeline::LocalExecutor;
    use std::path::Path;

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
            "MIT License\nPermission is hereby granted, free of charge",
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
}
