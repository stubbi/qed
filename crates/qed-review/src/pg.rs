//! `ReviewStore` on PostgreSQL, over the tables of `migrations/0202_trust_reviews.sql`.
//!
//! The queries name only the review tables; `tests/schema.rs` fails when they name another.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::error::ReviewError;
use crate::output::Faithful;
use crate::store::{
    AgreementRecord, BudgetDecision, BudgetMonth, Next, Outcome, RequestRow, RequestState,
    ReviewRecord, ReviewStore, Settle, Subject,
};

const REQUEST_COLUMNS: &str = "id, theorem_id, statement_sha256, provider, model, prompt_version, \
     state, reason, attempts, next_attempt_at, lease_expires_at, reserved_micro_usd, \
     reserved_month, review_id, created_at";

const REVIEW_COLUMNS: &str = "id, request_id, theorem_id, statement_sha256, provider, model, \
     model_version, prompt_version, prompt_sha256, inputs_sha256, outcome, faithful, output, \
     raw_output, error, input_tokens, output_tokens, cost_micro_usd, response_id, started_at, \
     completed_at";

const AGREEMENT_COLUMNS: &str = "id, theorem_id, statement_sha256, prompt_version, review_a, \
     review_b, provider_a, provider_b, faithful_a, faithful_b, agree, computed_at";

#[derive(Debug, Clone)]
pub struct PgReviewStore {
    pool: PgPool,
}

impl PgReviewStore {
    pub fn new(pool: PgPool) -> PgReviewStore {
        PgReviewStore { pool }
    }
}

fn bad(what: &str, value: &str) -> ReviewError {
    ReviewError::Store(format!("unknown {what} {value:?}"))
}

fn request(r: &PgRow) -> Result<RequestRow, ReviewError> {
    let state: String = r.try_get("state")?;
    Ok(RequestRow {
        id: r.try_get("id")?,
        subject: Subject {
            theorem_id: r.try_get("theorem_id")?,
            statement_sha256: r.try_get("statement_sha256")?,
        },
        provider: r.try_get("provider")?,
        model: r.try_get("model")?,
        prompt_version: r.try_get("prompt_version")?,
        state: RequestState::parse(&state).ok_or_else(|| bad("state", &state))?,
        reason: r.try_get("reason")?,
        attempts: r.try_get("attempts")?,
        next_attempt_at: r.try_get("next_attempt_at")?,
        lease_expires_at: r.try_get("lease_expires_at")?,
        reserved_micro_usd: r.try_get("reserved_micro_usd")?,
        reserved_month: r.try_get("reserved_month")?,
        review_id: r.try_get("review_id")?,
        created_at: r.try_get("created_at")?,
    })
}

fn faithful(value: Option<String>) -> Result<Option<Faithful>, ReviewError> {
    value
        .map(|v| Faithful::parse(&v).ok_or_else(|| bad("faithful", &v)))
        .transpose()
}

fn review(r: &PgRow) -> Result<ReviewRecord, ReviewError> {
    let outcome: String = r.try_get("outcome")?;
    Ok(ReviewRecord {
        id: r.try_get("id")?,
        request_id: r.try_get("request_id")?,
        subject: Subject {
            theorem_id: r.try_get("theorem_id")?,
            statement_sha256: r.try_get("statement_sha256")?,
        },
        provider: r.try_get("provider")?,
        model: r.try_get("model")?,
        model_version: r.try_get("model_version")?,
        prompt_version: r.try_get("prompt_version")?,
        prompt_sha256: r.try_get("prompt_sha256")?,
        inputs_sha256: r.try_get("inputs_sha256")?,
        outcome: Outcome::parse(&outcome).ok_or_else(|| bad("outcome", &outcome))?,
        faithful: faithful(r.try_get("faithful")?)?,
        output: r.try_get("output")?,
        raw_output: r.try_get("raw_output")?,
        error: r.try_get("error")?,
        input_tokens: r.try_get("input_tokens")?,
        output_tokens: r.try_get("output_tokens")?,
        cost_micro_usd: r.try_get("cost_micro_usd")?,
        response_id: r.try_get("response_id")?,
        started_at: r.try_get("started_at")?,
        completed_at: r.try_get("completed_at")?,
    })
}

fn agreement(r: &PgRow) -> Result<AgreementRecord, ReviewError> {
    let fa: String = r.try_get("faithful_a")?;
    let fb: String = r.try_get("faithful_b")?;
    Ok(AgreementRecord {
        id: r.try_get("id")?,
        subject: Subject {
            theorem_id: r.try_get("theorem_id")?,
            statement_sha256: r.try_get("statement_sha256")?,
        },
        prompt_version: r.try_get("prompt_version")?,
        review_a: r.try_get("review_a")?,
        review_b: r.try_get("review_b")?,
        provider_a: r.try_get("provider_a")?,
        provider_b: r.try_get("provider_b")?,
        faithful_a: Faithful::parse(&fa).ok_or_else(|| bad("faithful", &fa))?,
        faithful_b: Faithful::parse(&fb).ok_or_else(|| bad("faithful", &fb))?,
        agree: r.try_get("agree")?,
        computed_at: r.try_get("computed_at")?,
    })
}

fn month(r: &PgRow) -> Result<BudgetMonth, ReviewError> {
    Ok(BudgetMonth {
        month: r.try_get("month")?,
        budget_micro_usd: r.try_get("budget_micro_usd")?,
        reserved_micro_usd: r.try_get("reserved_micro_usd")?,
        spent_micro_usd: r.try_get("spent_micro_usd")?,
    })
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    s: Settle,
    now: DateTime<Utc>,
) -> Result<(), ReviewError> {
    let updated = sqlx::query(
        "update review_budget_months \
         set reserved_micro_usd = reserved_micro_usd - $2, spent_micro_usd = spent_micro_usd + $3, \
             updated_at = $4 \
         where month = $1",
    )
    .bind(s.month)
    .bind(s.reserved)
    .bind(s.actual)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() == 1 {
        Ok(())
    } else {
        Err(ReviewError::Store(format!("no budget month {}", s.month)))
    }
}

#[async_trait]
impl ReviewStore for PgReviewStore {
    async fn enqueue(
        &self,
        subject: &Subject,
        provider: &str,
        model: &str,
        prompt_version: &str,
        now: DateTime<Utc>,
    ) -> Result<RequestRow, ReviewError> {
        sqlx::query(
            "insert into review_requests (id, theorem_id, statement_sha256, provider, model, \
                                          prompt_version, state, attempts, next_attempt_at, \
                                          created_at, updated_at) \
             values ($1, $2, $3, $4, $5, $6, 'queued', 0, $7, $7, $7) \
             on conflict (theorem_id, statement_sha256, provider, model, prompt_version) do update \
             set state = 'queued', attempts = 0, reason = null, next_attempt_at = $7, \
                 lease_expires_at = null, updated_at = $7 \
             where review_requests.state = 'failed'",
        )
        .bind(Uuid::new_v4())
        .bind(subject.theorem_id)
        .bind(&subject.statement_sha256)
        .bind(provider)
        .bind(model)
        .bind(prompt_version)
        .bind(now)
        .execute(&self.pool)
        .await?;
        let row = sqlx::query(&format!(
            "select {REQUEST_COLUMNS} from review_requests \
             where theorem_id = $1 and statement_sha256 = $2 and provider = $3 and model = $4 \
               and prompt_version = $5"
        ))
        .bind(subject.theorem_id)
        .bind(&subject.statement_sha256)
        .bind(provider)
        .bind(model)
        .bind(prompt_version)
        .fetch_one(&self.pool)
        .await?;
        request(&row)
    }

    async fn request(&self, id: Uuid) -> Result<Option<RequestRow>, ReviewError> {
        sqlx::query(&format!(
            "select {REQUEST_COLUMNS} from review_requests where id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(request)
        .transpose()
    }

    async fn recover_expired(&self, now: DateTime<Utc>) -> Result<u64, ReviewError> {
        let mut tx = self.pool.begin().await?;
        let expired = sqlx::query(
            "select id, reserved_micro_usd, reserved_month from review_requests \
             where state = 'running' and lease_expires_at < $1 \
             for update skip locked",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        for row in &expired {
            let id: Uuid = row.try_get("id")?;
            let reserved: i64 = row.try_get("reserved_micro_usd")?;
            let month: Option<NaiveDate> = row.try_get("reserved_month")?;
            if let Some(month) = month {
                settle(
                    &mut tx,
                    Settle {
                        month,
                        reserved,
                        actual: reserved,
                    },
                    now,
                )
                .await?;
            }
            sqlx::query(
                "update review_requests \
                 set state = 'queued', attempts = attempts + 1, \
                     reason = 'lease_expired: the worker stopped during the call', \
                     next_attempt_at = $2, lease_expires_at = null, reserved_micro_usd = 0, \
                     reserved_month = null, updated_at = $2 \
                 where id = $1",
            )
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(u64::try_from(expired.len()).unwrap_or(u64::MAX))
    }

    async fn claim_due(
        &self,
        now: DateTime<Utc>,
        limit: u32,
        lease_until: DateTime<Utc>,
    ) -> Result<Vec<RequestRow>, ReviewError> {
        let rows = sqlx::query(&format!(
            "update review_requests set lease_expires_at = $3, updated_at = $1 \
             where id in (select id from review_requests \
                          where state in ('queued', 'waiting_budget') and next_attempt_at <= $1 \
                            and (lease_expires_at is null or lease_expires_at < $1) \
                          order by next_attempt_at, created_at \
                          limit $2 \
                          for update skip locked) \
             returning {REQUEST_COLUMNS}"
        ))
        .bind(now)
        .bind(i64::from(limit))
        .bind(lease_until)
        .fetch_all(&self.pool)
        .await?;
        let mut claimed = rows.iter().map(request).collect::<Result<Vec<_>, _>>()?;
        claimed.sort_by_key(|r| (r.next_attempt_at, r.created_at));
        Ok(claimed)
    }

    async fn reserve_budget(
        &self,
        request_id: Uuid,
        month_start: NaiveDate,
        estimate: i64,
        budget: i64,
        lease_until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<BudgetDecision, ReviewError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "insert into review_budget_months (month, budget_micro_usd, updated_at) \
             values ($1, $2, $3) on conflict (month) do nothing",
        )
        .bind(month_start)
        .bind(budget)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let held = sqlx::query(
            "update review_budget_months \
             set reserved_micro_usd = reserved_micro_usd + $3, budget_micro_usd = $2, \
                 updated_at = $4 \
             where month = $1 and spent_micro_usd + reserved_micro_usd + $3 <= $2",
        )
        .bind(month_start)
        .bind(budget)
        .bind(estimate)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if held.rows_affected() == 0 {
            let row = sqlx::query(
                "select month, budget_micro_usd, reserved_micro_usd, spent_micro_usd \
                 from review_budget_months where month = $1",
            )
            .bind(month_start)
            .fetch_one(&mut *tx)
            .await?;
            let mut m = month(&row)?;
            m.budget_micro_usd = budget;
            tx.rollback().await?;
            return Ok(BudgetDecision::Refused(m));
        }
        let running = sqlx::query(
            "update review_requests \
             set state = 'running', reserved_micro_usd = $2, reserved_month = $3, \
                 lease_expires_at = $5, updated_at = $4 \
             where id = $1 and state in ('queued', 'waiting_budget')",
        )
        .bind(request_id)
        .bind(estimate)
        .bind(month_start)
        .bind(now)
        .bind(lease_until)
        .execute(&mut *tx)
        .await?;
        if running.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(BudgetDecision::Taken);
        }
        tx.commit().await?;
        Ok(BudgetDecision::Reserved)
    }

    async fn wait_for_budget(
        &self,
        request_id: Uuid,
        reason: &str,
        until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(), ReviewError> {
        sqlx::query(
            "update review_requests \
             set state = 'waiting_budget', reason = $2, next_attempt_at = $3, \
                 lease_expires_at = null, updated_at = $4 \
             where id = $1 and state in ('queued', 'waiting_budget')",
        )
        .bind(request_id)
        .bind(reason)
        .bind(until)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn finish(
        &self,
        request_id: Uuid,
        review_record: Option<&ReviewRecord>,
        settlement: Option<Settle>,
        next: &Next,
        now: DateTime<Utc>,
    ) -> Result<(), ReviewError> {
        let mut tx = self.pool.begin().await?;
        if let Some(v) = review_record {
            sqlx::query(&format!(
                "insert into reviews ({REVIEW_COLUMNS}) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
                         $17, $18, $19, $20, $21)"
            ))
            .bind(v.id)
            .bind(v.request_id)
            .bind(v.subject.theorem_id)
            .bind(&v.subject.statement_sha256)
            .bind(&v.provider)
            .bind(&v.model)
            .bind(&v.model_version)
            .bind(&v.prompt_version)
            .bind(&v.prompt_sha256)
            .bind(&v.inputs_sha256)
            .bind(v.outcome.as_str())
            .bind(v.faithful.map(Faithful::as_str))
            .bind(&v.output)
            .bind(&v.raw_output)
            .bind(&v.error)
            .bind(v.input_tokens)
            .bind(v.output_tokens)
            .bind(v.cost_micro_usd)
            .bind(&v.response_id)
            .bind(v.started_at)
            .bind(v.completed_at)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(s) = settlement {
            settle(&mut tx, s, now).await?;
        }
        let (state, reason, at) = match next {
            Next::Done => ("done", None, None),
            Next::Retry { at, reason } => ("queued", Some(reason.as_str()), Some(*at)),
            Next::Failed { reason } => ("failed", Some(reason.as_str()), None),
        };
        sqlx::query(
            "update review_requests \
             set state = $2, reason = $3, next_attempt_at = coalesce($4, next_attempt_at), \
                 review_id = case when $2 = 'done' then $5 else review_id end, \
                 attempts = attempts + 1, lease_expires_at = null, reserved_micro_usd = 0, \
                 reserved_month = null, updated_at = $6 \
             where id = $1",
        )
        .bind(request_id)
        .bind(state)
        .bind(reason)
        .bind(at)
        .bind(review_record.map(|v| v.id))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn reviews_for(
        &self,
        subject: &Subject,
        prompt_version: &str,
    ) -> Result<Vec<ReviewRecord>, ReviewError> {
        sqlx::query(&format!(
            "select {REVIEW_COLUMNS} from reviews \
             where theorem_id = $1 and statement_sha256 = $2 and prompt_version = $3 \
             order by completed_at, id"
        ))
        .bind(subject.theorem_id)
        .bind(&subject.statement_sha256)
        .bind(prompt_version)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(review)
        .collect()
    }

    async fn insert_agreement(&self, a: &AgreementRecord) -> Result<bool, ReviewError> {
        let inserted = sqlx::query(&format!(
            "insert into review_agreements ({AGREEMENT_COLUMNS}) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             on conflict (review_a, review_b) do nothing"
        ))
        .bind(a.id)
        .bind(a.subject.theorem_id)
        .bind(&a.subject.statement_sha256)
        .bind(&a.prompt_version)
        .bind(a.review_a)
        .bind(a.review_b)
        .bind(&a.provider_a)
        .bind(&a.provider_b)
        .bind(a.faithful_a.as_str())
        .bind(a.faithful_b.as_str())
        .bind(a.agree)
        .bind(a.computed_at)
        .execute(&self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn agreements_for(&self, subject: &Subject) -> Result<Vec<AgreementRecord>, ReviewError> {
        sqlx::query(&format!(
            "select {AGREEMENT_COLUMNS} from review_agreements \
             where theorem_id = $1 and statement_sha256 = $2 order by computed_at, id"
        ))
        .bind(subject.theorem_id)
        .bind(&subject.statement_sha256)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(agreement)
        .collect()
    }

    async fn budget_month(
        &self,
        month_start: NaiveDate,
    ) -> Result<Option<BudgetMonth>, ReviewError> {
        sqlx::query(
            "select month, budget_micro_usd, reserved_micro_usd, spent_micro_usd \
             from review_budget_months where month = $1",
        )
        .bind(month_start)
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(month)
        .transpose()
    }
}
