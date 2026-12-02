//! Model reviews of Lean statements (ADR 0001).
//!
//! A review asks a model whether a Lean statement says what its authors claim in prose. It is an
//! opinion that names the model, its version, the prompt version and the date. It never changes a
//! verdict, the kernel strip or a count of verified results: this crate reads theorems through
//! `InputSource` and writes only the review tables of `migrations/0202_trust_reviews.sql`.
//! Reviews are off by default. `docs/reviews.md` describes how the worker and the site use this
//! crate.

pub mod agreement;
pub mod anthropic;
pub mod budget;
mod canonical;
pub mod config;
pub mod error;
pub mod fake;
pub mod openai;
pub mod output;
pub mod pg;
pub mod prompt;
pub mod provider;
pub mod service;
pub mod store;

pub use agreement::agreements;
pub use anthropic::{ANTHROPIC_ENDPOINT, ANTHROPIC_VERSION, Anthropic};
pub use budget::{Price, PriceTable};
pub use config::ReviewSettings;
pub use error::{ErrorBody, ReviewError};
pub use fake::{FakeAnswer, FakeProvider};
pub use openai::{OPENAI_ENDPOINT, OpenAi};
pub use output::{
    Confidence, Faithful, Issue, IssueKind, Quote, QuoteSource, ReviewOutput, parse_output,
};
pub use pg::PgReviewStore;
pub use prompt::{
    Definition, PROMPT, PROMPT_VERSION, Prose, ProseKind, ReviewInputs, SCHEMA, prompt_sha256,
};
pub use provider::{Finish, HttpConfig, ProviderAnswer, ProviderRequest, ReviewProvider, Secret};
pub use service::{InputSource, ReviewService, RunReport, ServiceConfig};
pub use store::{
    AgreementRecord, BudgetDecision, BudgetMonth, MemoryReviewStore, Next, Outcome, RequestRow,
    RequestState, ReviewRecord, ReviewStore, Settle, Subject,
};
