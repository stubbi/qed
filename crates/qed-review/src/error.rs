//! Errors with a code, a message and a next step, the shape the API and MCP use.

use std::time::Duration;

use serde::Serialize;

#[derive(Debug, Clone, thiserror::Error)]
pub enum ReviewError {
    #[error("QED has no theorem {theorem} with that statement.")]
    EntryMissing { theorem: String },

    #[error("The theorem has no prose from its authors to compare the statement with.")]
    NoProse,

    #[error("The answer of {provider} does not follow the review schema: {reason}.")]
    OffSchema { provider: String, reason: String },

    #[error("{provider} declined to review the statement: {reason}.")]
    Refused { provider: String, reason: String },

    #[error("{provider} stopped before the answer was complete ({reason}).")]
    Truncated { provider: String, reason: String },

    #[error("{provider} refused QED's API key (HTTP {status}).")]
    Unauthorized { provider: String, status: u16 },

    #[error("{provider} rejected the request (HTTP {status}): {message}.")]
    BadRequest {
        provider: String,
        status: u16,
        message: String,
    },

    #[error("{provider} asked QED to slow down (HTTP {status}).")]
    RateLimited {
        provider: String,
        status: u16,
        retry_after: Option<Duration>,
    },

    /// `billed` says whether the provider may have processed and charged for the request.
    #[error("{provider} gave no usable answer: {reason}.")]
    Unavailable {
        provider: String,
        reason: String,
        billed: bool,
    },

    #[error("No price is configured for {provider} {model}.")]
    PriceUnknown { provider: String, model: String },

    #[error("The request asks for prompt version {version}, which this build no longer runs.")]
    PromptRetired { version: String },

    #[error("No provider {provider} with model {model} is configured.")]
    ProviderMissing { provider: String, model: String },

    #[error("The review store could not be read or written: {0}.")]
    Store(String),

    #[error("{0}")]
    Config(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    pub next: String,
}

impl ReviewError {
    pub fn code(&self) -> &'static str {
        match self {
            ReviewError::EntryMissing { .. } => "entry_missing",
            ReviewError::NoProse => "no_prose",
            ReviewError::OffSchema { .. } => "off_schema",
            ReviewError::Refused { .. } => "model_refused",
            ReviewError::Truncated { .. } => "model_truncated",
            ReviewError::Unauthorized { .. } => "provider_unauthorized",
            ReviewError::BadRequest { .. } => "provider_bad_request",
            ReviewError::RateLimited { .. } => "provider_rate_limited",
            ReviewError::Unavailable { .. } => "provider_unavailable",
            ReviewError::PriceUnknown { .. } => "price_unknown",
            ReviewError::PromptRetired { .. } => "prompt_retired",
            ReviewError::ProviderMissing { .. } => "provider_missing",
            ReviewError::Store(_) => "store_failed",
            ReviewError::Config(_) => "config_invalid",
        }
    }

    pub fn next_step(&self) -> String {
        match self {
            ReviewError::EntryMissing { .. } => {
                "Nothing to do. A changed statement is a new theorem record and gets its own review request.".into()
            }
            ReviewError::NoProse => {
                "Add the authors' text (docstring, README or paper) to the theorem's record, then request a review again.".into()
            }
            ReviewError::OffSchema { .. }
            | ReviewError::Refused { .. }
            | ReviewError::Truncated { .. } => {
                "Nothing to do. The request is tried again up to QED_REVIEW_MAX_ATTEMPTS times; the answer is kept for audit and never shown as a review.".into()
            }
            ReviewError::Unauthorized { .. } => {
                "Check the API key in the 1Password item qed-anthropic or qed-openai. The request waits and is tried again.".into()
            }
            ReviewError::BadRequest { .. } => {
                "Check the model id and the prompt's schema against the provider's documentation; the request is marked failed.".into()
            }
            ReviewError::RateLimited { .. } | ReviewError::Unavailable { .. } => {
                "Nothing to do. The request is tried again later.".into()
            }
            ReviewError::PriceUnknown { .. } => {
                "Set the provider's price in QED_ANTHROPIC_PRICE or QED_OPENAI_PRICE; without it the budget cannot be kept.".into()
            }
            ReviewError::PromptRetired { .. } => format!(
                "Request the review again; new requests use {}.",
                crate::prompt::PROMPT_VERSION
            ),
            ReviewError::ProviderMissing { .. } => {
                "Configure the provider again, or leave the request failed; a new request uses the configured models.".into()
            }
            ReviewError::Store(_) => {
                "Check the database connection and that migration 0202_trust_reviews.sql ran.".into()
            }
            ReviewError::Config(_) => {
                "Fix the variable named in the message; docs/reviews.md lists them.".into()
            }
        }
    }

    /// Whether the same request may succeed later without anyone changing anything.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ReviewError::OffSchema { .. }
                | ReviewError::Refused { .. }
                | ReviewError::Truncated { .. }
                | ReviewError::Unauthorized { .. }
                | ReviewError::RateLimited { .. }
                | ReviewError::Unavailable { .. }
                | ReviewError::Store(_)
        )
    }

    pub fn body(&self) -> ErrorBody {
        ErrorBody {
            code: self.code(),
            message: self.to_string(),
            next: self.next_step(),
        }
    }
}

impl From<sqlx::Error> for ReviewError {
    fn from(e: sqlx::Error) -> ReviewError {
        ReviewError::Store(e.to_string())
    }
}
