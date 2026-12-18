//! Template filters, imported as `filters` by each module that renders a template with them.

use std::fmt::Display;

/// `{{ login|page }}`: the address of a profile (`qed_core::read::owners::page`).
#[askama::filter_fn]
pub fn page(login: impl Display, _: &dyn askama::Values) -> askama::Result<String> {
    Ok(qed_core::read::owners::page(&login.to_string()))
}
