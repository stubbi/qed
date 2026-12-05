//! DOIs for QED's verification records (ADR 0002).
//!
//! Every verified entry gets one DOI, `10.<prefix>/qed.YYMM.xxxxx`, that resolves to
//! `https://qedsquare.com/doi/{doi}`. The DOI is reserved in the `dois` table before it is registered
//! with DataCite, so a registration that failed or got no answer is retried with the same DOI.
//! `docs/dois.md` describes how the worker and the site use this crate.

pub mod config;
pub mod datacite;
pub mod error;
pub mod memory;
pub mod pg;
pub mod record;
pub mod registrar;
pub mod service;
pub mod store;
pub mod suffix;

pub use config::DoiSettings;
pub use datacite::{DATACITE_ENDPOINT, DATACITE_TEST_ENDPOINT, DataCite, DataCiteConfig, Secret};
pub use error::{DoiError, ErrorBody};
pub use memory::{MemoryRegistrar, Scripted};
pub use pg::PgDoiStore;
pub use record::{
    Agent, Attributes, Author, EntryKind, EntryRecord, EntryRef, EntryStatus, Mapped, NameKind,
    Paper, RECORD_RIGHTS, Reference, Rights, Work, datacite_attributes, landing_url,
};
pub use registrar::{DoiRegistrar, Registration};
pub use service::{BatchReport, DoiService, EntrySource, ServiceConfig};
pub use store::{DoiRow, DoiState, DoiStore, Inserted, MemoryDoiStore};
pub use suffix::{arxiv_doi, doi_suffix, is_doi, is_qed_suffix, parse_related_doi};
