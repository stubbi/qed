//! `PgReviewStore` against a real Postgres with every migration applied, and the check that a
//! review leaves every verdict as it was. Needs `DATABASE_URL`; without it the tests print a note
//! and pass.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::TimeDelta;
use qed_review::budget::month_of;
use qed_review::{
    BudgetDecision, Faithful, FakeAnswer, FakeProvider, Next, PROMPT_VERSION, PgReviewStore, Price,
    PriceTable, RequestState, ReviewProvider, ReviewService, ReviewStore, ServiceConfig, Settle,
};
use sqlx::{PgPool, Row};
use support::*;
use uuid::Uuid;

const OWNED: &[&str] = &[
    "review_requests",
    "reviews",
    "review_agreements",
    "review_budget_months",
];

fn service(
    store: Arc<PgReviewStore>,
    budget_micro_usd: u64,
) -> (ReviewService, Arc<FakeProvider>, Arc<FakeProvider>) {
    let alpha = Arc::new(FakeProvider::new("alpha", "alpha-large", 1_000, 200));
    let beta = Arc::new(FakeProvider::new("beta", "beta-medium", 2_000, 100));
    let mut prices = PriceTable::default();
    prices.insert("alpha", "alpha-large", Price::parse("4:20").unwrap());
    prices.insert("beta", "beta-medium", Price::parse("1:10").unwrap());
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![alpha.clone(), beta.clone()];
    let config = ServiceConfig {
        monthly_budget_micro_usd: budget_micro_usd,
        ..ServiceConfig::default()
    };
    (
        ReviewService::new(store, providers, prices, config).unwrap(),
        alpha,
        beta,
    )
}

#[tokio::test]
async fn requests_budget_and_finish() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = PgReviewStore::new(pool.clone());
    let a = store
        .enqueue(&subject(), "alpha", "m", PROMPT_VERSION, now())
        .await
        .unwrap();
    let b = store
        .enqueue(&subject(), "beta", "n", PROMPT_VERSION, now())
        .await
        .unwrap();
    assert_eq!(
        store
            .enqueue(&subject(), "alpha", "m", PROMPT_VERSION, now())
            .await
            .unwrap(),
        a
    );
    assert_eq!((a.state, a.attempts), (RequestState::Queued, 0));

    let lease = now() + TimeDelta::minutes(30);
    assert_eq!(store.claim_due(now(), 10, lease).await.unwrap().len(), 2);
    assert!(
        store.claim_due(now(), 10, lease).await.unwrap().is_empty(),
        "leased"
    );

    // Two reservations race for a budget that holds one.
    let month = month_of(now());
    let (ra, rb) = tokio::join!(
        store.reserve_budget(
            a.id,
            month,
            600,
            1_000,
            now() + TimeDelta::minutes(30),
            now()
        ),
        store.reserve_budget(
            b.id,
            month,
            600,
            1_000,
            now() + TimeDelta::minutes(30),
            now()
        )
    );
    let decisions = [ra.unwrap(), rb.unwrap()];
    assert_eq!(
        decisions
            .iter()
            .filter(|d| **d == BudgetDecision::Reserved)
            .count(),
        1
    );
    let m = store.budget_month(month).await.unwrap().unwrap();
    assert_eq!(
        (m.reserved_micro_usd, m.spent_micro_usd, m.budget_micro_usd),
        (600, 0, 1_000)
    );

    let (running, waiting) = if decisions[0] == BudgetDecision::Reserved {
        (a, b)
    } else {
        (b, a)
    };
    let row = store.request(running.id).await.unwrap().unwrap();
    assert_eq!(
        (row.state, row.reserved_micro_usd, row.reserved_month),
        (RequestState::Running, 600, Some(month))
    );
    store
        .wait_for_budget(
            waiting.id,
            "budget_exhausted: test",
            now() + TimeDelta::days(29),
            now(),
        )
        .await
        .unwrap();
    let w = store.request(waiting.id).await.unwrap().unwrap();
    assert_eq!(
        (w.state, w.reason.as_deref()),
        (RequestState::WaitingBudget, Some("budget_exhausted: test"))
    );

    store
        .finish(
            running.id,
            None,
            Some(Settle {
                month,
                reserved: 600,
                actual: 0,
            }),
            &Next::Failed {
                reason: "provider_bad_request: x".into(),
            },
            now(),
        )
        .await
        .unwrap();
    let f = store.request(running.id).await.unwrap().unwrap();
    assert_eq!(
        (f.state, f.attempts, f.reserved_micro_usd),
        (RequestState::Failed, 1, 0)
    );
    assert_eq!(
        store
            .budget_month(month)
            .await
            .unwrap()
            .unwrap()
            .reserved_micro_usd,
        0
    );

    let again = store
        .enqueue(&subject(), &f.provider, &f.model, PROMPT_VERSION, now())
        .await
        .unwrap();
    assert_eq!(
        (again.id, again.state, again.attempts),
        (f.id, RequestState::Queued, 0)
    );
    drop_schema(pool, &schema).await;
}

#[tokio::test]
async fn an_expired_lease_counts_its_reservation_as_spent() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = PgReviewStore::new(pool.clone());
    let a = store
        .enqueue(&subject(), "alpha", "m", PROMPT_VERSION, now())
        .await
        .unwrap();
    store
        .claim_due(now(), 1, now() + TimeDelta::minutes(30))
        .await
        .unwrap();
    let month = month_of(now());
    store
        .reserve_budget(
            a.id,
            month,
            700,
            10_000,
            now() + TimeDelta::minutes(30),
            now(),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .recover_expired(now() + TimeDelta::minutes(29))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .recover_expired(now() + TimeDelta::minutes(31))
            .await
            .unwrap(),
        1
    );
    let m = store.budget_month(month).await.unwrap().unwrap();
    assert_eq!((m.reserved_micro_usd, m.spent_micro_usd), (0, 700));
    let r = store.request(a.id).await.unwrap().unwrap();
    assert_eq!((r.state, r.attempts), (RequestState::Queued, 1));
    assert!(r.reason.unwrap().starts_with("lease_expired"));
    drop_schema(pool, &schema).await;
}

#[tokio::test]
async fn the_service_on_postgres_stores_reviews_and_agreement() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = Arc::new(PgReviewStore::new(pool.clone()));
    let (service, alpha, beta) = service(store.clone(), 10_000_000);
    service.request(&subject(), now()).await.unwrap();
    alpha.push(FakeAnswer::Text(YES.into()));
    beta.push(FakeAnswer::Text(NO.into()));
    let report = service
        .run_due(&Source::with(subject(), inputs()), now())
        .await
        .unwrap();
    assert_eq!(report.reviewed.len(), 2);
    let reviews = store.reviews_for(&subject(), PROMPT_VERSION).await.unwrap();
    assert_eq!(reviews.len(), 2);
    let alpha_review = reviews.iter().find(|r| r.provider == "alpha").unwrap();
    assert_eq!(alpha_review.output.as_ref().unwrap()["faithful"], "yes");
    assert!(reviews[0].completed_at <= reviews[1].completed_at);
    let agreements = store.agreements_for(&subject()).await.unwrap();
    assert_eq!(agreements, report.agreements);
    assert_eq!(
        (
            agreements[0].faithful_a,
            agreements[0].faithful_b,
            agreements[0].agree
        ),
        (Faithful::Yes, Faithful::No, false)
    );
    assert!(
        !store.insert_agreement(&agreements[0]).await.unwrap(),
        "stored once"
    );
    let spent: i64 = sqlx::query_scalar("select spent_micro_usd from review_budget_months")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(spent, 11_000);
    drop_schema(pool, &schema).await;
}

/// A fingerprint of every table that is not a review table.
async fn snapshot(pool: &PgPool) -> BTreeMap<String, String> {
    let tables: Vec<String> = sqlx::query_scalar(
        "select table_name::text from information_schema.tables \
         where table_schema = current_schema() and table_type = 'BASE TABLE'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = BTreeMap::new();
    for t in tables.into_iter().filter(|t| !OWNED.contains(&t.as_str())) {
        let fingerprint: Option<String> = sqlx::query_scalar(&format!(
            "select md5(string_agg(x::text, '|' order by x::text)) from {t} x"
        ))
        .fetch_one(pool)
        .await
        .unwrap();
        out.insert(t, fingerprint.unwrap_or_default());
    }
    out
}

#[tokio::test]
async fn a_review_never_changes_a_verdict_or_a_verified_count() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let project = Uuid::new_v4();
    sqlx::query("insert into sources (id, name, kind) values ('test', 'Test', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into projects (id, slug, source_id, name) values ($1, 'test', 'test', 'Test')",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256) \
         values ('test', now(), now(), 'pass', '{}', 'a1')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into theorems (id, project_id, name, slug, status, first_verified_at, last_verified_at) \
         values ($1, $2, 'Foo.main', 'test/Foo.main', 'verified', now(), now())",
    )
    .bind(subject().theorem_id)
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    let before = snapshot(&pool).await;
    let verified = "select count(*) from theorems where status = 'verified'";
    let count_before: i64 = sqlx::query_scalar(verified).fetch_one(&pool).await.unwrap();

    // Both models say the statement is not faithful; one call goes off schema first.
    let store = Arc::new(PgReviewStore::new(pool.clone()));
    let (service, alpha, beta) = service(store.clone(), 10_000_000);
    service.request(&subject(), now()).await.unwrap();
    alpha.push(FakeAnswer::Text("{}".into()));
    beta.push(FakeAnswer::Text(NO.into()));
    alpha.push(FakeAnswer::Text(NO.into()));
    let source = Source::with(subject(), inputs());
    service.run_due(&source, now()).await.unwrap();
    let report = service
        .run_due(&source, now() + TimeDelta::hours(1))
        .await
        .unwrap();
    assert!(report.agreements[0].agree);
    let rows: i64 = sqlx::query_scalar("select count(*) from reviews")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 3);

    assert_eq!(
        snapshot(&pool).await,
        before,
        "a table outside the review tables changed"
    );
    let count_after: i64 = sqlx::query_scalar(verified).fetch_one(&pool).await.unwrap();
    assert_eq!(count_after, count_before);
    let status: String = sqlx::query_scalar("select status from theorems where id = $1")
        .bind(subject().theorem_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "verified");

    // In the live schema: foreign keys only between review tables, and no trigger on them.
    let links = sqlx::query(
        "select conrelid::regclass::text as from_table, confrelid::regclass::text as to_table \
         from pg_constraint where contype = 'f' \
           and (conrelid::regclass::text = any($1) or confrelid::regclass::text = any($1))",
    )
    .bind(OWNED.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!links.is_empty());
    for link in links {
        let from: String = link.get("from_table");
        let to: String = link.get("to_table");
        assert!(
            OWNED.contains(&from.as_str()) && OWNED.contains(&to.as_str()),
            "{from} -> {to}"
        );
    }
    let triggers: i64 = sqlx::query_scalar(
        "select count(*) from pg_trigger \
         where not tgisinternal and tgrelid::regclass::text = any($1)",
    )
    .bind(OWNED.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(triggers, 0);
    drop_schema(pool, &schema).await;
}

#[tokio::test]
async fn the_tables_check_their_own_invariants() {
    let Some((pool, schema)) = database().await else {
        return;
    };
    let store = PgReviewStore::new(pool.clone());
    let r = store
        .enqueue(&subject(), "alpha", "m", PROMPT_VERSION, now())
        .await
        .unwrap();
    let valid_without_answer = sqlx::query(
        "insert into reviews (id, request_id, theorem_id, statement_sha256, provider, model, model_version, \
           prompt_version, prompt_sha256, inputs_sha256, outcome, raw_output, input_tokens, output_tokens, \
           cost_micro_usd, started_at, completed_at) \
         values (gen_random_uuid(), $1, gen_random_uuid(), 'x', 'alpha', 'm', 'm1', 'p', 'h', 'i', 'valid', '', 0, 0, 0, now(), now())",
    )
    .bind(r.id)
    .execute(&pool)
    .await;
    assert!(
        valid_without_answer.is_err(),
        "a valid review needs its answer"
    );
    let bad_provider = store
        .enqueue(&subject(), "Alpha Labs", "m", PROMPT_VERSION, now())
        .await;
    assert!(bad_provider.is_err());
    let mid_month = sqlx::query(
        "insert into review_budget_months (month, budget_micro_usd, updated_at) values ('2026-12-02', 1, now())",
    )
    .execute(&pool)
    .await;
    assert!(mid_month.is_err());
    drop_schema(pool, &schema).await;
}
