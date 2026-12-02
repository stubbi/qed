//! The DOI of a record and model reviews of its statement, for display. Neither is part of a
//! verdict: a review is an opinion shown beside the status (ADR 0001), and a DOI names the record
//! (ADR 0002). The worker's trust services write these tables; nothing here writes.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// The registered DOI of a theorem at its current statement.
pub async fn theorem_doi(
    pool: &PgPool,
    theorem: Uuid,
    statement_sha256: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select doi from dois where entry_kind = 'theorem' and entry_id = $1 and subject = $2
           and state = 'registered'",
    )
    .bind(theorem)
    .bind(statement_sha256)
    .fetch_optional(pool)
    .await
}

/// One model's review of a statement: the newest valid answer of each provider, model and
/// prompt version.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ModelReview {
    pub id: Uuid,
    pub provider: String,
    pub model: String,
    pub model_version: String,
    pub prompt_version: String,
    /// `yes`, `no` or `unclear`: whether the model says the statement appears to match the prose.
    pub faithful: String,
    pub output: serde_json::Value,
    pub completed_at: DateTime<Utc>,
}

impl ModelReview {
    /// The model's one-paragraph summary.
    pub fn summary(&self) -> String {
        self.output
            .get("summary")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string()
    }

    /// The words a page uses, never "verified", "checked" or "confirmed" (docs/reviews.md).
    pub fn says(&self) -> &'static str {
        match self.faithful.as_str() {
            "yes" => "the statement appears to match the authors' description",
            "no" => "the statement does not appear to match the authors' description",
            _ => "it cannot tell whether the statement matches the authors' description",
        }
    }
}

/// Valid model reviews of a theorem at its current statement, newest first.
pub async fn model_reviews(
    pool: &PgPool,
    theorem: Uuid,
    statement_sha256: &str,
) -> Result<Vec<ModelReview>, sqlx::Error> {
    sqlx::query_as(
        "select distinct on (provider, model, prompt_version)
                id, provider, model, model_version, prompt_version, faithful, output, completed_at
         from reviews
         where theorem_id = $1 and statement_sha256 = $2 and outcome = 'valid'
         order by provider, model, prompt_version, completed_at desc",
    )
    .bind(theorem)
    .bind(statement_sha256)
    .fetch_all(pool)
    .await
    .map(|mut v: Vec<ModelReview>| {
        v.sort_by(|a, b| b.completed_at.cmp(&a.completed_at));
        v
    })
}

/// Whether the reviews agree: `None` with fewer than two providers.
pub fn agree(reviews: &[ModelReview]) -> Option<bool> {
    let providers: std::collections::BTreeSet<&str> =
        reviews.iter().map(|r| r.provider.as_str()).collect();
    if providers.len() < 2 {
        return None;
    }
    Some(reviews.windows(2).all(|w| w[0].faithful == w[1].faithful))
}
