//! Errors with a code, a message and a next step, the shape the API and MCP use.

use std::time::Duration;

use serde::Serialize;

#[derive(Debug, Clone, thiserror::Error)]
pub enum DoiError {
    #[error("The entry's status is {status}. Only verified and conditional entries get a DOI.")]
    NotVerified { status: String },

    #[error("QED has no entry {entry}.")]
    EntryMissing { entry: String },

    #[error("{subject:?} is not {expected}.")]
    InvalidSubject {
        subject: String,
        expected: &'static str,
    },

    #[error("{doi} is not under the prefix {prefix}.")]
    OutsidePrefix { doi: String, prefix: String },

    #[error("{value:?} is not a DOI.")]
    NotADoi { value: String },

    #[error("{value:?} is not an arXiv identifier.")]
    NotAnArxivId { value: String },

    #[error("The record for {doi} is missing {field}.")]
    IncompleteRecord { doi: String, field: &'static str },

    #[error("DataCite refused the repository's credentials (HTTP {status}).")]
    Unauthorized { status: u16 },

    #[error("DataCite rejected the metadata of {doi} (HTTP {status}){}.", details_suffix(.details))]
    Rejected {
        doi: String,
        status: u16,
        details: Vec<String>,
    },

    #[error("DataCite asked QED to slow down (HTTP 429).")]
    RateLimited { retry_after: Option<Duration> },

    /// The request may or may not have reached DataCite. Only a PUT of the same DOI resolves it.
    #[error("DataCite gave no usable answer for {doi}: {reason}.")]
    Unavailable { doi: String, reason: String },

    #[error("The system's random number source failed: {0}.")]
    Randomness(String),

    #[error("No free DOI suffix after {attempts} draws for {month}.")]
    SuffixSpaceCrowded { attempts: u32, month: String },

    #[error("The DOI table could not be read or written: {0}.")]
    Store(String),

    #[error("{0}")]
    Config(String),
}

fn details_suffix(details: &[String]) -> String {
    if details.is_empty() {
        String::new()
    } else {
        format!(": {}", details.join("; "))
    }
}

/// `{"code", "message", "next"}`, as every QED error reaches people and agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    pub next: String,
}

impl DoiError {
    pub fn code(&self) -> &'static str {
        match self {
            DoiError::NotVerified { .. } => "not_verified",
            DoiError::EntryMissing { .. } => "entry_missing",
            DoiError::InvalidSubject { .. } => "invalid_subject",
            DoiError::OutsidePrefix { .. } => "outside_prefix",
            DoiError::NotADoi { .. } => "not_a_doi",
            DoiError::NotAnArxivId { .. } => "not_an_arxiv_id",
            DoiError::IncompleteRecord { .. } => "incomplete_record",
            DoiError::Unauthorized { .. } => "datacite_unauthorized",
            DoiError::Rejected { .. } => "datacite_rejected",
            DoiError::RateLimited { .. } => "datacite_rate_limited",
            DoiError::Unavailable { .. } => "datacite_unavailable",
            DoiError::Randomness(_) => "randomness_failed",
            DoiError::SuffixSpaceCrowded { .. } => "suffix_space_crowded",
            DoiError::Store(_) => "store_failed",
            DoiError::Config(_) => "config_invalid",
        }
    }

    pub fn next_step(&self) -> String {
        match self {
            DoiError::NotVerified { .. } => {
                "Wait until a QED verification of the entry passes; the worker reserves its DOI then."
                    .into()
            }
            DoiError::EntryMissing { .. } => {
                "Check that the entry still exists. A DOI that is already registered keeps its page."
                    .into()
            }
            DoiError::InvalidSubject { .. } => {
                "Pass the statement's SHA-256 for a theorem, or the full commit hash for a project version, in lower case."
                    .into()
            }
            DoiError::OutsidePrefix { prefix, .. } => {
                format!("Mint the DOI with doi_suffix under {prefix}, or set QED_DOI_PREFIX to the repository's prefix.")
            }
            DoiError::NotADoi { .. } => {
                "Give a DOI such as 10.1000/xyz123, without spaces. A leading https://doi.org/ is removed.".into()
            }
            DoiError::NotAnArxivId { .. } => {
                "Give an arXiv identifier such as 2308.07915 or math/0601001.".into()
            }
            DoiError::IncompleteRecord { .. } => {
                "Fill the field in the worker's EntrySource; the DOI stays reserved and the next batch retries it."
                    .into()
            }
            DoiError::Unauthorized { .. } => {
                "Check QED_DATACITE_REPOSITORY_ID and the password from the 1Password item qed-datacite. The batch stopped; no DOI changed state."
                    .into()
            }
            DoiError::Rejected { .. } => {
                "Fix the metadata named in the details, then requeue the DOI with DoiService::reserve. The DOI keeps its suffix."
                    .into()
            }
            DoiError::RateLimited { .. } => {
                "Nothing to do. The batch stopped and the next run continues after DataCite's wait.".into()
            }
            DoiError::Unavailable { .. } => {
                "Nothing to do. The next batch sends the same DOI again with PUT, which DataCite treats as one registration."
                    .into()
            }
            DoiError::Randomness(_) => {
                "Check that the process can read the operating system's random source.".into()
            }
            DoiError::SuffixSpaceCrowded { .. } => {
                "Spread registrations over more months, or decide on a longer suffix in an ADR.".into()
            }
            DoiError::Store(_) => {
                "Check the database connection and that migration 0201_trust_dois.sql ran.".into()
            }
            DoiError::Config(_) => "Fix the variable named in the message; docs/dois.md lists them.".into(),
        }
    }

    /// Whether the same call may succeed later without anyone changing anything.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            DoiError::RateLimited { .. } | DoiError::Unavailable { .. } | DoiError::Store(_)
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

impl From<sqlx::Error> for DoiError {
    fn from(e: sqlx::Error) -> DoiError {
        DoiError::Store(e.to_string())
    }
}
