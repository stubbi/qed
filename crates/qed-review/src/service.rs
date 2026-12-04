//! Requesting reviews and running them within the monthly budget.
//!
//! A review never changes a verdict, the kernel strip or a verified count. This service reads the
//! statement and prose through `InputSource` and writes only the review tables.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use tracing::{info, warn};
use uuid::Uuid;

use crate::agreement::agreements;
use crate::budget::{PriceTable, input_tokens_upper_bound, month_of, next_month_start, usd};
use crate::error::{ErrorBody, ReviewError};
use crate::output::{Faithful, parse_output};
use crate::prompt::{PROMPT, PROMPT_VERSION, ReviewInputs, prompt_sha256, schema};
use crate::provider::{Finish, ProviderRequest, ReviewProvider};
use crate::store::{
    AgreementRecord, BudgetDecision, Next, Outcome, RequestRow, ReviewRecord, ReviewStore, Settle,
    Subject,
};

/// Where a review reads its inputs. The worker implements it from the registry tables and the
/// verification's export.
#[async_trait]
pub trait InputSource: Send + Sync {
    /// The inputs for this statement, or `None` when QED has no theorem with it.
    async fn inputs(&self, subject: &Subject) -> Result<Option<ReviewInputs>, ReviewError>;
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// Zero runs nothing.
    pub monthly_budget_micro_usd: u64,
    pub max_output_tokens: u32,
    pub batch_size: u32,
    pub max_attempts: i32,
    /// How long one review may hold its request. It must be longer than a provider call can take
    /// (`HttpConfig::timeout` and its retries); a batch claims `lease × batch_size`.
    pub lease: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
}

impl Default for ServiceConfig {
    fn default() -> ServiceConfig {
        ServiceConfig {
            monthly_budget_micro_usd: 0,
            max_output_tokens: 8_000,
            batch_size: 10,
            max_attempts: 3,
            lease: Duration::from_secs(1_800),
            backoff_base: Duration::from_secs(300),
            backoff_max: Duration::from_secs(24 * 3600),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct RunReport {
    pub recovered: u64,
    pub claimed: usize,
    pub reviewed: Vec<(Uuid, Faithful)>,
    pub waiting_budget: Vec<(Uuid, String)>,
    pub retrying: Vec<(Uuid, ErrorBody)>,
    pub failed: Vec<(Uuid, ErrorBody)>,
    pub agreements: Vec<AgreementRecord>,
    pub spent_micro_usd: u64,
}

pub struct ReviewService {
    store: Arc<dyn ReviewStore>,
    providers: Vec<Arc<dyn ReviewProvider>>,
    prices: PriceTable,
    config: ServiceConfig,
}

impl ReviewService {
    /// Every provider needs a price, so that the budget can be kept, and a name of its own.
    pub fn new(
        store: Arc<dyn ReviewStore>,
        providers: Vec<Arc<dyn ReviewProvider>>,
        prices: PriceTable,
        config: ServiceConfig,
    ) -> Result<ReviewService, ReviewError> {
        for (i, p) in providers.iter().enumerate() {
            prices.get(p.provider(), p.model())?;
            if providers[..i].iter().any(|q| q.provider() == p.provider()) {
                return Err(ReviewError::Config(format!(
                    "Two providers are named {}; each review needs models from different providers.",
                    p.provider()
                )));
            }
        }
        Ok(ReviewService {
            store,
            providers,
            prices,
            config,
        })
    }

    /// Ask every configured provider to review `subject` with the current prompt. Idempotent; a
    /// failed request is queued again.
    pub async fn request(
        &self,
        subject: &Subject,
        now: DateTime<Utc>,
    ) -> Result<Vec<RequestRow>, ReviewError> {
        let mut rows = Vec::with_capacity(self.providers.len());
        for p in &self.providers {
            rows.push(
                self.store
                    .enqueue(subject, p.provider(), p.model(), PROMPT_VERSION, now)
                    .await?,
            );
        }
        Ok(rows)
    }

    /// Run up to `batch_size` due requests, one call each, within the month's budget.
    pub async fn run_due(
        &self,
        source: &dyn InputSource,
        now: DateTime<Utc>,
    ) -> Result<RunReport, ReviewError> {
        let mut report = RunReport {
            recovered: self.store.recover_expired(now).await?,
            ..RunReport::default()
        };
        let claimed = self
            .store
            .claim_due(
                now,
                self.config.batch_size,
                after(
                    now,
                    self.config.lease.saturating_mul(self.config.batch_size),
                ),
            )
            .await?;
        report.claimed = claimed.len();
        // Review times are `now` plus the time this batch has taken, so that they stay in order.
        let batch = Instant::now();
        for request in &claimed {
            self.run_one(request, source, now, batch, &mut report)
                .await?;
        }
        Ok(report)
    }

    async fn run_one(
        &self,
        request: &RequestRow,
        source: &dyn InputSource,
        now: DateTime<Utc>,
        batch: Instant,
        report: &mut RunReport,
    ) -> Result<(), ReviewError> {
        let Some(provider) = self
            .providers
            .iter()
            .find(|p| p.provider() == request.provider && p.model() == request.model)
        else {
            let e = ReviewError::ProviderMissing {
                provider: request.provider.clone(),
                model: request.model.clone(),
            };
            return self
                .record_failure(request, e, None, None, now, report)
                .await;
        };
        if request.prompt_version != PROMPT_VERSION {
            let e = ReviewError::PromptRetired {
                version: request.prompt_version.clone(),
            };
            return self
                .record_failure(request, e, None, None, now, report)
                .await;
        }
        let inputs = match source.inputs(&request.subject).await {
            Ok(Some(inputs)) => inputs,
            Ok(None) => {
                let e = ReviewError::EntryMissing {
                    theorem: request.subject.theorem_id.to_string(),
                };
                return self
                    .record_failure(request, e, None, None, now, report)
                    .await;
            }
            Err(e) => {
                return self
                    .record_failure(request, e, None, None, now, report)
                    .await;
            }
        };
        if inputs.prose.iter().all(|p| p.text.trim().is_empty()) {
            return self
                .record_failure(request, ReviewError::NoProse, None, None, now, report)
                .await;
        }
        let price = match self.prices.get(&request.provider, &request.model) {
            Ok(price) => price,
            Err(e) => {
                return self
                    .record_failure(request, e, None, None, now, report)
                    .await;
            }
        };
        let schema =
            schema().map_err(|e| ReviewError::Config(format!("the prompt's schema: {e}")))?;
        let user = inputs.render();
        let estimate = price.cost(
            input_tokens_upper_bound(&[PROMPT, &user]),
            u64::from(self.config.max_output_tokens),
        );
        let month = month_of(now);
        let budget = self.config.monthly_budget_micro_usd;
        let lease_until = after(now, batch.elapsed().saturating_add(self.config.lease));
        match self
            .store
            .reserve_budget(
                request.id,
                month,
                to_i64(estimate),
                to_i64(budget),
                lease_until,
                now,
            )
            .await?
        {
            BudgetDecision::Reserved => {}
            BudgetDecision::Taken => {
                info!(request = %request.id, "review request taken by another worker");
                return Ok(());
            }
            BudgetDecision::Refused(m) => {
                let until = next_month_start(now);
                let reason = format!(
                    "budget_exhausted: the review budget for {} is {}; {} is spent and {} is held by running reviews; this review needs up to {}. It waits until {}.",
                    month.format("%B %Y"),
                    usd(budget),
                    usd(to_u64(m.spent_micro_usd)),
                    usd(to_u64(m.reserved_micro_usd)),
                    usd(estimate),
                    until.format("%-d %B %Y"),
                );
                info!(request = %request.id, %reason, "review waits for budget");
                self.store
                    .wait_for_budget(request.id, &reason, until, now)
                    .await?;
                report.waiting_budget.push((request.id, reason));
                return Ok(());
            }
        }

        let started_at = after(now, batch.elapsed());
        let result = provider
            .complete(&ProviderRequest {
                system: PROMPT,
                user: &user,
                schema: &schema,
                max_output_tokens: self.config.max_output_tokens,
            })
            .await;
        let completed_at = after(now, batch.elapsed());
        let answer = match result {
            Ok(answer) => answer,
            Err(e) => {
                let billed = matches!(e, ReviewError::Unavailable { billed: true, .. });
                let settle = Settle {
                    month,
                    reserved: to_i64(estimate),
                    actual: if billed { to_i64(estimate) } else { 0 },
                };
                if billed {
                    report.spent_micro_usd += estimate;
                }
                return self
                    .record_failure(request, e, None, Some(settle), now, report)
                    .await;
            }
        };

        let cost = price.cost(answer.input_tokens, answer.output_tokens);
        report.spent_micro_usd += cost;
        let parsed = match &answer.finish {
            Finish::Complete => parse_output(&request.provider, &answer.text, &inputs),
            Finish::Refused(reason) => Err(ReviewError::Refused {
                provider: request.provider.clone(),
                reason: reason.clone(),
            }),
            Finish::Truncated(reason) => Err(ReviewError::Truncated {
                provider: request.provider.clone(),
                reason: reason.clone(),
            }),
        };
        let (outcome, faithful, output, error) = match &parsed {
            Ok(out) => (
                Outcome::Valid,
                Some(out.faithful),
                serde_json::to_value(out).ok(),
                None,
            ),
            Err(e) => (
                match e {
                    ReviewError::Refused { .. } => Outcome::Refused,
                    ReviewError::Truncated { .. } => Outcome::Truncated,
                    _ => Outcome::OffSchema,
                },
                None,
                None,
                Some(stored_error(e)),
            ),
        };
        let record = ReviewRecord {
            id: Uuid::new_v4(),
            request_id: request.id,
            subject: request.subject.clone(),
            provider: request.provider.clone(),
            model: request.model.clone(),
            model_version: answer.model_version.clone(),
            prompt_version: PROMPT_VERSION.into(),
            prompt_sha256: prompt_sha256(),
            inputs_sha256: inputs.sha256(),
            outcome,
            faithful,
            output,
            raw_output: answer.text.clone(),
            error,
            input_tokens: to_i64(answer.input_tokens),
            output_tokens: to_i64(answer.output_tokens),
            cost_micro_usd: to_i64(cost),
            response_id: answer.response_id.clone(),
            started_at,
            completed_at,
        };
        let settle = Settle {
            month,
            reserved: to_i64(estimate),
            actual: to_i64(cost),
        };
        match parsed {
            Ok(out) => {
                self.store
                    .finish(request.id, Some(&record), Some(settle), &Next::Done, now)
                    .await?;
                info!(request = %request.id, provider = %request.provider, model = %answer.model_version, faithful = out.faithful.as_str(), cost = %usd(cost), "review done");
                report.reviewed.push((request.id, out.faithful));
                self.record_agreements(&request.subject, now, report).await
            }
            Err(e) => {
                self.record_failure(request, e, Some(&record), Some(settle), now, report)
                    .await
            }
        }
    }

    /// Store what happened and queue the request again, or mark it failed once it is out of
    /// attempts or the error will not go away by itself.
    async fn record_failure(
        &self,
        request: &RequestRow,
        e: ReviewError,
        record: Option<&ReviewRecord>,
        settle: Option<Settle>,
        now: DateTime<Utc>,
        report: &mut RunReport,
    ) -> Result<(), ReviewError> {
        let reason = stored_error(&e);
        let next = if e.is_retryable() && request.attempts + 1 < self.config.max_attempts {
            let mut wait = self.backoff(request.attempts);
            if let ReviewError::RateLimited {
                retry_after: Some(d),
                ..
            } = &e
            {
                wait = wait.max(*d);
            }
            Next::Retry {
                at: after(now, wait),
                reason,
            }
        } else {
            Next::Failed { reason }
        };
        self.store
            .finish(request.id, record, settle, &next, now)
            .await?;
        warn!(request = %request.id, provider = %request.provider, code = e.code(), error = %e, retry = matches!(next, Next::Retry { .. }), "review not done");
        match next {
            Next::Retry { .. } => report.retrying.push((request.id, e.body())),
            _ => report.failed.push((request.id, e.body())),
        }
        Ok(())
    }

    async fn record_agreements(
        &self,
        subject: &Subject,
        now: DateTime<Utc>,
        report: &mut RunReport,
    ) -> Result<(), ReviewError> {
        let reviews = self.store.reviews_for(subject, PROMPT_VERSION).await?;
        for a in agreements(&reviews, now) {
            if self.store.insert_agreement(&a).await? {
                info!(theorem = %subject.theorem_id, a = %a.provider_a, b = %a.provider_b, agree = a.agree, "review agreement");
                report.agreements.push(a);
            }
        }
        Ok(())
    }

    /// `backoff_base * 2^attempts`, at most `backoff_max`.
    fn backoff(&self, attempts: i32) -> Duration {
        let factor = 1u32 << attempts.clamp(0, 20);
        self.config
            .backoff_base
            .checked_mul(factor)
            .unwrap_or(self.config.backoff_max)
            .min(self.config.backoff_max)
    }
}

fn after(now: DateTime<Utc>, d: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(d)
        .ok()
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn stored_error(e: &ReviewError) -> String {
    format!("{}: {e}", e.code())
}
