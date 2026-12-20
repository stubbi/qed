//! Database tests of `db::account_limits` and of migration 0457.

use super::*;
use crate::db::testdb;

const MIGRATION: &str = include_str!("../../../../migrations/0457_account_limits.sql");

async fn identity(pool: &PgPool, handle: &str) -> Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn account(id: Uuid) -> Target {
    Target::Account { id, handle: None }
}

fn change(values: &[(Limit, i64)]) -> Change {
    Change {
        values: values.to_vec(),
        ..Change::default()
    }
}

async fn changes(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from account_limit_changes")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Postgres holds every lock until the migration commits, so the one long step, the index build
/// on `candidates`, comes before the migration takes any other lock: no lock on
/// `verification_clients` or `identities` is held through it.
#[test]
fn the_index_build_comes_before_every_other_lock() {
    let sql: String = MIGRATION
        .lines()
        .map(|line| line.split("--").next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    let at = |text: &str| sql.find(text).unwrap_or_else(|| panic!("{text}"));
    let build = at("create index account_limits_native_drafts on candidates");
    assert!(at("set local lock_timeout") < build);
    for later in [
        "create table",
        "alter table",
        "insert into",
        "revoke",
        "comment on",
    ] {
        assert!(build < at(later), "{later} comes before the index build");
    }
}

#[test]
fn every_limit_has_a_name_with_its_unit_and_a_bound() {
    for limit in Limit::ALL {
        assert_eq!(Limit::from_name(limit.name()), Some(limit));
        assert_eq!(
            Limit::from_name(&limit.name().replace('_', "-")),
            Some(limit)
        );
        assert!(
            [
                "per_minute",
                "per_hour",
                "in_flight",
                "per_month",
                "per_day"
            ]
            .iter()
            .any(|u| limit.name().ends_with(u)),
            "{limit} names no unit"
        );
        assert!(
            (0..=limit.max()).contains(&limit.default_value()),
            "{limit}"
        );
        // The Rust bounds are the migration's.
        assert!(
            MIGRATION.contains(&format!("{} between 0 and {}", limit.name(), limit.max())),
            "{limit}: the migration's check is not 0 to {}",
            limit.max()
        );
    }
    assert_eq!(Limit::from_name("items_per_hour"), None);
}

/// No row: the `default` plan, whose values are the migration's and the fallback's. A row's
/// override wins over its plan; a limit it does not set is the plan's, and follows the plan.
#[tokio::test]
async fn effective_is_the_override_else_the_plan_and_no_row_is_the_default_plan() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let bob = identity(&pool, "qed:bob").await;
    let none = load(&pool, alice).await.unwrap();
    assert_eq!(none, Limits::defaults());
    assert_eq!(none.plan, DEFAULT_PLAN);
    assert!(Limit::ALL.iter().all(|l| !none.overridden(*l)));
    assert_eq!(none.get(Limit::ExportChecksInFlight), 4);
    assert_eq!(none.get(Limit::KernelSecondsPast30sPerMonth), 0);

    set(
        &pool,
        &account(alice),
        &Change {
            values: vec![(Limit::BatchItemsPerHour, 100_000)],
            plan: None,
            note: Some("verification run".into()),
        },
        "operator",
    )
    .await
    .unwrap();
    let raised = load(&pool, alice).await.unwrap();
    assert_eq!(raised.get(Limit::BatchItemsPerHour), 100_000);
    assert!(raised.overridden(Limit::BatchItemsPerHour));
    assert_eq!(raised.get(Limit::DraftsPerHour), 20);
    assert!(!raised.overridden(Limit::DraftsPerHour));

    // The plan changes for every account on it, except where an account has its own value.
    set(
        &pool,
        &Target::Plan(DEFAULT_PLAN.into()),
        &change(&[(Limit::DraftsPerHour, 25), (Limit::BatchItemsPerHour, 200)]),
        "operator",
    )
    .await
    .unwrap();
    let alice_now = load(&pool, alice).await.unwrap();
    assert_eq!(alice_now.get(Limit::DraftsPerHour), 25);
    assert_eq!(alice_now.get(Limit::BatchItemsPerHour), 100_000);
    let bob_now = load(&pool, bob).await.unwrap();
    assert_eq!(bob_now.get(Limit::DraftsPerHour), 25);
    assert_eq!(bob_now.get(Limit::BatchItemsPerHour), 200);

    // Reset clears the overrides and keeps the plan.
    let cleared = reset(&pool, alice, Some("run over"), "operator")
        .await
        .unwrap();
    assert!(
        cleared
            .lines()
            .iter()
            .any(|l| l.starts_with("batch_items_per_hour: 100000 -> none"))
    );
    let back = load(&pool, alice).await.unwrap();
    assert_eq!(back.get(Limit::BatchItemsPerHour), 200);
    assert!(Limit::ALL.iter().all(|l| !back.overridden(*l)));
    assert_eq!(
        note(&pool, alice).await.unwrap().as_deref(),
        Some("run over")
    );
}

/// Each change is kept with who made it, the row before and after, and the note.
#[tokio::test]
async fn each_change_is_kept_with_who_made_it_and_why() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let first = set(
        &pool,
        &account(alice),
        &Change {
            values: vec![(Limit::ApiRequestsPerMinute, 1200)],
            plan: None,
            note: Some("agent polls".into()),
        },
        "the owner",
    )
    .await
    .unwrap();
    assert_eq!(first.old, None);
    assert!(
        first
            .lines()
            .contains(&"api_requests_per_minute: none -> 1200".to_string()),
        "{:?}",
        first.lines()
    );
    let second = set(
        &pool,
        &account(alice),
        &change(&[(Limit::ApiRequestsPerMinute, 2400)]),
        "the owner",
    )
    .await
    .unwrap();
    assert_eq!(
        second.lines(),
        vec!["api_requests_per_minute: 1200 -> 2400".to_string()]
    );
    let rows: Vec<(String, Option<Value>, Value, Option<String>)> = sqlx::query_as(
        "select changed_by, old_values, new_values, note from account_limit_changes
         where account_id = $1 order by id",
    )
    .bind(alice)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "the owner");
    assert_eq!(rows[0].1, None);
    assert_eq!(rows[0].2["api_requests_per_minute"], 1200);
    assert_eq!(rows[0].3.as_deref(), Some("agent polls"));
    assert_eq!(rows[1].1.as_ref().unwrap()["api_requests_per_minute"], 1200);
    assert_eq!(rows[1].2["api_requests_per_minute"], 2400);
    // The note stays when a change gives none.
    assert_eq!(rows[1].2["note"], "agent polls");
    assert!(matches!(
        set(&pool, &account(alice), &change(&[]), " ").await,
        Err(Error::NoOperator)
    ));
}

/// A value outside a limit's bounds is refused before anything is written, by the command and by
/// the database.
#[tokio::test]
async fn out_of_bounds_values_are_refused() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    for (limit, value) in [
        (Limit::BatchItemsPerHour, -1),
        (Limit::BatchItemsPerHour, Limit::BatchItemsPerHour.max() + 1),
        (Limit::ExportChecksInFlight, 10_001),
        (Limit::UploadBytesPerDay, i64::MAX),
    ] {
        for target in [account(alice), Target::Plan(DEFAULT_PLAN.into())] {
            let error = set(&pool, &target, &change(&[(limit, value)]), "operator")
                .await
                .unwrap_err();
            assert!(
                matches!(error, Error::OutOfBounds(l, v) if l == limit && v == value),
                "{error}"
            );
            assert!(error.to_string().contains(&limit.max().to_string()));
        }
    }
    let rows: i64 = sqlx::query_scalar("select count(*) from account_limits")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((rows, changes(&pool).await), (0, 0));
    assert_eq!(load(&pool, alice).await.unwrap(), Limits::defaults());
    for sql in [
        "update limit_plans set batch_items_per_hour = 100000001",
        "update limit_plans set api_requests_per_minute = -1",
        "insert into account_limits (account_id, export_checks_in_flight)
         select id, 10001 from identities",
        "insert into limit_plans (name, api_requests_per_minute, mcp_requests_per_minute,
             drafts_per_hour, batch_items_per_hour, batch_bytes_per_hour, batch_items_in_flight,
             check_requests_per_minute, export_checks_in_flight,
             kernel_seconds_past_30s_per_month, upload_bytes_per_day)
         values ('Pro', 1, 1, 1, 1, 1, 1, 1, 1, 0, 1)",
    ] {
        let error = sqlx::query(sql).execute(&pool).await.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514"),
            "{sql}"
        );
    }
    // The largest values are taken: a client can be raised well past 100,000 items an hour.
    set(
        &pool,
        &account(alice),
        &change(&Limit::ALL.iter().map(|l| (*l, l.max())).collect::<Vec<_>>()),
        "operator",
    )
    .await
    .unwrap();
    let most = load(&pool, alice).await.unwrap();
    assert!(Limit::ALL.iter().all(|l| most.get(*l) == l.max()));
}

/// A raised limit holds within the cache's time, and not before: a check on a hot path reads no
/// row.
#[tokio::test]
async fn a_raised_limit_takes_effect_within_the_cache_time() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let ttl = Duration::from_millis(400);
    let cache = Cache::new(ttl);
    let read_at = Instant::now();
    let before = cache.get(&pool, alice).await.unwrap();
    assert_eq!(before.get(Limit::ApiRequestsPerMinute), 600);
    set(
        &pool,
        &account(alice),
        &change(&[(Limit::ApiRequestsPerMinute, 6000)]),
        "operator",
    )
    .await
    .unwrap();
    let cached = cache.get(&pool, alice).await.unwrap();
    // On a slow machine the first read may have expired already; then there is nothing to see.
    if read_at.elapsed() < ttl / 2 {
        assert_eq!(
            cached.get(Limit::ApiRequestsPerMinute),
            600,
            "read again too soon"
        );
    }
    tokio::time::sleep(ttl).await;
    let after = cache.get(&pool, alice).await.unwrap();
    assert_eq!(after.get(Limit::ApiRequestsPerMinute), 6000);
    assert!(after.overridden(Limit::ApiRequestsPerMinute));
    // The process-wide cache keeps 30 s.
    assert_eq!(CACHE_TTL, Duration::from_secs(30));
    let shared = effective(&pool, alice).await.unwrap();
    assert_eq!(shared.get(Limit::ApiRequestsPerMinute), 6000);
}

/// When the database does not answer, an account keeps the limits last read for it, however old,
/// so that a limit lowered to 0 stays 0; an account never read gets the `default` plan.
#[tokio::test]
async fn a_failed_read_keeps_the_last_known_limits() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let bob = identity(&pool, "qed:bob").await;
    set(
        &pool,
        &account(alice),
        &change(&[(Limit::ApiRequestsPerMinute, 0)]),
        "operator",
    )
    .await
    .unwrap();
    let cache = Cache::new(Duration::from_millis(1));
    assert_eq!(
        cache
            .get_or_last(&pool, alice)
            .await
            .get(Limit::ApiRequestsPerMinute),
        0
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
    let closed = PgPool::connect_lazy_with((*pool.connect_options()).clone());
    closed.close().await;
    assert!(cache.get(&closed, alice).await.is_err());
    assert_eq!(
        cache
            .get_or_last(&closed, alice)
            .await
            .get(Limit::ApiRequestsPerMinute),
        0
    );
    assert_eq!(cache.get_or_last(&closed, bob).await, Limits::defaults());
}

/// An account is raised for a limit when its value is above its plan's: an override at or below
/// the plan is not, and raising the plan raises no account.
#[tokio::test]
async fn raised_is_above_the_plan() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let bob = identity(&pool, "qed:bob").await;
    let api = Limit::ApiRequestsPerMinute;
    assert!(!Limits::defaults().raised(api));
    set(&pool, &account(alice), &change(&[(api, 1200)]), "operator")
        .await
        .unwrap();
    set(&pool, &account(bob), &change(&[(api, 600)]), "operator")
        .await
        .unwrap();
    let a = load(&pool, alice).await.unwrap();
    assert!(a.raised(api) && a.plan_value(api) == 600);
    assert!(!load(&pool, bob).await.unwrap().raised(api));
    set(
        &pool,
        &Target::Plan(DEFAULT_PLAN.into()),
        &change(&[(api, 1500)]),
        "operator",
    )
    .await
    .unwrap();
    let (a, b) = (
        load(&pool, alice).await.unwrap(),
        load(&pool, bob).await.unwrap(),
    );
    assert_eq!((a.plan_value(api), b.plan_value(api)), (1500, 1500));
    assert!(!a.raised(api) && !b.raised(api));
    let other = load(&pool, identity(&pool, "qed:carol").await)
        .await
        .unwrap();
    assert!(!other.raised(api) && other.get(api) == 1500);
}

/// An account is named by its id, its full handle, or a QED account's handle; a plan by
/// `plan:NAME`.
#[tokio::test]
async fn accounts_and_plans_are_found_by_id_or_handle() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let gh = identity(&pool, "github:Left-To-Solve").await;
    for text in ["alice", "@alice", "qed:alice", "Alice", &alice.to_string()] {
        assert_eq!(
            resolve(&pool, text).await.unwrap(),
            Target::Account {
                id: alice,
                handle: Some("qed:alice".into())
            },
            "{text}"
        );
    }
    let Target::Account { id, .. } = resolve(&pool, "github:left-to-solve").await.unwrap() else {
        panic!("an account");
    };
    assert_eq!(id, gh);
    // Handles are unique only as written: two that differ only in case need the exact one.
    let upper = identity(&pool, "github:Twin").await;
    let lower = identity(&pool, "github:twin").await;
    for (text, id) in [("github:Twin", upper), ("github:twin", lower)] {
        assert!(
            matches!(resolve(&pool, text).await, Ok(Target::Account { id: found, .. }) if found == id),
            "{text}"
        );
    }
    assert!(matches!(
        resolve(&pool, "github:TWIN").await,
        Err(Error::Ambiguous(_))
    ));
    assert_eq!(
        resolve(&pool, "plan:default").await.unwrap(),
        Target::Plan("default".into())
    );
    assert!(matches!(
        resolve(&pool, "plan:pro").await,
        Err(Error::NoPlan(p)) if p == "pro"
    ));
    assert!(matches!(
        resolve(&pool, "nobody").await,
        Err(Error::NoAccount(_))
    ));
    assert!(matches!(
        resolve(&pool, &Uuid::new_v4().to_string()).await,
        Err(Error::NoAccount(_))
    ));
    assert!(matches!(
        set(
            &pool,
            &account(alice),
            &Change {
                plan: Some("pro".into()),
                ..Change::default()
            },
            "operator"
        )
        .await,
        Err(Error::NoPlan(_))
    ));
    assert!(matches!(
        set(
            &pool,
            &Target::Plan(DEFAULT_PLAN.into()),
            &Change {
                note: Some("x".into()),
                ..Change::default()
            },
            "operator"
        )
        .await,
        Err(Error::PlanField)
    ));
}

/// Migration 0457 on a database with verification clients: each client keeps its three limits,
/// now as its account's overrides, and the change is kept. Then a client can be raised past the
/// old cap of 10,000 items an hour.
#[tokio::test]
async fn existing_verification_clients_keep_their_limits() {
    let Some(pool) = testdb::pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // The schema as it was before 0457.
    sqlx::raw_sql(
        "drop index account_limits_native_drafts;
         drop table account_limit_changes, account_limits, limit_plans;
         alter table verification_clients
             drop constraint verification_clients_items_per_hour_check,
             drop constraint verification_clients_in_flight_check,
             drop constraint verification_clients_bytes_per_hour_check,
             add constraint verification_clients_items_per_hour_check
                 check (items_per_hour between 1 and 10000),
             add constraint verification_clients_in_flight_check
                 check (in_flight between 1 and 10000),
             add constraint verification_clients_bytes_per_hour_check
                 check (bytes_per_hour between 1 and 1073741824);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let bench = identity(&pool, "qed:bench").await;
    let pilot = identity(&pool, "github:pilot").await;
    let other = identity(&pool, "qed:other").await;
    for (owner, items, in_flight, bytes, enabled) in [
        (bench, 10_000, 64, 1_073_741_824_i64, true),
        (pilot, 2, 1, 100_000, false),
    ] {
        sqlx::query(
            "insert into verification_clients
                 (owner_id, environments, items_per_hour, in_flight, bytes_per_hour, enabled)
             values ($1, array['test'], $2, $3, $4, $5)",
        )
        .bind(owner)
        .bind(items)
        .bind(in_flight)
        .bind(bytes)
        .bind(enabled)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    for (owner, items, in_flight, bytes) in
        [(bench, 10_000, 64, 1_073_741_824), (pilot, 2, 1, 100_000)]
    {
        let limits = load(&pool, owner).await.unwrap();
        assert_eq!(limits.get(Limit::BatchItemsPerHour), items);
        assert_eq!(limits.get(Limit::BatchItemsInFlight), in_flight);
        assert_eq!(limits.get(Limit::BatchBytesPerHour), bytes);
        for limit in [
            Limit::BatchItemsPerHour,
            Limit::BatchItemsInFlight,
            Limit::BatchBytesPerHour,
        ] {
            assert!(limits.overridden(limit), "{limit}");
        }
        // Everything else is the plan's.
        assert_eq!(limits.get(Limit::ApiRequestsPerMinute), 600);
        assert!(!limits.overridden(Limit::ApiRequestsPerMinute));
        let by: String = sqlx::query_scalar(
            "select changed_by from account_limit_changes where account_id = $1",
        )
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(by, "migration 0457");
    }
    assert_eq!(load(&pool, other).await.unwrap(), Limits::defaults());
    // The grant itself did not change.
    let enabled: Vec<bool> =
        sqlx::query_scalar("select enabled from verification_clients order by enabled")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(enabled, [false, true]);
    // Past the old cap, in the account's limits, and copied into the grant's columns for a
    // replica on older code: on a change to the account, a reset, or a change to its plan.
    let columns = |owner: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (i32, i32, i64)>(
                "select items_per_hour, in_flight, bytes_per_hour from verification_clients
                 where owner_id = $1",
            )
            .bind(owner)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    set(
        &pool,
        &account(bench),
        &change(&[(Limit::BatchItemsPerHour, 100_000)]),
        "operator",
    )
    .await
    .unwrap();
    assert_eq!(columns(bench).await, (100_000, 64, 1_073_741_824));
    reset(&pool, pilot, None, "operator").await.unwrap();
    assert_eq!(columns(pilot).await, (100, 10, 104_857_600));
    set(
        &pool,
        &Target::Plan(DEFAULT_PLAN.into()),
        &change(&[(Limit::BatchItemsPerHour, 0)]),
        "operator",
    )
    .await
    .unwrap();
    assert_eq!(columns(pilot).await, (0, 10, 104_857_600));
    assert_eq!(columns(bench).await, (100_000, 64, 1_073_741_824));
}
