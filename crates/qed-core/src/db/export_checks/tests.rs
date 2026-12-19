//! The intake, the cap and its queue, the deadline, the budget's reservations and the lease
//! fences of checks of submitted exports, against Postgres (ADR 0056, Work 6).

use super::*;
use crate::db::testdb;
use crate::export_check::tests::sample_request;
use crate::export_check::{KERNEL_CPU_SECS, Stored};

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

fn request(owner: Uuid) -> Request {
    let mut r = sample_request();
    r.owner = owner;
    r.export = Stored {
        sha256: crate::sha256_hex(Uuid::new_v4().as_bytes()),
        bytes: 1200,
    };
    r
}

/// Claim the next check job as worker `worker` does.
async fn claim(pool: &PgPool, worker: &str) -> Option<jobs::Job> {
    jobs::claim(
        pool,
        worker,
        &[JOB_KIND.to_string()],
        &["S".to_string()],
        60,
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
async fn a_queued_check_ends_with_in_flight_cap_at_its_deadline() {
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
    // Not yet: nothing expires before the deadline.
    assert_eq!(expire_queued(&pool).await.unwrap(), 0);
    sqlx::query("update export_checks set deadline = now() - interval '1 second' where id = $1")
        .bind(queued)
        .execute(&pool)
        .await
        .unwrap();
    // A promotion never starts a check past its deadline.
    set_limits(&pool, owner, Some(2), None).await.unwrap();
    assert_eq!(promote_all(&pool).await.unwrap(), 0);
    assert_eq!(expire_queued(&pool).await.unwrap(), 1);
    let s = status(&pool, owner, queued).await.unwrap().unwrap();
    assert_eq!(s.state, "ended");
    assert_eq!(s.outcome.as_deref(), Some("in_flight_cap"));
    assert_eq!(s.code.as_deref(), Some("in_flight_cap"));
    // The cap it ended under is the account's cap at its deadline, raised to 2 meanwhile.
    assert!(s.reason.unwrap().contains("2 checks in flight"));
    assert!(s.next_step.unwrap().contains("batch"));
    assert_eq!(s.detail.unwrap()["in_flight_cap"], 2);
    assert!(s.run_id.is_none() && s.verification_id.is_none());
    assert_eq!(expire_queued(&pool).await.unwrap(), 0);
    // No job was ever made for it.
    let jobs = count(&pool, "select count(*) from jobs").await;
    assert_eq!(jobs, 1);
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
    assert!(!mark_counted(&pool, old, id).await.unwrap());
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
    assert!(mark_counted(&pool, c, id).await.unwrap());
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
