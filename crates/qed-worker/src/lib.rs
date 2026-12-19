//! QED's worker: declared and submitted projects, the job queue, verification runs (locally or as
//! Kubernetes pods), re-verification sweeps, and the signed, anchored log.

pub mod app;
pub mod check_run;
pub mod config;
pub mod declared;
pub mod dependency_base_capture;
pub mod dependency_trial;
pub mod health;
pub mod ingest;
pub mod kube;
pub mod lane;
pub mod library_replay;
pub mod metrics;
pub mod modules;
pub mod pair_group;
pub mod pisa;
pub mod private_dependencies;
pub mod publish;
pub mod refusal;
pub mod registry_packages;
pub mod registry_retry;
pub mod room;
pub mod signer;
pub mod slots;
pub mod step_memory;
pub mod sweep;
#[cfg(test)]
pub(crate) mod testing;
pub mod trust;
pub mod verify;
