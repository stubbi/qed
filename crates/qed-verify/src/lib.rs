//! The QED verifier.
//!
//! [`export`] reads Lean exports and [`analysis`] concludes from them: that is the trusted half of
//! every verdict. [`pipeline`] runs the steps of a pair or a project with any [`pipeline::Executor`]
//! and seals the attestation; [`local`] runs one step on this machine in a bubblewrap sandbox.

pub mod analysis;
pub mod batch;
pub mod canonical;
pub mod collect;
pub mod comparator;
pub mod comparator_derivation;
pub mod delta;
pub mod env;
/// The export parser and its hashes, in `qed-learn` so that the course's check in the browser runs
/// it too.
pub use qed_learn::export;
pub mod group;
pub mod kernel_export;
mod lake_archive_readback;
pub mod lake_capture;
pub mod libraries;
pub mod library_index;
pub mod library_replay;
pub mod local;
pub mod name_table;
pub mod package_build;
pub mod package_producer;
pub mod package_view;
pub mod pipeline;
pub mod pretty;
pub mod registry_artifacts;
pub mod registry_build;
pub mod registry_delivery;
pub mod registry_toolchain;
pub mod reuse;
pub mod slot;
pub mod source_check;
pub mod source_inventory;
pub mod spec;
pub mod telemetry;
pub mod transfer;
pub mod wire;

pub mod dependency_coverage;
pub mod import_observation;

pub mod import_coverage;
