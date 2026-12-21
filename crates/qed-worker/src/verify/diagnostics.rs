//! Diagnostics are best effort. A new, non-renewable reservation replaces one finished
//! job in the same commit, so claimers always see one occupied place. No proof retry
//! or live step update can follow from a diagnostic.
use super::*;
use qed_core::attestation::Attestation;
use qed_verify::spec::PairSpec;

const LEASE: i64 = 600;
const WINDOW: Duration = Duration::from_secs(480);

pub(super) fn selected(att: &Attestation) -> bool {
    att.claim.result == RunResult::Pass && att.run.limits.contains_key("post_seal_step_timeout_s")
}

pub(super) async fn reserve(
    tx: &mut Transaction<'_, Postgres>,
    verification: Uuid,
    job: Uuid,
) -> anyhow::Result<()> {
    let mut sp = tx.begin().await?;
    let result = sqlx::query(
        "insert into pair_diagnostics(verification_id,cost_class,active_until)
        select $1,cost_class,clock_timestamp()+make_interval(secs=>$3)
        from jobs where id=$2 and state='done' and kind='verify' and run_group is null",
    )
    .bind(verification)
    .bind(job)
    .bind(LEASE as f64)
    .execute(&mut *sp)
    .await;
    match result {
        Ok(_) => sp.commit().await?,
        Err(e) => {
            sp.rollback().await?;
            tracing::warn!(%verification,error=%e,"could not reserve diagnostics");
        }
    }
    Ok(())
}

pub(super) async fn after_commit(
    app: &App,
    ctx: &Context<'_>,
    spec: &PairSpec,
    out: &RunOutput,
    verification: Uuid,
    since: std::time::Instant,
) {
    let result = run(app, ctx, spec, out, verification, since).await;
    let digest = match result {
        Ok(digest) => digest,
        Err(error) => {
            tracing::warn!(%verification,%error,"post-seal diagnostics incomplete");
            // Cancellation can drop a submitted Job before normal cleanup. Let
            // the reaper remove it in the final two minutes of this reservation.
            return;
        }
    };
    if let Err(error)=sqlx::query("update pair_diagnostics set active_until=null, report_sha256=$2 where verification_id=$1 and active_until is not null")
        .bind(verification).bind(digest).execute(&app.pool).await {
        tracing::warn!(%verification,%error,"diagnostic reservation will expire");
    }
}

async fn run(
    app: &App,
    ctx: &Context<'_>,
    spec: &PairSpec,
    out: &RunOutput,
    verification: Uuid,
    since: std::time::Instant,
) -> anyhow::Result<String> {
    let id:Uuid=sqlx::query_scalar("select id from pair_diagnostics where verification_id=$1 and active_until>statement_timestamp()")
        .bind(verification).fetch_one(&app.pool).await?;
    let path = app.config.work_root.join(format!("qed-run-{id}"));
    let fence = crate::kube::Fence::since(LEASE, since);
    anyhow::ensure!(
        since.elapsed() < WINDOW && fence.holds(),
        "diagnostics expired before dispatch"
    );
    let _registration = app
        .kube
        .as_ref()
        .map(|k| k.fence(&path, fence))
        .transpose()?;
    let work = WorkDir::create(path)?;
    // The primary volume has already been released. Only the two verified export files
    // are inputs. No job lease, live observer, slot claim or mutable directory is shared.
    let exports = work.path().join("exports");
    std::fs::create_dir(&exports)?;
    for name in ["challenge.ndjson", "solution.ndjson"] {
        let source = ctx.work.join("exports").join(name);
        anyhow::ensure!(
            source.symlink_metadata()?.is_file(),
            "expected a regular export"
        );
        std::fs::hard_link(source, exports.join(name))?;
    }
    let diagnostic = Context {
        executor: app.executor.as_ref(),
        work: work.path().to_owned(),
        run_id: id.to_string(),
        observer: &pipeline::NoObserver,
        modules: None,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        pair_readers_prestage_canary: false,
        warm_placement_canary: false,
        ..ctx.clone()
    };
    let report = tokio::time::timeout_at(
        Instant::from_std(since + WINDOW),
        pipeline::advisory::diagnose(&diagnostic, spec, out),
    )
    .await;
    app.executor.finish(work.path()).await;
    let report = report??;
    let faults = report
        .steps
        .iter()
        .filter(|s| s.verdict == StepVerdict::Fault)
        .count();
    let digest = app.blobs.put(serde_json::to_vec(&report)?).await?;
    tracing::info!(%verification,%digest,faults,"post-seal diagnostic report stored");
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn one_expiring_reservation_survives_the_seal_and_counts_in_both_schedulers()
    -> anyhow::Result<()> {
        let Some(pool) = crate::testing::pool().await else {
            return Ok(());
        };
        let (_, job) = crate::testing::pair(&pool, "advisory-origin").await;
        sqlx::query("update jobs set state='done',finished_at=now() where id=$1")
            .bind(job)
            .execute(&pool)
            .await?;
        let verification:Uuid=sqlx::query_scalar("insert into verifications(verifier_version,started_at,finished_at,result,reason,attestation,attestation_sha256)
             values('test',now(),now(),'pass','','{}',repeat('c',64)) returning id").fetch_one(&pool).await?;
        let mut tx = pool.begin().await?;
        reserve(&mut tx, verification, job).await?;
        tx.commit().await?;
        let id: String =
            sqlx::query_scalar("select id::text from pair_diagnostics where verification_id=$1")
                .bind(verification)
                .fetch_one(&pool)
                .await?;
        assert!(crate::app::running_runs(&pool).await?.contains(&id));
        let (_, next) = crate::testing::pair(&pool, "advisory-next").await;
        let kinds = ["verify".to_string()];
        let classes = jobs::ElasticClasses::new(
            &["S", "M", "L", "XL"]
                .into_iter()
                .map(|s| (s.to_string(), 1))
                .collect(),
        )?;
        let room = || {
            sqlx::query_as::<_, (bool, bool)>(jobs::RUNS_WITHIN)
                .bind(1_i64)
                .bind(1_i64)
                .fetch_one(&pool)
        };
        assert_eq!(room().await?, (false, false));
        assert!(
            jobs::claim_elastic(&pool, "w", &kinds, &classes, 60, Some(1))
                .await?
                .is_none()
        );
        // A cancelled diagnostic Job is reapable before another claim may
        // take its capacity, even if the worker has disappeared.
        sqlx::query("update pair_diagnostics set active_until=now()+interval '110 seconds' where verification_id=$1").bind(verification).execute(&pool).await?;
        assert!(!crate::app::running_runs(&pool).await?.contains(&id));
        assert_eq!(room().await?, (false, false));
        assert!(
            jobs::claim_elastic(&pool, "w", &kinds, &classes, 60, Some(1))
                .await?
                .is_none()
        );
        sqlx::query("update pair_diagnostics set active_until=now()-interval '1 second' where verification_id=$1").bind(verification).execute(&pool).await?;
        assert!(!crate::app::running_runs(&pool).await?.contains(&id));
        assert_eq!(room().await?, (true, true));
        assert_eq!(
            jobs::claim_elastic(&pool, "w", &kinds, &classes, 60, Some(1))
                .await?
                .unwrap()
                .job
                .id,
            next
        );
        Ok(())
    }
}
