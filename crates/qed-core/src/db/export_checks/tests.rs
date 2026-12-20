//! The intake, the cap and its queue, the deadline, the budget's reservations and the lease
//! fences of checks of submitted exports, against Postgres (ADR 0056, Work 6).

use super::*;
use crate::db::testdb;
use crate::export_check::tests::sample_request;
use crate::export_check::{DEFAULT_IN_FLIGHT_CAP, KERNEL_CPU_SECS, Stored};

const ENV: &str = "v4.33.1-fc-9097e2f9";

fn serving() -> Serving {
    Serving::only([ENV])
}

async fn pool() -> Option<PgPool> {
    let pool = testdb::pool().await?;
    sqlx::query("insert into environments (id, toolchain, image_digest) values ($1, 'leanprover/lean4:v4.33.1', 'sha256:' || repeat('e', 64))")
        .bind(ENV)
        .execute(&pool)
        .await
        .unwrap();
    Some(pool)
}

async fn account(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, display_name) values ('agent', 'checks') returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Set `account`'s limits on checks as the owner does (`qed-worker limits set`); `None` keeps one.
async fn set_limits(
    pool: &PgPool,
    account: Uuid,
    in_flight: Option<i32>,
    kernel_secs: Option<i64>,
) -> Result<(), crate::db::account_limits::Error> {
    use crate::db::account_limits::{self, Change, Limit, Target};
    let mut values = Vec::new();
    if let Some(n) = in_flight {
        values.push((Limit::ExportChecksInFlight, i64::from(n)));
    }
    if let Some(secs) = kernel_secs {
        values.push((Limit::KernelSecondsPast30sPerMonth, secs));
    }
    let target = Target::Account {
        id: account,
        handle: None,
    };
    let change = Change {
        values,
        ..Change::default()
    };
    account_limits::set(pool, &target, &change, "test").await?;
    Ok(())
}

fn request(owner: Uuid) -> Request {
    let mut r = sample_request();
    r.owner = owner;
    r.export = Stored {
        sha256: crate::sha256_hex(Uuid::new_v4().as_bytes()),
        bytes: 1200,
    };
    r
}

/// Claim the next check job as worker `worker` does, with a place for either class.
async fn claim(pool: &PgPool, worker: &str) -> Option<jobs::Job> {
    jobs::claim(
        pool,
        worker,
        &[JOB_KIND.to_string()],
        &["S".to_string(), "L".to_string()],
        60,
    )
    .await
    .unwrap()
}

/// Claim the next check job within the room, as the worker's check loop does.
async fn claim_in(pool: &PgPool, budget: Option<i64>, for_checks: i64) -> Option<jobs::Job> {
    jobs::claim_counted(
        pool,
        "w",
        &[JOB_KIND.to_string()],
        &["S".to_string(), "L".to_string()],
        60,
        budget,
        for_checks,
    )
    .await
    .unwrap()
}

fn claim_of<'a>(job: &jobs::Job, worker: &'a str) -> Claim<'a> {
    Claim {
        job: job.id,
        worker,
        locked_at: job.locked_at,
        lease_secs: 60,
    }
}

fn check_of(job: &jobs::Job) -> Uuid {
    job.payload["check"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .expect("a check job names its check")
}

async fn state(pool: &PgPool, id: Uuid) -> (String, Option<String>, Option<String>) {
    sqlx::query_as("select state, outcome, code from export_checks where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

fn passed() -> End {
    End {
        outcome: Outcome::Pass,
        code: None,
        reader_code: None,
        reason: None,
        next_step: None,
        detail: None,
        run_id: None,
        verification_id: None,
    }
}

#[tokio::test]
async fn an_environment_the_setting_does_not_name_is_refused_without_a_row() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    for serving in [Serving::default(), Serving::only(["v4.36.0-core"])] {
        let Err(CreateError::Refused(r)) = create(&pool, &serving, &request(owner)).await else {
            panic!("a check started while the setting names no such environment");
        };
        assert_eq!(r.code, Code::ExportChecksOff);
        assert!(r.next_step.contains("source"), "{}", r.next_step);
    }
    // Named, but QED does not know it.
    let mut r = request(owner);
    r.environment = "v4.99.0-core".into();
    let Err(CreateError::Refused(refusal)) =
        create(&pool, &Serving::only(["v4.99.0-core"]), &r).await
    else {
        panic!("a check started in an environment QED does not know");
    };
    assert_eq!(refusal.code, Code::ExportChecksOff);
    assert_eq!(count(&pool, "select count(*) from export_checks").await, 0);
    assert_eq!(count(&pool, "select count(*) from jobs").await, 0);
    assert_eq!(count(&pool, "select count(*) from runs").await, 0);
}

#[tokio::test]
async fn a_check_starts_with_a_job_on_the_path_its_surface_asks_for() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let lane = create(&pool, &serving(), &request(owner)).await.unwrap();
    assert!(matches!(
        lane,
        Created::Started {
            path: Path::Lane,
            ..
        }
    ));
    let mut item = request(owner);
    item.via = Via::Batch;
    let batch = create(&pool, &serving(), &item).await.unwrap();
    assert!(matches!(
        batch,
        Created::Started {
            path: Path::Batch,
            ..
        }
    ));
    let priorities: Vec<(i32, Value)> =
        sqlx::query_as("select priority, payload from jobs where kind = $1 order by priority")
            .bind(JOB_KIND)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(priorities.len(), 2);
    assert_eq!(priorities[0].0, LANE_PRIORITY);
    assert_eq!(priorities[0].1["check"], lane.id().to_string());
    assert_eq!(priorities[1].0, BATCH_PRIORITY);
    // The lane's check is claimed first; the request reads back as it was given.
    let job = claim(&pool, "w").await.unwrap();
    assert_eq!(check_of(&job), lane.id());
    let Begin::Run(check) = begin(&pool, claim_of(&job, "w"), lane.id()).await.unwrap() else {
        panic!("the claimed check did not begin");
    };
    assert_eq!(check.owner, owner);
    assert_eq!(check.request.owner, owner);
    assert_eq!(check.request.via, Via::Rest);
    assert_eq!(check.attempts, 0);
    let status = status(&pool, owner, lane.id()).await.unwrap().unwrap();
    assert_eq!(status.state, "started");
    assert!(status.started_at.is_some());
    // Another account sees nothing, as for a check that does not exist.
    let other = account(&pool).await;
    assert!(
        super::status(&pool, other, lane.id())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_check_over_the_cap_waits_and_starts_when_one_ends() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let mut started = Vec::new();
    for _ in 0..DEFAULT_IN_FLIGHT_CAP {
        let c = create(&pool, &serving(), &request(owner)).await.unwrap();
        assert!(matches!(c, Created::Started { .. }), "{c:?}");
        started.push(c.id());
    }
    let fifth = create(&pool, &serving(), &request(owner)).await.unwrap();
    let Created::Queued {
        id: fifth,
        deadline,
    } = fifth
    else {
        panic!("a fifth check at a cap of 4 started: {fifth:?}");
    };
    let wait = deadline - Utc::now();
    assert!(
        wait.num_seconds() > QUEUED_SECS - 5 && wait.num_seconds() <= QUEUED_SECS,
        "{wait}"
    );
    assert_eq!(state(&pool, fifth).await.0, "queued");
    // A sixth queues behind the fifth, even once a place is free: first come, first served.
    let sixth = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    // Another account is not held back.
    let other = account(&pool).await;
    assert!(matches!(
        create(&pool, &serving(), &request(other)).await.unwrap(),
        Created::Started { .. }
    ));
    // One ends: the fifth starts in the same transaction, the sixth still waits.
    let job = loop {
        let job = claim(&pool, "w").await.unwrap();
        if started.contains(&check_of(&job)) {
            break job;
        }
    };
    let id = check_of(&job);
    assert!(matches!(
        begin(&pool, claim_of(&job, "w"), id).await.unwrap(),
        Begin::Run(_)
    ));
    assert!(
        end(&pool, claim_of(&job, "w"), id, &passed())
            .await
            .unwrap()
    );
    assert_eq!(
        state(&pool, id).await,
        ("ended".into(), Some("pass".into()), None)
    );
    assert_eq!(state(&pool, fifth).await.0, "started");
    assert_eq!(state(&pool, sixth).await.0, "queued");
    let in_flight = count(
        &pool,
        &format!(
            "select count(*) from export_checks where owner_id = '{owner}' and state = 'started'"
        ),
    )
    .await;
    assert_eq!(in_flight, i64::from(DEFAULT_IN_FLIGHT_CAP));
    // The owner raises the cap: the housekeeping starts the sixth.
    set_limits(&pool, owner, Some(5), None).await.unwrap();
    assert_eq!(promote_all(&pool).await.unwrap(), 1);
    assert_eq!(state(&pool, sixth).await.0, "started");
    assert_eq!(promote_all(&pool).await.unwrap(), 0);
}

#[tokio::test]
async fn a_queued_check_ends_with_in_flight_cap_only_while_its_accounts_checks_all_run() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(1), None).await.unwrap();
    let first = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let queued = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    // The first's job waits for a place in the cluster: both wait for room, not for the cap.
    let wait = |id| {
        let pool = pool.clone();
        async move { status(&pool, owner, id).await.unwrap().unwrap() }
    };
    assert_eq!(wait(first).await.wait, Some(Wait::Room));
    let s = wait(queued).await;
    assert_eq!(s.wait, Some(Wait::Room));
    assert_eq!(s.next_step.unwrap(), Wait::Room.next_step());
    // Not yet: nothing expires before the deadline.
    assert_eq!(expire_queued(&pool).await.unwrap(), Expired::default());
    let past = "update export_checks set deadline = now() - interval '1 second' where id = $1";
    sqlx::query(past).bind(queued).execute(&pool).await.unwrap();
    // Past its deadline while the cluster is full: it keeps its place, its deadline moves on.
    assert_eq!(
        expire_queued(&pool).await.unwrap(),
        Expired { ended: 0, moved: 1 }
    );
    let s = wait(queued).await;
    assert_eq!(s.state, "queued");
    assert!(s.deadline.unwrap() > Utc::now() + chrono::Duration::seconds(QUEUED_SECS - 5));
    // The first runs: now the cap holds the queued one.
    let job = claim(&pool, "w").await.unwrap();
    assert_eq!(check_of(&job), first);
    assert_eq!(wait(first).await.wait, None);
    let s = wait(queued).await;
    assert_eq!(s.wait, Some(Wait::Cap));
    assert!(s.next_step.unwrap().contains("in_flight_cap"));
    sqlx::query(past).bind(queued).execute(&pool).await.unwrap();
    assert_eq!(
        expire_queued(&pool).await.unwrap(),
        Expired { ended: 1, moved: 0 }
    );
    let s = wait(queued).await;
    assert_eq!(s.state, "ended");
    assert_eq!(s.wait, None);
    assert_eq!(s.outcome.as_deref(), Some("in_flight_cap"));
    assert_eq!(s.code.as_deref(), Some("in_flight_cap"));
    // Its reason, next step and detail came with its state.
    assert!(s.reason.unwrap().contains("all of them running"));
    let next = s.next_step.unwrap();
    assert!(next.contains("raise the account's cap of 1"), "{next}");
    assert!(!next.contains("batch"), "{next}");
    assert_eq!(s.detail.unwrap()["in_flight_cap"], 1);
    assert!(s.run_id.is_none() && s.verification_id.is_none());
    assert_eq!(expire_queued(&pool).await.unwrap(), Expired::default());
    // No job was ever made for it.
    assert_eq!(count(&pool, "select count(*) from jobs").await, 1);
}

#[tokio::test]
async fn a_promotion_starts_a_check_past_its_deadline_when_the_cap_allows_it() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(1), None).await.unwrap();
    create(&pool, &serving(), &request(owner)).await.unwrap();
    let queued = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    sqlx::query("update export_checks set deadline = now() - interval '1 second' where id = $1")
        .bind(queued)
        .execute(&pool)
        .await
        .unwrap();
    set_limits(&pool, owner, Some(2), None).await.unwrap();
    assert_eq!(promote_all(&pool).await.unwrap(), 1);
    assert_eq!(state(&pool, queued).await.0, "started");
}

#[tokio::test]
async fn open_checks_are_counted_by_what_they_wait_for() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(1), None).await.unwrap();
    create(&pool, &serving(), &request(owner)).await.unwrap();
    create(&pool, &serving(), &request(owner)).await.unwrap();
    let mut item = request(owner);
    item.via = Via::Batch;
    create(&pool, &serving(), &item).await.unwrap();
    let row = |w: &str, p: &str, n: i64| (w.to_string(), p.to_string(), n);
    // The started lane check's job and the batch item's wait for a place; the queued check waits
    // behind the first, so for room too: one row each, summed.
    assert_eq!(
        open_counts(&pool).await.unwrap(),
        vec![row("room", "batch", 1), row("room", "lane", 2)]
    );
    let job = claim(&pool, "w").await.unwrap();
    assert_eq!(job.payload["class"], "S");
    assert_eq!(
        open_counts(&pool).await.unwrap(),
        vec![
            row("cap", "lane", 1),
            row("room", "batch", 1),
            row("running", "lane", 1)
        ]
    );
}

#[tokio::test]
async fn requests_at_once_never_pass_the_cap() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(3), None).await.unwrap();
    let mut tasks = Vec::new();
    for _ in 0..12 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            create(&pool, &serving(), &request(owner)).await.unwrap()
        }));
    }
    let mut started = 0;
    for t in tasks {
        if matches!(t.await.unwrap(), Created::Started { .. }) {
            started += 1;
        }
    }
    assert_eq!(started, 3);
    assert_eq!(
        count(
            &pool,
            "select count(*) from export_checks where state = 'queued'"
        )
        .await,
        9
    );
}

#[tokio::test]
async fn a_batch_item_with_the_opt_in_and_no_budget_is_refused_with_the_renewal_date() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let mut item = request(owner);
    item.via = Via::Batch;
    item.kernel_time = KernelTime::Batch;
    // 0 hours by default; less than one reservation is not enough either.
    for budget_secs in [None, Some(budget::RESERVATION_SECS - 1)] {
        if let Some(b) = budget_secs {
            set_limits(&pool, owner, None, Some(b)).await.unwrap();
        }
        let Err(CreateError::Refused(r)) = create(&pool, &serving(), &item).await else {
            panic!("an opt-in batch item started without a budget");
        };
        assert_eq!(r.code, Code::KernelBudget);
        let renews =
            budget::renews_at(Utc::now()).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        assert_eq!(r.renews_at.as_deref(), Some(renews.as_str()));
        assert!(r.next_step.contains(&renews));
    }
    assert_eq!(count(&pool, "select count(*) from export_checks").await, 0);
    set_limits(&pool, owner, None, Some(budget::RESERVATION_SECS))
        .await
        .unwrap();
    assert!(matches!(
        create(&pool, &serving(), &item).await.unwrap(),
        Created::Started {
            path: Path::Batch,
            ..
        }
    ));
    // A lane check that opted in starts in the lane: its budget is read when it needs it.
    let other = account(&pool).await;
    let mut lane = request(other);
    lane.kernel_time = KernelTime::Batch;
    assert!(matches!(
        create(&pool, &serving(), &lane).await.unwrap(),
        Created::Started {
            path: Path::Lane,
            ..
        }
    ));
}

/// Start `n` opt-in batch items of `owner` and claim their jobs.
async fn opted_in(pool: &PgPool, owner: Uuid, n: usize) -> Vec<(jobs::Job, Uuid)> {
    let mut claimed = Vec::new();
    for _ in 0..n {
        let mut item = request(owner);
        item.via = Via::Batch;
        item.kernel_time = KernelTime::Batch;
        create(pool, &serving(), &item).await.unwrap();
    }
    while let Some(job) = claim(pool, "w").await {
        let id = check_of(&job);
        assert!(matches!(
            begin(pool, claim_of(&job, "w"), id).await.unwrap(),
            Begin::Run(_)
        ));
        claimed.push((job, id));
    }
    claimed
}

async fn ledger(pool: &PgPool, owner: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "select reserved_secs, charged_secs from export_check_budgets where account_id = $1",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn attempts_at_once_never_reserve_more_than_the_budget_holds() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(10), Some(budget::RESERVATION_SECS))
        .await
        .unwrap();
    let claimed = opted_in(&pool, owner, 4).await;
    assert_eq!(claimed.len(), 4);
    let mut tasks = Vec::new();
    for (job, id) in claimed.clone() {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            reserve(&pool, claim_of(&job, "w"), id).await.unwrap()
        }));
    }
    let mut reserved = 0;
    for t in tasks {
        match t.await.unwrap() {
            Reserve::Reserved => reserved += 1,
            Reserve::Short {
                left_secs,
                renews_at,
            } => {
                assert_eq!(left_secs, 0);
                assert_eq!(renews_at, budget::renews_at(Utc::now()));
            }
            Reserve::Lost => panic!("a claim lost its job"),
        }
    }
    assert_eq!(reserved, 1, "only one reservation fits");
    assert_eq!(ledger(&pool, owner).await, (budget::RESERVATION_SECS, 0));
}

#[tokio::test]
async fn an_attempt_is_charged_past_30_s_and_the_rest_returns() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, None, Some(2 * budget::RESERVATION_SECS))
        .await
        .unwrap();
    let claimed = opted_in(&pool, owner, 2).await;
    let (job, id) = &claimed[0];
    let c = claim_of(job, "w");
    assert_eq!(reserve(&pool, c, *id).await.unwrap(), Reserve::Reserved);
    // A check holds one reservation at a time.
    assert!(reserve(&pool, c, *id).await.is_err());
    let used = [(KERNEL_CPU_SECS + 90) * 1000, 12_000];
    assert_eq!(settle(&pool, c, *id, &used).await.unwrap(), Some(90));
    assert_eq!(ledger(&pool, owner).await, (0, 90));
    // Nothing is left to settle: a second settle charges nothing.
    assert_eq!(settle(&pool, c, *id, &used).await.unwrap(), Some(0));
    assert_eq!(ledger(&pool, owner).await, (0, 90));
    let charged: i64 = sqlx::query_scalar("select charged_secs from export_checks where id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(charged, 90);
    // What was charged is gone from the budget: a reservation still fits once, not twice.
    let (job2, id2) = &claimed[1];
    let c2 = claim_of(job2, "w");
    assert_eq!(reserve(&pool, c2, *id2).await.unwrap(), Reserve::Reserved);
    // The check ends while it holds its reservation: it is charged in full.
    assert!(end(&pool, c2, *id2, &passed()).await.unwrap());
    assert_eq!(
        ledger(&pool, owner).await,
        (0, 90 + budget::RESERVATION_SECS)
    );
}

/// Let `job`'s lease run out and put it back, as the lease expiry does after its worker stopped.
async fn expire(pool: &PgPool, job: &jobs::Job) {
    sqlx::query("update jobs set lease_expires_at = now() - interval '1 second' where id = $1")
        .bind(job.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(jobs::release_expired(pool, false).await.unwrap(), 1);
}

#[tokio::test]
async fn a_worker_whose_lease_ran_out_writes_nothing_and_the_next_claim_settles_its_reservation() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, None, Some(budget::RESERVATION_SECS))
        .await
        .unwrap();
    let (job, id) = opted_in(&pool, owner, 1).await.remove(0);
    let old = claim_of(&job, "w");
    assert_eq!(reserve(&pool, old, id).await.unwrap(), Reserve::Reserved);
    assert!(
        start_attempt(&pool, old, id, 1, Path::Batch, None)
            .await
            .unwrap()
    );
    expire(&pool, &job).await;
    // The stopped worker's claim writes nothing more.
    assert!(
        !start_attempt(&pool, old, id, 2, Path::Batch, None)
            .await
            .unwrap()
    );
    assert!(mark_counted(&pool, old, id).await.unwrap().is_none());
    assert_eq!(settle(&pool, old, id, &[0, 0]).await.unwrap(), None);
    assert_eq!(reserve(&pool, old, id).await.unwrap(), Reserve::Lost);
    assert!(!end(&pool, old, id, &passed()).await.unwrap());
    assert_eq!(state(&pool, id).await.0, "started");
    assert_eq!(ledger(&pool, owner).await, (budget::RESERVATION_SECS, 0));
    // The next claim, by the same worker too, takes the check up and charges the lost attempt in
    // full: its kernels may have used it all.
    let again = claim(&pool, "w").await.unwrap();
    assert_eq!(again.id, job.id);
    let new = claim_of(&again, "w");
    let Begin::Run(check) = begin(&pool, new, id).await.unwrap() else {
        panic!("the next claim did not take the check up");
    };
    assert_eq!(check.attempts, 1);
    assert_eq!(ledger(&pool, owner).await, (0, budget::RESERVATION_SECS));
    assert!(!end(&pool, old, id, &passed()).await.unwrap());
    assert!(end(&pool, new, id, &passed()).await.unwrap());
    assert_eq!(state(&pool, id).await.0, "ended");
    // An ended check has nothing for a later claim of its job to do.
    assert_eq!(begin(&pool, new, id).await.unwrap(), Begin::Lost);
}

#[tokio::test]
async fn a_check_whose_job_failed_ends_as_a_fault_and_starts_the_next() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(1), None).await.unwrap();
    let first = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let second = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let job = claim(&pool, "w").await.unwrap();
    assert_eq!(check_of(&job), first);
    // Its last attempt fails: the worker's error, not the check's.
    sqlx::query("update jobs set attempts = max_attempts where id = $1")
        .bind(job.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        jobs::fail(&pool, job.id, "w", job.locked_at, "boom")
            .await
            .unwrap()
    );
    assert_eq!(state(&pool, first).await.0, "started");
    assert_eq!(end_lost(&pool).await.unwrap(), 1);
    assert_eq!(
        state(&pool, first).await,
        ("ended".into(), Some("fault".into()), Some("fault".into()))
    );
    assert_eq!(state(&pool, second).await.0, "started");
    assert_eq!(end_lost(&pool).await.unwrap(), 0);
}

#[tokio::test]
async fn the_backlog_is_the_oldest_counted_check_without_a_seal() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    assert_eq!(counted_backlog(&pool).await.unwrap(), None);
    let id = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let job = claim(&pool, "w").await.unwrap();
    let c = claim_of(&job, "w");
    assert!(matches!(begin(&pool, c, id).await.unwrap(), Begin::Run(_)));
    assert_eq!(counted_backlog(&pool).await.unwrap(), None);
    let took = mark_counted(&pool, c, id).await.unwrap().unwrap();
    assert!(took < std::time::Duration::from_secs(60), "{took:?}");
    sqlx::query("update export_checks set counted_at = now() - interval '2 hours' where id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let age = counted_backlog(&pool).await.unwrap().unwrap();
    assert!(age.as_secs() >= 7200 && age.as_secs() < 7300, "{age:?}");
    assert!(end(&pool, c, id, &passed()).await.unwrap());
    assert_eq!(counted_backlog(&pool).await.unwrap(), None);
}

#[tokio::test]
async fn a_refusal_after_intake_ends_the_check_without_a_run() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let id = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let job = claim(&pool, "w").await.unwrap();
    let c = claim_of(&job, "w");
    assert!(matches!(begin(&pool, c, id).await.unwrap(), Begin::Run(_)));
    let mut e = End::refused(&Refusal::off(ENV));
    e.code = Some(Code::Refused);
    e.reader_code = Some("name_unresolved".into());
    assert!(end(&pool, c, id, &e).await.unwrap());
    let s = status(&pool, owner, id).await.unwrap().unwrap();
    assert_eq!(s.outcome.as_deref(), Some("refused"));
    assert_eq!(s.code.as_deref(), Some("name_unresolved"));
    assert!(s.run_id.is_none());
    let job_state: String = sqlx::query_scalar("select state from jobs where id = $1")
        .bind(job.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(job_state, "done");
    assert_eq!(count(&pool, "select count(*) from runs").await, 0);
}

#[tokio::test]
async fn batch_items_start_at_once_without_the_cap_and_never_expire() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    set_limits(&pool, owner, Some(4), None).await.unwrap();
    let mut items = Vec::new();
    for _ in 0..100 {
        let mut item = request(owner);
        item.via = Via::Batch;
        let c = create(&pool, &serving(), &item).await.unwrap();
        let Created::Started {
            path: Path::Batch, ..
        } = c
        else {
            panic!("a batch item did not start at once: {c:?}");
        };
        items.push(c.id());
    }
    // The account's lane checks still get its cap of 4.
    let mut lane = Vec::new();
    for _ in 0..4 {
        let c = create(&pool, &serving(), &request(owner)).await.unwrap();
        assert!(
            matches!(
                c,
                Created::Started {
                    path: Path::Lane,
                    ..
                }
            ),
            "{c:?}"
        );
        lane.push(c.id());
    }
    let fifth = create(&pool, &serving(), &request(owner)).await.unwrap();
    assert!(matches!(fifth, Created::Queued { .. }), "{fifth:?}");
    sqlx::query(
        "update export_checks set deadline = now() - interval '1 second' where state = 'queued'",
    )
    .execute(&pool)
    .await
    .unwrap();
    expire_queued(&pool).await.unwrap();
    let started = count(
        &pool,
        &format!(
            "select count(*) from export_checks where owner_id = '{owner}' and via = 'batch'
             and state = 'started' and deadline is null"
        ),
    )
    .await;
    assert_eq!(started, 100);
    // Each account's items take places in turn: the account's nth item ranks n after the first.
    let priorities: Vec<i32> = sqlx::query_scalar(
        "select j.priority from export_checks c join jobs j on j.id = c.job_id
         where c.via = 'batch' order by c.created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(priorities, (100..200).collect::<Vec<i32>>());
    let other = account(&pool).await;
    let mut item = request(other);
    item.via = Via::Batch;
    let first_of_other = create(&pool, &serving(), &item).await.unwrap().id();
    let p: i32 = sqlx::query_scalar(
        "select j.priority from export_checks c join jobs j on j.id = c.job_id where c.id = $1",
    )
    .bind(first_of_other)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(p, BATCH_PRIORITY);
}

#[tokio::test]
async fn places_go_to_accounts_in_turn() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let heavy = account(&pool).await;
    let light = account(&pool).await;
    let mut h = Vec::new();
    for _ in 0..3 {
        h.push(
            create(&pool, &serving(), &request(heavy))
                .await
                .unwrap()
                .id(),
        );
    }
    let l = create(&pool, &serving(), &request(light))
        .await
        .unwrap()
        .id();
    let mut item = request(heavy);
    item.via = Via::Batch;
    let b = create(&pool, &serving(), &item).await.unwrap().id();
    let mut order = Vec::new();
    while let Some(job) = claim_in(&pool, None, 0).await {
        order.push(check_of(&job));
    }
    // Each account's first lane check before any account's second, and every lane check before a
    // batch item.
    let mut firsts = order[..2].to_vec();
    firsts.sort();
    let mut want = vec![h[0], l];
    want.sort();
    assert_eq!(firsts, want);
    assert_eq!(order[2..], [h[1], h[2], b]);
}

#[tokio::test]
async fn a_check_counts_as_a_run_and_batch_items_never_take_the_room_held_for_checks() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let lane = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let mut item = request(owner);
    item.via = Via::Batch;
    let batch = create(&pool, &serving(), &item).await.unwrap().id();
    // No room before the first reading.
    assert!(claim_in(&pool, Some(0), 0).await.is_none());
    // One run of room, held for checks: the lane check takes it, the batch item may not.
    let job = claim_in(&pool, Some(1), 1).await.unwrap();
    assert_eq!(check_of(&job), lane);
    // The running check counts as a run: nothing more fits in one.
    assert!(claim_in(&pool, Some(1), 0).await.is_none());
    // Two runs, one held for checks: the batch item may take the other.
    assert!(claim_in(&pool, Some(2), 2).await.is_none());
    let job = claim_in(&pool, Some(2), 1).await.unwrap();
    assert_eq!(check_of(&job), batch);

    // Another worker's elastic claim must count both running exports, including the batch
    // item against batch work's share. The queued verification has its own free class.
    let verify = jobs::enqueue(&pool, jobs::NewJob::new("verify", json!({})))
        .await
        .unwrap();
    let classes = jobs::ElasticClasses::new(&std::collections::BTreeMap::from([
        ("S".into(), 1),
        ("M".into(), 6),
    ]))
    .unwrap();
    let kinds = ["verify".to_string()];
    let claim = |room, held| {
        jobs::claim_elastic_reserving(&pool, "other", &kinds, &classes, 60, Some(room), held)
    };
    assert!(claim(2, 0).await.unwrap().is_none(), "both runs are taken");
    assert!(
        claim(3, 2).await.unwrap().is_none(),
        "the free run is held for checks"
    );
    assert_eq!(claim(3, 1).await.unwrap().unwrap().job.id, verify);
}

#[tokio::test]
async fn a_check_is_private_whatever_it_asks_until_work_9() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let mut r = request(owner);
    r.visibility = Visibility::Public;
    let id = create(&pool, &serving(), &r).await.unwrap().id();
    let job = claim(&pool, "w").await.unwrap();
    let Begin::Run(check) = begin(&pool, claim_of(&job, "w"), id).await.unwrap() else {
        panic!("the check did not begin");
    };
    assert_eq!(check.request.visibility, Visibility::Private);
}

#[tokio::test]
async fn a_check_whose_wait_for_room_ran_out_ends_no_room_not_in_flight_cap() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let id = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    let job = claim(&pool, "w").await.unwrap();
    let c = claim_of(&job, "w");
    assert!(matches!(begin(&pool, c, id).await.unwrap(), Begin::Run(_)));
    // Within the limit: the job goes back, the check stays started and waits for room.
    let wait = wait_for_room(&pool, c, id, &[], "the quota allows no more pods", 5, 3600)
        .await
        .unwrap();
    assert!(
        matches!(wait, Some(jobs::RoomWait::Queued { .. })),
        "{wait:?}"
    );
    let s = status(&pool, owner, id).await.unwrap().unwrap();
    assert_eq!((s.state.as_str(), s.wait), ("started", Some(Wait::Room)));
    assert_eq!(end_lost(&pool).await.unwrap(), 0);
    // Past the limit: the job fails, and the check ends `no_room`.
    sqlx::query("update jobs set run_after = now() where id = $1")
        .bind(job.id)
        .execute(&pool)
        .await
        .unwrap();
    let job = claim(&pool, "w").await.unwrap();
    let c = claim_of(&job, "w");
    assert!(matches!(begin(&pool, c, id).await.unwrap(), Begin::Run(_)));
    let wait = wait_for_room(&pool, c, id, &[], "the quota allows no more pods", 5, 0)
        .await
        .unwrap();
    assert_eq!(wait, Some(jobs::RoomWait::Ended));
    assert_eq!(end_lost(&pool).await.unwrap(), 1);
    let s = status(&pool, owner, id).await.unwrap().unwrap();
    assert_eq!(s.outcome.as_deref(), Some("fault"));
    assert_eq!(s.code.as_deref(), Some("no_room"));
    assert!(s.next_step.unwrap().contains("later"));
}

/// Each count the intake and the queue make reads its partial index. Over an empty table any
/// partial index on the same state costs the planner the same, so the table first holds what a
/// busy service holds: the checks of 200 accounts, queued, in flight and ended, with statistics.
#[tokio::test]
async fn the_counts_of_the_cap_read_their_partial_indexes() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let first = create(&pool, &serving(), &request(owner))
        .await
        .unwrap()
        .id();
    sqlx::query(
        "with owners as (
            insert into identities (kind, display_name)
            select 'agent', 'checks ' || g from generate_series(1, 200) g
            returning id
         )
         insert into export_checks (owner_id, environment_id, request, export_sha256, via,
                                    kernel_time, visibility, state, path, deadline, job_id,
                                    outcome, ended_at)
         select o.id, t.environment_id, t.request, t.export_sha256, k.via, t.kernel_time,
                t.visibility, k.state,
                case when k.state = 'started' then k.path end,
                case when k.state = 'queued' then now() + interval '1 hour' end,
                case when k.state = 'started' then t.job_id end,
                case when k.state = 'ended' then 'fault' end,
                case when k.state = 'ended' then now() end
         from owners o
         cross join (select * from export_checks where id = $1) t
         cross join (values ('rest', 'queued', 'lane'), ('rest', 'started', 'lane'),
                            ('batch', 'started', 'batch'), ('rest', 'ended', 'lane'),
                            ('batch', 'ended', 'batch')) k (via, state, path)
         cross join generate_series(1, 3)",
    )
    .bind(first)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("analyze export_checks")
        .execute(&pool)
        .await
        .unwrap();
    let literal = format!("'{owner}'::uuid");
    for (sql, index) in [
        (IN_FLIGHT_SQL, "export_checks_in_flight"),
        (QUEUED_SQL, "export_checks_queued"),
        (BATCH_IN_FLIGHT_SQL, "export_checks_batch_started"),
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local enable_seqscan = off")
            .execute(&mut *tx)
            .await
            .unwrap();
        let text = sql.replace("$1", &literal).replace("$2", "1000");
        let plan: Vec<String> = sqlx::query_scalar(&format!("explain {text}"))
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        let plan = plan.join("\n");
        assert!(plan.contains(index), "{index} is not in the plan:\n{plan}");
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn the_limits_are_the_accounts_in_account_limits_or_its_plans() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let owner = account(&pool).await;
    let mut conn = pool.acquire().await.unwrap();
    // The `default` plan: a cap of 4 and no budget.
    assert_eq!(
        limits(&mut conn, owner).await.unwrap(),
        Limits {
            in_flight_cap: crate::export_check::DEFAULT_IN_FLIGHT_CAP,
            kernel_budget_secs: 0
        }
    );
    // A raise holds at once, with no cache between.
    set_limits(&pool, owner, Some(9), Some(7200)).await.unwrap();
    assert_eq!(
        limits(&mut conn, owner).await.unwrap(),
        Limits {
            in_flight_cap: 9,
            kernel_budget_secs: 7200
        }
    );
}

#[test]
fn each_accounts_later_checks_rank_after_every_accounts_first_and_stay_on_their_side_of_0() {
    assert_eq!(job_priority(Path::Lane, 0), LANE_PRIORITY);
    assert_eq!(job_priority(Path::Lane, 1), LANE_PRIORITY + 1);
    // A lane check stays below 0, so the room counts it as a check.
    assert_eq!(job_priority(Path::Lane, 500), -1);
    assert_eq!(job_priority(Path::Batch, 0), BATCH_PRIORITY);
    assert_eq!(job_priority(Path::Batch, 7), BATCH_PRIORITY + 7);
    assert_eq!(
        job_priority(Path::Batch, 5000),
        BATCH_PRIORITY + BATCH_RANKS - 1
    );
    assert_eq!(job_priority(Path::Batch, -3), BATCH_PRIORITY);
    assert_eq!(job_class(KernelTime::Check), "S");
    assert_eq!(job_class(KernelTime::Batch), "L");
}
