//! QED's course judge, with no IO, so that the browser can run it as WebAssembly
//! (`crates/qed-learn-wasm`) and show, before QED checks a file, the outcome of every rule but the
//! kernel count (docs/learn.md, "Checking in the browser").
//!
//! The server runs this same code: [`export`] is the verifier's reading of a Lean export, the
//! trusted half of every verdict (`qed-verify` re-exports it); [`listing`] is the rule that lists a
//! declaration and [`learn_rules`] what a course task asks of a file (`qed-core` re-exports both);
//! [`course`] writes the file QED checks for a learner's region and [`lean_messages`] explains
//! Lean's first error (`qed-web` calls both). [`describe`] and [`declarations`] turn an export and
//! the export step's describe lines into what a course check is judged by.

pub mod course;
pub mod declarations;
pub mod describe;
pub mod export;
pub mod lean_messages;
pub mod learn_rules;
pub mod listing;
