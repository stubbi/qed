//! The review tables as a port, and an in-memory implementation of it.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::ReviewError;
use crate::output::Faithful;

/// One statement of one theorem. A changed statement is another subject.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Subject {
    /// `theorems.id`.
    pub theorem_id: Uuid,
    pub statement_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestState {
    Queued,
    /// The month's budget cannot cover the review; `reason` says why and `next_attempt_at` when.
    WaitingBudget,
    Running,
    Done,
    Failed,
}

impl RequestState {
    pub fn as_str(self) -> &'static str {
        match self {
            RequestState::Queued => "queued",
            RequestState::WaitingBudget => "waiting_budget",
            RequestState::Running => "running",
            RequestState::Done => "done",
            RequestState::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<RequestState> {
        match value {
            "queued" => Some(RequestState::Queued),
            "waiting_budget" => Some(RequestState::WaitingBudget),
            "running" => Some(RequestState::Running),
            "done" => Some(RequestState::Done),
            "failed" => Some(RequestState::Failed),
            _ => None,
        }
    }
}

/// A review QED wants from one model with one prompt version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRow {
    pub id: Uuid,
    pub subject: Subject,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub state: RequestState,
    /// `code: message` of why it waits or failed.
    pub reason: Option<String>,
    pub attempts: i32,
    pub next_attempt_at: DateTime<Utc>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// Budget held while the call runs.
    pub reserved_micro_usd: i64,
    pub reserved_month: Option<NaiveDate>,
    /// The valid review that answered the request.
    pub review_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Followed the schema; the only outcome shown to readers.
    Valid,
    OffSchema,
    Refused,
    Truncated,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Valid => "valid",
            Outcome::OffSchema => "off_schema",
            Outcome::Refused => "refused",
            Outcome::Truncated => "truncated",
        }
    }

    pub fn parse(value: &str) -> Option<Outcome> {
        match value {
            "valid" => Some(Outcome::Valid),
            "off_schema" => Some(Outcome::OffSchema),
            "refused" => Some(Outcome::Refused),
            "truncated" => Some(Outcome::Truncated),
            _ => None,
        }
    }
}

/// One answered call to a model, valid or not. Every call is kept, because every call costs.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewRecord {
    pub id: Uuid,
    pub request_id: Uuid,
    pub subject: Subject,
    pub provider: String,
    pub model: String,
    pub model_version: String,
    pub prompt_version: String,
    pub prompt_sha256: String,
    pub inputs_sha256: String,
    pub outcome: Outcome,
    pub faithful: Option<Faithful>,
    /// The parsed answer, for a valid review.
    pub output: Option<Value>,
    pub raw_output: String,
    pub error: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_micro_usd: i64,
    pub response_id: Option<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
}

/// Whether two providers' latest valid reviews of a subject give the same answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgreementRecord {
    pub id: Uuid,
    pub subject: Subject,
    pub prompt_version: String,
    pub review_a: Uuid,
    pub review_b: Uuid,
    pub provider_a: String,
    pub provider_b: String,
    pub faithful_a: Faithful,
    pub faithful_b: Faithful,
    pub agree: bool,
    pub computed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetMonth {
    pub month: NaiveDate,
    pub budget_micro_usd: i64,
    pub reserved_micro_usd: i64,
    pub spent_micro_usd: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetDecision {
    Reserved,
    Refused(BudgetMonth),
    /// The request is no longer queued or waiting: another worker took it after this claim ran
    /// out. Nothing was held.
    Taken,
}

/// Release a reservation and record what was spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settle {
    pub month: NaiveDate,
    pub reserved: i64,
    pub actual: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Done,
    Retry { at: DateTime<Utc>, reason: String },
    Failed { reason: String },
}

#[async_trait]
pub trait ReviewStore: Send + Sync {
    /// The request for this subject, provider, model and prompt version, created if new. A failed
    /// request is queued again with its attempts reset; others are returned unchanged.
    async fn enqueue(
        &self,
        subject: &Subject,
        provider: &str,
        model: &str,
        prompt_version: &str,
        now: DateTime<Utc>,
    ) -> Result<RequestRow, ReviewError>;

    async fn request(&self, id: Uuid) -> Result<Option<RequestRow>, ReviewError>;

    /// Running requests whose lease ran out: their whole reservation counts as spent, because the
    /// provider may have billed the call, and they are queued again with one more attempt.
    async fn recover_expired(&self, now: DateTime<Utc>) -> Result<u64, ReviewError>;

    /// Up to `limit` queued or budget-waiting requests due at `now`, oldest first, each claimed
    /// until `lease_until`.
    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<RequestRow>, ReviewError>;

    /// Atomically: if spent + reserved + `estimate` fits in `budget` for `month`, hold `estimate`
    /// and mark the request running, claimed until `lease_until`.
    async fn reserve_budget(
        &self,
        request_id: Uuid,
        month: NaiveDate,
        estimate: i64,
        budget: i64,
        lease_until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<BudgetDecision, ReviewError>;

    async fn wait_for_budget(
        &self,
        request_id: Uuid,
        reason: &str,
        until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), ReviewError>;

    /// In one transaction: store the review, settle the budget and move the request on.
    async fn finish(
        &self,
        request_id: Uuid,
        review: Option<&ReviewRecord>,
        settle: Option<Settle>,
        next: &Next,
        now: DateTime<Utc>,
    ) -> Result<(), ReviewError>;

    async fn reviews_for(
        &self,
        subject: &Subject,
        prompt_version: &str,
    ) -> Result<Vec<ReviewRecord>, ReviewError>;

    /// Whether the agreement was new.
    async fn insert_agreement(&self, agreement: &AgreementRecord) -> Result<bool, ReviewError>;

    async fn agreements_for(&self, subject: &Subject) -> Result<Vec<AgreementRecord>, ReviewError>;

    async fn budget_month(&self, month: NaiveDate) -> Result<Option<BudgetMonth>, ReviewError>;
}

#[derive(Debug, Default)]
struct Inner {
    requests: Vec<RequestRow>,
    reviews: Vec<ReviewRecord>,
    agreements: Vec<AgreementRecord>,
    months: BTreeMap<NaiveDate, BudgetMonth>,
}

#[derive(Debug, Default)]
pub struct MemoryReviewStore {
    inner: Mutex<Inner>,
}

impl MemoryReviewStore {
    pub fn new() -> MemoryReviewStore {
        MemoryReviewStore::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn requests(&self) -> Vec<RequestRow> {
        self.lock().requests.clone()
    }

    pub fn reviews(&self) -> Vec<ReviewRecord> {
        self.lock().reviews.clone()
    }
}

fn settle_month(inner: &mut Inner, settle: Settle) -> Result<(), ReviewError> {
    let m = inner
        .months
        .get_mut(&settle.month)
        .ok_or_else(|| ReviewError::Store(format!("no budget month {}", settle.month)))?;
    m.reserved_micro_usd -= settle.reserved;
    m.spent_micro_usd += settle.actual;
    if m.reserved_micro_usd < 0 {
        return Err(ReviewError::Store("budget reservation below zero".into()));
    }
    Ok(())
}

#[async_trait]
impl ReviewStore for MemoryReviewStore {
    async fn enqueue(
        &self,
        subject: &Subject,
        provider: &str,
        model: &str,
        prompt_version: &str,
        now: DateTime<Utc>,
    ) -> Result<RequestRow, ReviewError> {
        let mut inner = self.lock();
        if let Some(r) = inner.requests.iter_mut().find(|r| {
            &r.subject == subject
                && r.provider == provider
                && r.model == model
                && r.prompt_version == prompt_version
        }) {
            if r.state == RequestState::Failed {
                r.state = RequestState::Queued;
                r.attempts = 0;
                r.reason = None;
                r.next_attempt_at = now;
                r.lease_expires_at = None;
            }
            return Ok(r.clone());
        }
        let row = RequestRow {
            id: Uuid::new_v4(),
            subject: subject.clone(),
            provider: provider.into(),
            model: model.into(),
            prompt_version: prompt_version.into(),
            state: RequestState::Queued,
            reason: None,
            attempts: 0,
            next_attempt_at: now,
            lease_expires_at: None,
            reserved_micro_usd: 0,
            reserved_month: None,
            review_id: None,
            created_at: now,
        };
        inner.requests.push(row.clone());
        Ok(row)
    }

    async fn request(&self, id: Uuid) -> Result<Option<RequestRow>, ReviewError> {
        Ok(self.lock().requests.iter().find(|r| r.id == id).cloned())
    }

    async fn recover_expired(&self, now: DateTime<Utc>) -> Result<u64, ReviewError> {
        let mut inner = self.lock();
        let expired: Vec<(usize, i64, Option<NaiveDate>)> = inner
            .requests
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.state == RequestState::Running && r.lease_expires_at.is_some_and(|l| l < now)
            })
            .map(|(i, r)| (i, r.reserved_micro_usd, r.reserved_month))
            .collect();
        for (i, reserved, month) in &expired {
            if let Some(month) = month {
                settle_month(
                    &mut inner,
                    Settle {
                        month: *month,
                        reserved: *reserved,
                        actual: *reserved,
                    },
                )?;
            }
            let r = &mut inner.requests[*i];
            r.state = RequestState::Queued;
            r.attempts += 1;
            r.reason = Some("lease_expired: the worker stopped during the call".into());
            r.next_attempt_at = now;
            r.lease_expires_at = None;
            r.reserved_micro_usd = 0;
            r.reserved_month = None;
        }
        Ok(u64::try_from(expired.len()).unwrap_or(u64::MAX))
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<RequestRow>, ReviewError> {
        let mut inner = self.lock();
        let mut due: Vec<&mut RequestRow> = inner
            .requests
            .iter_mut()
            .filter(|r| {
                matches!(r.state, RequestState::Queued | RequestState::WaitingBudget)
                    && r.next_attempt_at <= now
                    && r.lease_expires_at.is_none_or(|l| l < now)
            })
            .collect();
        due.sort_by_key(|r| (r.next_attempt_at, r.created_at));
        Ok(due
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|r| {
                r.lease_expires_at = Some(lease_until);
                r.clone()
            })
            .collect())
    }

    async fn reserve_budget(
        &self,
        request_id: Uuid,
        month: NaiveDate,
        estimate: i64,
        budget: i64,
        lease_until: DateTime<Utc>,
        _now: DateTime<Utc>,
    ) -> Result<BudgetDecision, ReviewError> {
        let mut inner = self.lock();
        let Some(index) = inner.requests.iter().position(|r| {
            r.id == request_id
                && matches!(r.state, RequestState::Queued | RequestState::WaitingBudget)
        }) else {
            return Ok(BudgetDecision::Taken);
        };
        let m = inner.months.entry(month).or_insert(BudgetMonth {
            month,
            budget_micro_usd: budget,
            reserved_micro_usd: 0,
            spent_micro_usd: 0,
        });
        m.budget_micro_usd = budget;
        if m.spent_micro_usd + m.reserved_micro_usd + estimate > budget {
            return Ok(BudgetDecision::Refused(*m));
        }
        m.reserved_micro_usd += estimate;
        let r = &mut inner.requests[index];
        r.state = RequestState::Running;
        r.lease_expires_at = Some(lease_until);
        r.reserved_micro_usd = estimate;
        r.reserved_month = Some(month);
        Ok(BudgetDecision::Reserved)
    }

    async fn wait_for_budget(
        &self,
        request_id: Uuid,
        reason: &str,
        until: DateTime<Utc>,
        _now: DateTime<Utc>,
    ) -> Result<(), ReviewError> {
        let mut inner = self.lock();
        let r = inner
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or_else(|| ReviewError::Store(format!("no review request {request_id}")))?;
        r.state = RequestState::WaitingBudget;
        r.reason = Some(reason.into());
        r.next_attempt_at = until;
        r.lease_expires_at = None;
        Ok(())
    }

    async fn finish(
        &self,
        request_id: Uuid,
        review: Option<&ReviewRecord>,
        settle: Option<Settle>,
        next: &Next,
        _now: DateTime<Utc>,
    ) -> Result<(), ReviewError> {
        let mut inner = self.lock();
        if let Some(s) = settle {
            settle_month(&mut inner, s)?;
        }
        if let Some(review) = review {
            inner.reviews.push(review.clone());
        }
        let r = inner
            .requests
            .iter_mut()
            .find(|r| r.id == request_id)
            .ok_or_else(|| ReviewError::Store(format!("no review request {request_id}")))?;
        r.attempts += 1;
        r.lease_expires_at = None;
        r.reserved_micro_usd = 0;
        r.reserved_month = None;
        match next {
            Next::Done => {
                r.state = RequestState::Done;
                r.reason = None;
                r.review_id = review.map(|v| v.id);
            }
            Next::Retry { at, reason } => {
                r.state = RequestState::Queued;
                r.reason = Some(reason.clone());
                r.next_attempt_at = *at;
            }
            Next::Failed { reason } => {
                r.state = RequestState::Failed;
                r.reason = Some(reason.clone());
            }
        }
        Ok(())
    }

    async fn reviews_for(
        &self,
        subject: &Subject,
        prompt_version: &str,
    ) -> Result<Vec<ReviewRecord>, ReviewError> {
        let mut out: Vec<ReviewRecord> = self
            .lock()
            .reviews
            .iter()
            .filter(|r| &r.subject == subject && r.prompt_version == prompt_version)
            .cloned()
            .collect();
        out.sort_by_key(|r| r.completed_at);
        Ok(out)
    }

    async fn insert_agreement(&self, agreement: &AgreementRecord) -> Result<bool, ReviewError> {
        let mut inner = self.lock();
        if inner
            .agreements
            .iter()
            .any(|a| a.review_a == agreement.review_a && a.review_b == agreement.review_b)
        {
            return Ok(false);
        }
        inner.agreements.push(agreement.clone());
        Ok(true)
    }

    async fn agreements_for(&self, subject: &Subject) -> Result<Vec<AgreementRecord>, ReviewError> {
        Ok(self
            .lock()
            .agreements
            .iter()
            .filter(|a| &a.subject == subject)
            .cloned()
            .collect())
    }

    async fn budget_month(&self, month: NaiveDate) -> Result<Option<BudgetMonth>, ReviewError> {
        Ok(self.lock().months.get(&month).copied())
    }
}
