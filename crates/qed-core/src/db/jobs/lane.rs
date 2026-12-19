//! What a person waiting for a check is told at once (ADR 0055, decision 1; docs/verification.md,
//! "Interactive checks").
//!
//! Interactive verify jobs are claimed by the claims of #319 ([`super::claim_within`],
//! [`super::claim_elastic`]): the band at [`super::INTERACTIVE_PRIORITY`] first, each sender's
//! share, the overflow band, and batch work's turn. Two things are added here. A new interactive job
//! is announced through `NOTIFY` on [`INTERACTIVE_CHANNEL`], so that a worker's claim wakes at once
//! instead of at its next poll; and a change a person follows is announced on [`CHECK_CHANNEL`], so
//! that the site's event streams read it at once (migration 0441). Room held for checks, zero by
//! default, is the `for_checks` of [`super::claim_within_reserving`] and
//! [`super::claim_elastic_reserving`].

/// The channel a queued interactive verify job is announced on, with its id as the payload. A
/// trigger on `jobs` sends it (migration 0441), so every way a job becomes queued and interactive
/// sends it: `native::enqueue`, a resend that raises a draft's job, a course check's retry.
pub const INTERACTIVE_CHANNEL: &str = "qed_interactive_job";

/// The channel a change a person follows is announced on: a candidate's state, or a step of one of
/// its runs. The payload is the candidate's id (migration 0441).
pub const CHECK_CHANNEL: &str = "qed_check";

#[cfg(test)]
#[path = "lane_tests.rs"]
mod tests;
