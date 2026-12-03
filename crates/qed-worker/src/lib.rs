//! QED's worker: ingest adapters, the job queue, verification runs (locally or as Kubernetes pods),
//! re-verification sweeps, and the signed, anchored log.

pub mod app;
pub mod backfill;
pub mod config;
pub mod ingest;
pub mod kube;
pub mod metrics;
pub mod migrate;
pub mod pisa;
pub mod signer;
pub mod sweep;
pub mod trust;
pub mod verify;
