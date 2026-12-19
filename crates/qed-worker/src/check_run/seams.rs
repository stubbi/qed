//! What a check of a submitted export needs from work on other branches, each behind a small
//! trait, with what production uses until that work lands (ADR 0056, Work 6):
//!
//! | Seam | Comes from | Production today |
//! | --- | --- | --- |
//! | [`Reader`] | the reader's delta mode and the name table (Work 3, `feat/export-delta`) | [`NoReader`]: every check ends `fault` |
//! | [`Kernels`] on the lane | slots (Work 4, `feat/kernel-slots`) | [`NoSlots`]: every check takes the batch path |
//! | [`super::steps::ExportInput`] | the kernels' export input (Work 4, `feat/kernel-export-input`) | `NoExportInput`: every kernel faults |
//! | [`Registry`] | registry entries (Work 5, `feat/registry-entries`) | [`NoRegistry`]: nothing is known, nothing recorded |
//! | [`Reuse`] | #325's table (`feat/identical-input-cache`) | [`NoReuse`]: nothing is answered from it |
//! | [`Advisory`] | closure exports (Work 12) | [`NoAdvisory`]: no advisory step |
//! | [`CountedJournal`] | ADR 0053 for tier runs (ADR 0055, Work 6) | [`WaitForSeal`]: the answer waits for the seal |
//!
//! None of it runs while `QED_EXPORT_CHECKS` names no environment, the default.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qed_core::attestation::{DeclarationsDigest, ReusedEntry};
use qed_core::export_check::Request;
use qed_core::export_check::rules::{AdvisoryMode, Ended, Limit};
use qed_core::run::StepRecord;
use qed_verify::pipeline::Observer;
use uuid::Uuid;

/// What QED's reader made of a submitted export: its canonical form, which the counted kernels
/// read, and the trusted analysis of decisions 2 to 4.
#[derive(Debug, Clone)]
pub struct Read {
    /// The canonical export (`qed.canonical-export/v1`), written in the run's directory.
    pub canonical: PathBuf,
    pub canonical_sha256: String,
    pub canonical_bytes: u64,
    pub form: String,
    /// The library modules the header imports, by name.
    pub library_modules: Vec<String>,
    /// The library image's digest and its name table's SHA-256.
    pub image: String,
    pub name_table_sha256: String,
    /// The library constant's `closure_sha256` or the statement entry's `entry_sha256` that a
    /// pair's target resolved to.
    pub target_sha256: Option<String>,
    /// The submission's own declarations, in the canonical export's order.
    pub declarations: Vec<Declared>,
    pub digest: DeclarationsDigest,
    /// What the analysis claims of the submission: the theorem, its polarity and axioms.
    pub claim: ReadClaim,
    /// The analysis as a step: `analyze`, counted. `Rejected` when the submission does not state
    /// what the request asks (the target's statement differs, a forbidden axiom): the run fails
    /// without a kernel.
    pub step: StepRecord,
}

/// One of the submission's own declarations, as the reader resolved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub kind: String,
    pub statement_sha256: String,
    pub closure_sha256: String,
    /// Its key as a registry entry (`qed.entry/v1`).
    pub entry_sha256: String,
    pub axioms: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadClaim {
    pub theorem: Option<String>,
    pub polarity: Option<String>,
    pub target: Option<String>,
    pub axioms: Vec<String>,
    pub conditional: bool,
}

/// Why the reader made nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The export is not one QED reads: `name_unresolved`, `forbidden_declaration` and the other
    /// codes of decisions 2 and 3. The check ends `refused` without a run.
    Refused {
        code: String,
        message: String,
        next_step: String,
    },
    /// The reader could not reach a decision. The check ends `fault` without a run.
    Fault(String),
}

#[async_trait]
pub trait Reader: Send + Sync {
    /// Read `export`, the submitted bytes already checked against the request, for `request`, and
    /// write the canonical export under `work`.
    async fn read(&self, request: &Request, export: &Path, work: &Path) -> Result<Read, ReadError>;
}

/// Production's reader until the delta reader lands.
pub struct NoReader;

#[async_trait]
impl Reader for NoReader {
    async fn read(&self, _: &Request, _: &Path, _: &Path) -> Result<Read, ReadError> {
        Err(ReadError::Fault(
            "this worker has no reader for delta exports yet (ADR 0056, Work 3)".into(),
        ))
    }
}

/// One attempt's counted kernels.
pub struct KernelJob<'a> {
    pub request: &'a Request,
    pub read: &'a Read,
    /// The CPU each counted kernel may use.
    pub limit: Limit,
    /// The run's directory, `<work root>/qed-run-<run id>`.
    pub work: &'a Path,
    /// The index of the first kernel step.
    pub first_idx: u32,
    pub observer: &'a dyn Observer,
    /// While the claim's lease may not have run out (ADR 0053, decision 10).
    pub fence: Option<crate::kube::Fence>,
}

/// How one counted kernel ran.
#[derive(Debug, Clone)]
pub struct KernelRun {
    /// Its step, `kernel:<name>`. The checker sets the verdict from [`Ended`] by decision 4's rule.
    pub step: StepRecord,
    pub ended: Ended,
    /// The slot pool it ran in, on the lane.
    pub slot: Option<String>,
    /// How long a generic slot took to finalize the submission's closure after its lease.
    pub finalize: Option<std::time::Duration>,
}

/// The counted kernels on one path: warm slots on the lane, step pods on the batch path.
#[async_trait]
pub trait Kernels: Send + Sync {
    /// Whether an attempt could start now: a slot free for the request's closure, or room in the
    /// lane for a cold one (decision 5).
    async fn ready(&self, request: &Request) -> bool;
    /// Run each counted kernel once, each with `job.limit` of CPU.
    async fn run(&self, job: KernelJob<'_>) -> Vec<KernelRun>;
    /// Release what the path holds for the run in `work` once its attempts are over.
    async fn finish(&self, _work: &Path) {}
}

/// Production's lane until slots land: no slot is ever ready, so every check takes the batch
/// path (decision 12).
pub struct NoSlots;

#[async_trait]
impl Kernels for NoSlots {
    async fn ready(&self, _: &Request) -> bool {
        false
    }
    async fn run(&self, _: KernelJob<'_>) -> Vec<KernelRun> {
        Vec::new()
    }
}

/// Registry entries (decision 6).
#[async_trait]
pub trait Registry: Send + Sync {
    /// The entries that every new declaration of `read` already is, in the request's scope, each
    /// with the counted kernel results that accepted it; `None` unless all of them are.
    async fn known(
        &self,
        request: &Request,
        read: &Read,
    ) -> anyhow::Result<Option<Vec<ReusedEntry>>>;
    /// After a sealed run whose counted kernels accepted every declaration: record its registry
    /// module and entries, or for a known-declarations run bind its names to the entries it reused.
    async fn record(
        &self,
        request: &Request,
        read: &Read,
        verification: Uuid,
        kernels: &[KernelRun],
    ) -> anyhow::Result<()>;
}

/// Production's registry until entries land.
pub struct NoRegistry;

#[async_trait]
impl Registry for NoRegistry {
    async fn known(&self, _: &Request, _: &Read) -> anyhow::Result<Option<Vec<ReusedEntry>>> {
        Ok(None)
    }
    async fn record(&self, _: &Request, _: &Read, _: Uuid, _: &[KernelRun]) -> anyhow::Result<()> {
        Ok(())
    }
}

/// An earlier sealed run that answers a repeated request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub verification_id: Uuid,
    pub result: String,
}

/// #325's table, keyed for this kind by `export_check::reuse::spec_sha256` and the name table.
#[async_trait]
pub trait Reuse: Send + Sync {
    async fn lookup(
        &self,
        owner: Uuid,
        spec_sha256: &str,
        name_table_sha256: &str,
    ) -> anyhow::Result<Option<Hit>>;
    async fn record(
        &self,
        owner: Uuid,
        spec_sha256: &str,
        name_table_sha256: &str,
        verification: Uuid,
    ) -> anyhow::Result<()>;
}

/// Production's table until #325 lands.
pub struct NoReuse;

#[async_trait]
impl Reuse for NoReuse {
    async fn lookup(&self, _: Uuid, _: &str, _: &str) -> anyhow::Result<Option<Hit>> {
        Ok(None)
    }
    async fn record(&self, _: Uuid, _: &str, _: &str, _: Uuid) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The advisory kernels and the comparator, on a closure export trusted code assembles (decision
/// 5), each with 30 s of CPU, before the run is sealed and listed (decision 10).
#[async_trait]
pub trait Advisory: Send + Sync {
    /// Steps that do not count (`counts: false`), from `first_idx`.
    async fn run(
        &self,
        request: &Request,
        read: &Read,
        mode: AdvisoryMode,
        limit: Limit,
        first_idx: u32,
        observer: &dyn Observer,
    ) -> Vec<StepRecord>;
}

/// Production's advisory steps until closure exports land: none.
pub struct NoAdvisory;

#[async_trait]
impl Advisory for NoAdvisory {
    async fn run(
        &self,
        _: &Request,
        _: &Read,
        _: AdvisoryMode,
        _: Limit,
        _: u32,
        _: &dyn Observer,
    ) -> Vec<StepRecord> {
        Vec::new()
    }
}

/// When the requester may have the counted result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// At the seal: the check's end is its answer.
    AtSeal,
    /// Now: the counted steps are journaled, and a worker that stops after answering is recovered
    /// from the journal (decision 5, "The answer before the seal").
    Journaled,
}

impl Answer {
    pub fn as_str(self) -> &'static str {
        match self {
            Answer::AtSeal => "at_seal",
            Answer::Journaled => "journaled",
        }
    }
}

/// The journal of a check's counted steps (decision 5).
#[async_trait]
pub trait CountedJournal: Send + Sync {
    async fn journal(
        &self,
        check: Uuid,
        run: Uuid,
        kernels: &[KernelRun],
    ) -> anyhow::Result<Answer>;
}

/// Production's journal until ADR 0053 covers tier runs: nothing is journaled and the answer waits
/// for the seal.
pub struct WaitForSeal;

#[async_trait]
impl CountedJournal for WaitForSeal {
    async fn journal(&self, _: Uuid, _: Uuid, _: &[KernelRun]) -> anyhow::Result<Answer> {
        Ok(Answer::AtSeal)
    }
}
