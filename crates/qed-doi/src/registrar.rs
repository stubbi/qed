//! The port through which QED registers DOIs.

use async_trait::async_trait;

use crate::error::DoiError;
use crate::record::Attributes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// The registrar had no such DOI and created it as findable.
    Created,
    /// The DOI existed and its metadata was replaced. A retry after an uncertain answer ends here.
    Updated,
}

#[async_trait]
pub trait DoiRegistrar: Send + Sync {
    /// The prefix every DOI this registrar can register starts with, such as `10.82995`.
    fn prefix(&self) -> &str;

    /// Make `attributes.doi` findable with this metadata, or replace the metadata of the DOI if it
    /// exists. Calling it twice with the same DOI gives one DOI.
    async fn register(&self, attributes: &Attributes) -> Result<Registration, DoiError>;
}

pub(crate) fn ensure_under_prefix(doi: &str, prefix: &str) -> Result<(), DoiError> {
    match doi.strip_prefix(prefix) {
        Some(rest) if rest.starts_with('/') && rest.len() > 1 => Ok(()),
        _ => Err(DoiError::OutsidePrefix {
            doi: doi.to_string(),
            prefix: prefix.to_string(),
        }),
    }
}
