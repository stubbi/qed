//! Requests, runs, the budget guard and agreement, with fake providers and the memory store.

mod support;

use std::sync::Arc;
use std::time::Duration;

use chrono::{NaiveDate, TimeDelta, TimeZone, Utc};
use qed_review::budget::month_of;
use qed_review::{
    Faithful, FakeAnswer, FakeProvider, MemoryReviewStore, Outcome, PROMPT, PROMPT_VERSION, Price,
    PriceTable, RequestState, ReviewError, ReviewProvider, ReviewService, ReviewStore,
    ServiceConfig, prompt_sha256,
};
use support::*;

struct Setup {
    store: Arc<MemoryReviewStore>,
    alpha: Arc<FakeProvider>,
    beta: Arc<FakeProvider>,
    service: ReviewService,
}

fn setup(config: ServiceConfig) -> Setup {
    let store = Arc::new(MemoryReviewStore::new());
    let alpha = Arc::new(FakeProvider::new("alpha", "alpha-large", 1_000, 200));
    let beta = Arc::new(FakeProvider::new("beta", "beta-medium", 2_000, 100));
    let mut prices = PriceTable::default();
    prices.insert("alpha", "alpha-large", Price::parse("4:20").unwrap());
    prices.insert("beta", "beta-medium", Price::parse("1:10").unwrap());
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![alpha.clone(), beta.clone()];
    let service = ReviewService::new(store.clone(), providers, prices, config).unwrap();
    Setup {
        store,
        alpha,
        beta,
        service,
    }
}

fn budget(usd: u64) -> ServiceConfig {
    ServiceConfig {
        monthly_budget_micro_usd: usd * 1_000_000,
        ..ServiceConfig::default()
    }
}

#[tokio::test]
async fn two_providers_review_and_their_agreement_is_stored() {
    let s = setup(budget(10));
    let source = Source::with(subject(), inputs());
    let rows = s.service.request(&subject(), now()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        s.service.request(&subject(), now()).await.unwrap(),
        rows,
        "idempotent"
    );

    s.alpha.push(FakeAnswer::Text(NO.into()));
    s.beta.push(FakeAnswer::Text(NO.into()));
    let report = s.service.run_due(&source, now()).await.unwrap();
    assert_eq!(report.claimed, 2);
    assert_eq!(report.reviewed.len(), 2);
    assert!(report.reviewed.iter().all(|(_, f)| *f == Faithful::No));
    assert_eq!(report.agreements.len(), 1);
    let a = &report.agreements[0];
    assert_eq!(
        (a.provider_a.as_str(), a.provider_b.as_str(), a.agree),
        ("alpha", "beta", true)
    );

    // alpha: 1,000 × $4 + 200 × $20 per million = 8,000 µ$; beta: 2,000 × $1 + 100 × $10 = 3,000 µ$.
    assert_eq!(report.spent_micro_usd, 11_000);
    let month = s
        .store
        .budget_month(month_of(now()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (month.spent_micro_usd, month.reserved_micro_usd),
        (11_000, 0)
    );

    let reviews = s.store.reviews();
    let alpha = reviews.iter().find(|r| r.provider == "alpha").unwrap();
    assert_eq!(alpha.model, "alpha-large");
    assert_eq!(alpha.model_version, "alpha-large-fake-1");
    assert_eq!(alpha.prompt_version, PROMPT_VERSION);
    assert_eq!(alpha.prompt_sha256, prompt_sha256());
    assert_eq!(alpha.inputs_sha256, inputs().sha256());
    assert_eq!(alpha.outcome, Outcome::Valid);
    assert_eq!(
        alpha.output.as_ref().unwrap()["issues"][0]["kind"],
        "extra_hypothesis"
    );
    assert_eq!(
        (
            alpha.input_tokens,
            alpha.output_tokens,
            alpha.cost_micro_usd
        ),
        (1_000, 200, 8_000)
    );
    assert!(alpha.response_id.is_some());
    for request in s.store.requests() {
        assert_eq!(request.state, RequestState::Done);
        assert!(request.review_id.is_some());
    }

    let seen = s.alpha.seen();
    assert_eq!(seen[0].system, PROMPT);
    assert_eq!(seen[0].user, inputs().render());
    assert_eq!(seen[0].max_output_tokens, 8_000);

    let again = s
        .service
        .run_due(&source, now() + TimeDelta::hours(1))
        .await
        .unwrap();
    assert_eq!(again.claimed, 0, "done requests do not run again");
}

#[tokio::test]
async fn disagreement_is_recorded_as_such() {
    let s = setup(budget(10));
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    s.alpha.push(FakeAnswer::Text(YES.into()));
    s.beta.push(FakeAnswer::Text(NO.into()));
    let report = s.service.run_due(&source, now()).await.unwrap();
    let a = &report.agreements[0];
    assert_eq!(
        (a.faithful_a, a.faithful_b, a.agree),
        (Faithful::Yes, Faithful::No, false)
    );
    assert_eq!(
        s.store.agreements_for(&subject()).await.unwrap(),
        report.agreements
    );
}

#[tokio::test]
async fn an_off_schema_answer_is_kept_for_audit_and_retried() {
    let s = setup(budget(10));
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    let invented = NO.replace("For every natural number n", "for all integers");
    s.alpha.push(FakeAnswer::Text(invented));
    s.beta.push(FakeAnswer::Refuse);
    let first = s.service.run_due(&source, now()).await.unwrap();
    assert!(first.reviewed.is_empty() && first.agreements.is_empty());
    let codes: Vec<&str> = first.retrying.iter().map(|(_, e)| e.code).collect();
    assert_eq!(codes, ["off_schema", "model_refused"]);
    let outcomes: Vec<Outcome> = s.store.reviews().iter().map(|r| r.outcome).collect();
    assert_eq!(outcomes, [Outcome::OffSchema, Outcome::Refused]);
    assert!(
        s.store.reviews()[0]
            .error
            .as_deref()
            .unwrap()
            .contains("not in the prose block")
    );
    assert!(
        s.store
            .reviews()
            .iter()
            .all(|r| r.faithful.is_none() && r.output.is_none())
    );
    assert_eq!(
        first.spent_micro_usd, 11_000,
        "invalid answers are billed too"
    );

    s.alpha.push(FakeAnswer::Text(NO.into()));
    s.beta.push(FakeAnswer::Truncate);
    let second = s
        .service
        .run_due(&source, now() + TimeDelta::minutes(5))
        .await
        .unwrap();
    assert_eq!(second.reviewed.len(), 1);
    assert_eq!(second.retrying[0].1.code, "model_truncated");
    assert!(
        second.agreements.is_empty(),
        "one valid review is not an agreement"
    );

    s.beta.push(FakeAnswer::Text(YES.into()));
    let third = s
        .service
        .run_due(&source, now() + TimeDelta::minutes(15))
        .await
        .unwrap();
    assert_eq!(third.reviewed.len(), 1);
    assert_eq!(third.agreements.len(), 1);
    let beta = s
        .store
        .requests()
        .into_iter()
        .find(|r| r.provider == "beta")
        .unwrap();
    assert_eq!((beta.state, beta.attempts), (RequestState::Done, 3));
}

/// The most a review can cost before it is sent: one token per byte of input and the full output
/// allowance.
fn worst_case(price: &str) -> u64 {
    let input = PROMPT.len() + inputs().render().len() + 256;
    Price::parse(price).unwrap().cost(input as u64, 8_000)
}

#[tokio::test]
async fn the_budget_guard_refuses_and_records_why_it_waits() {
    let alpha_worst = worst_case("4:20");
    let beta_worst = worst_case("1:10");
    assert!(
        beta_worst < 100_000 && alpha_worst > 100_000,
        "{beta_worst} {alpha_worst}"
    );
    let s = setup(ServiceConfig {
        monthly_budget_micro_usd: 100_000,
        ..ServiceConfig::default()
    });
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    s.beta.push(FakeAnswer::Text(NO.into()));
    let report = s.service.run_due(&source, now()).await.unwrap();
    assert_eq!(report.reviewed.len(), 1, "beta fits");
    assert_eq!(report.waiting_budget.len(), 1, "alpha does not");
    assert!(s.alpha.seen().is_empty(), "no call over the budget");

    let waiting = s
        .store
        .requests()
        .into_iter()
        .find(|r| r.provider == "alpha")
        .unwrap();
    assert_eq!(
        (waiting.state, waiting.attempts),
        (RequestState::WaitingBudget, 0)
    );
    assert_eq!(
        waiting.next_attempt_at,
        Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
    );
    assert_eq!(
        waiting.reason.unwrap(),
        format!(
            "budget_exhausted: the review budget for December 2026 is $0.1; $0 is spent and $0 is held by running reviews; this review needs up to {}. It waits until 1 January 2027.",
            qed_review::budget::usd(alpha_worst)
        )
    );
    let later = s
        .service
        .run_due(&source, now() + TimeDelta::days(1))
        .await
        .unwrap();
    assert_eq!(later.claimed, 0, "it waits for the next month");

    // The owner raises the budget; the waiting review runs on the first of the month.
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![s.alpha.clone(), s.beta.clone()];
    let mut prices = PriceTable::default();
    prices.insert("alpha", "alpha-large", Price::parse("4:20").unwrap());
    prices.insert("beta", "beta-medium", Price::parse("1:10").unwrap());
    let raised = ReviewService::new(s.store.clone(), providers, prices, budget(1)).unwrap();
    s.alpha.push(FakeAnswer::Text(NO.into()));
    let january = Utc.with_ymd_and_hms(2027, 1, 1, 0, 5, 0).unwrap();
    let report = raised.run_due(&source, january).await.unwrap();
    assert_eq!(report.reviewed.len(), 1);
    let jan = s
        .store
        .budget_month(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (jan.spent_micro_usd, jan.budget_micro_usd),
        (8_000, 1_000_000)
    );
    let dec = s
        .store
        .budget_month(month_of(now()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dec.spent_micro_usd, 3_000);
}

#[tokio::test]
async fn a_zero_budget_runs_nothing() {
    let s = setup(ServiceConfig::default());
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    let report = s.service.run_due(&source, now()).await.unwrap();
    assert_eq!(report.waiting_budget.len(), 2);
    assert!(s.alpha.seen().is_empty() && s.beta.seen().is_empty());
}

#[tokio::test]
async fn errors_settle_the_budget_by_whether_the_call_was_billed() {
    let s = setup(budget(10));
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    s.alpha.push(FakeAnswer::Fail(ReviewError::Unavailable {
        provider: "alpha".into(),
        reason: "the request timed out".into(),
        billed: true,
    }));
    s.beta.push(FakeAnswer::Fail(ReviewError::RateLimited {
        provider: "beta".into(),
        status: 429,
        retry_after: Some(Duration::from_secs(3_600)),
    }));
    let report = s.service.run_due(&source, now()).await.unwrap();
    assert_eq!(report.retrying.len(), 2);
    let month = s
        .store
        .budget_month(month_of(now()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(month.reserved_micro_usd, 0);
    assert!(
        month.spent_micro_usd > 100_000,
        "a timeout counts its whole reservation"
    );
    assert_eq!(
        month.spent_micro_usd,
        i64::try_from(report.spent_micro_usd).unwrap()
    );
    let beta = s
        .store
        .requests()
        .into_iter()
        .find(|r| r.provider == "beta")
        .unwrap();
    assert_eq!(
        beta.next_attempt_at,
        now() + TimeDelta::hours(1),
        "Retry-After beats the backoff"
    );
    assert!(s.store.reviews().is_empty(), "no answer, no review row");
}

#[tokio::test]
async fn a_worker_that_stopped_mid_call_is_recovered_conservatively() {
    let s = setup(budget(10));
    let source = Source::with(subject(), inputs());
    let rows = s.service.request(&subject(), now()).await.unwrap();
    let alpha = &rows[0];
    s.store
        .claim_due(now(), 1, now() + TimeDelta::minutes(30))
        .await
        .unwrap();
    s.store
        .reserve_budget(
            alpha.id,
            month_of(now()),
            50_000,
            10_000_000,
            now() + TimeDelta::minutes(30),
            now(),
        )
        .await
        .unwrap();

    s.beta.push(FakeAnswer::Text(NO.into()));
    s.alpha.push(FakeAnswer::Text(NO.into()));
    let report = s
        .service
        .run_due(&source, now() + TimeDelta::minutes(31))
        .await
        .unwrap();
    assert_eq!(report.recovered, 1);
    assert_eq!(report.reviewed.len(), 2);
    let month = s
        .store
        .budget_month(month_of(now()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(month.spent_micro_usd, 50_000 + 11_000);
    assert_eq!(month.reserved_micro_usd, 0);
    let alpha = s.store.request(alpha.id).await.unwrap().unwrap();
    assert_eq!(alpha.attempts, 2);
}

#[tokio::test]
async fn requests_that_cannot_run_fail_with_a_reason() {
    let s = setup(budget(10));
    let mut silent = inputs();
    silent.prose[0].text = "  ".into();
    let other = qed_review::Subject {
        theorem_id: uuid::Uuid::from_bytes([9; 16]),
        statement_sha256: "a".repeat(64),
    };
    let source = Source::with(subject(), silent);
    s.service.request(&subject(), now()).await.unwrap();
    s.service.request(&other, now()).await.unwrap();
    s.store
        .enqueue(&subject(), "gamma", "gamma-1", PROMPT_VERSION, now())
        .await
        .unwrap();
    s.store
        .enqueue(
            &subject(),
            "alpha",
            "alpha-large",
            "statement-review/0",
            now(),
        )
        .await
        .unwrap();
    let report = s.service.run_due(&source, now()).await.unwrap();
    let mut codes: Vec<&str> = report.failed.iter().map(|(_, e)| e.code).collect();
    codes.sort();
    assert_eq!(
        codes,
        [
            "entry_missing",
            "entry_missing",
            "no_prose",
            "no_prose",
            "prompt_retired",
            "provider_missing"
        ]
    );
    assert!(report.failed.iter().all(|(_, e)| !e.next.is_empty()));
    assert!(s.alpha.seen().is_empty() && s.beta.seen().is_empty());

    source.inputs.lock().unwrap()[0].1 = inputs();
    let requeued = s.service.request(&subject(), now()).await.unwrap();
    assert!(
        requeued
            .iter()
            .all(|r| r.state == RequestState::Queued && r.attempts == 0)
    );
}

#[tokio::test]
async fn attempts_run_out() {
    let config = ServiceConfig {
        max_attempts: 2,
        ..budget(10)
    };
    let s = setup(config);
    let source = Source::with(subject(), inputs());
    s.service.request(&subject(), now()).await.unwrap();
    for _ in 0..2 {
        s.alpha.push(FakeAnswer::Text("{}".into()));
        s.beta.push(FakeAnswer::Text(YES.into()));
    }
    s.service.run_due(&source, now()).await.unwrap();
    let report = s
        .service
        .run_due(&source, now() + TimeDelta::hours(1))
        .await
        .unwrap();
    assert_eq!(report.failed[0].1.code, "off_schema");
    let alpha = s
        .store
        .requests()
        .into_iter()
        .find(|r| r.provider == "alpha")
        .unwrap();
    assert_eq!((alpha.state, alpha.attempts), (RequestState::Failed, 2));
}

#[test]
fn two_providers_with_one_name_are_refused() {
    let store = Arc::new(MemoryReviewStore::new());
    let a = Arc::new(FakeProvider::new("alpha", "m", 1, 1));
    let b = Arc::new(FakeProvider::new("alpha", "n", 1, 1));
    let mut prices = PriceTable::default();
    prices.insert("alpha", "m", Price::parse("1:1").unwrap());
    prices.insert("alpha", "n", Price::parse("1:1").unwrap());
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![a.clone(), b];
    let err = ReviewService::new(store.clone(), providers, prices, ServiceConfig::default())
        .err()
        .unwrap();
    assert_eq!(err.code(), "config_invalid");
    let providers: Vec<Arc<dyn ReviewProvider>> = vec![a];
    let err = ReviewService::new(
        store,
        providers,
        PriceTable::default(),
        ServiceConfig::default(),
    )
    .err()
    .unwrap();
    assert_eq!(err.code(), "price_unknown");
}
