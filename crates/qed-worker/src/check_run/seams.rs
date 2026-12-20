//! What a check of a submitted export needs from work on other branches, each behind a small
//! trait, with what production uses until that work lands (ADR 0056, Work 6):
//!
//! | Seam | Comes from | Production today |
//! | --- | --- | --- |
//! | [`Reader`] | the reader's delta mode and the name table (Work 3, `feat/export-delta`) | [`NoReader`]: every check ends `fault` |
//! | [`Kernels`] on the lane | slots (Work 4, `feat/kernel-slots`) | [`NoSlots`]: every check takes the batch path |
//! | [`super::steps::ExportInput`] | the kernels' export input (Work 4, `feat/kernel-export-input`) | `NoExportInput`: every kernel faults |
//! | [`super::steps::PodCluster`] | the attach stream to bare pods (Work 4, `feat/kernel-slots`), and an admission rule for kernel pods in stubbi/cloud | `NoPods`: every kernel faults, no pod is made |
//! | [`Registry`] | registry entries (Work 5, `feat/registry-entries`) | [`NoRegistry`]: nothing is known, nothing recorded |
//! | [`Reuse`] | #325's table (`feat/identical-input-cache`) | [`NoReuse`]: nothing is answered from it |
//! | [`Advisory`] | closure exports (Work 12) | [`NoAdvisory`]: one advisory step that faults, and the record says `none` |
//! | [`CountedJournal`] | ADR 0053 for tier runs (ADR 0055, Work 6) | [`WaitForSeal`]: the answer waits for the seal |
//! | [`Given`] | ADR 0058's table of images taken as given (`feat/library-given`, #343) | [`NoneGiven`]: every check is refused with `library_not_given` |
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
    /// The library image the reader resolved names against, as it reports it. The attestation
    /// names the mounted environment's image instead; the reader's must be the same.
    pub image: String,
    /// The SHA-256 of the image's name table.
    pub name_table_sha256: String,
    /// The library constant's `closure_sha256` or the statement entry's `entry_sha256` that a
    /// pair's target resolved to.
    pub target_sha256: Option<String>,
    /// The submission's own declarations, in the canonical export's order.
    pub declarations: Vec<Declared>,
    pub digest: DeclarationsDigest,
    /// What the analysis claims of the submission: the theorem, its polarity and axioms.
    pub claim: ReadClaim,
    /// The analysis as a step: `analyze`. The checker counts it whatever the reader says.
    /// `Rejected` when the submission does not state what the request asks (the target's
    /// statement differs): the run fails without a kernel.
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
    /// The run's directory on the worker, `<work root>/qed-kernels-<run id>`: never a run volume.
    pub work: &'a Path,
    /// The run, which names its kernel pods.
    pub run: uuid::Uuid,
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

/// What one attempt's path did.
#[derive(Debug, Clone, Default)]
pub struct Attempted {
    /// Each kernel it reported. The checker matches them to the environment's counted kernels
    /// (`rules::matched`): one it did not report, or reported twice, is a fault.
    pub runs: Vec<KernelRun>,
    /// The cluster had no room for a kernel: nothing of the attempt is judged, and the check's job
    /// waits for room (`jobs::wait_for_room`) instead of ending in a fault.
    pub no_room: Option<crate::room::NoRoom>,
}

impl From<Vec<KernelRun>> for Attempted {
    fn from(runs: Vec<KernelRun>) -> Attempted {
        Attempted {
            runs,
            no_room: None,
        }
    }
}

/// The counted kernels on one path: warm slots on the lane, step pods on the batch path.
#[async_trait]
pub trait Kernels: Send + Sync {
    /// Whether an attempt could start now: a slot free for the request's closure, or room in the
    /// lane for a cold one (decision 5).
    async fn ready(&self, request: &Request) -> bool;
    /// Run each counted kernel once, each with `job.limit` of CPU.
    async fn run(&self, job: KernelJob<'_>) -> Attempted;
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
    async fn run(&self, _: KernelJob<'_>) -> Attempted {
        Attempted::default()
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

/// What the advisory steps did.
#[derive(Debug, Clone)]
pub struct Advised {
    /// The mode they ran in (`full` or `trimmed`), or `none` when none ran: the attestation's
    /// `export_check.advisory`.
    pub mode: String,
    /// Steps that do not count (`counts: false`).
    pub steps: Vec<StepRecord>,
}

/// The advisory kernels and the comparator, on a closure export trusted code assembles (decision
/// 5), each with 30 s of CPU, before the run is sealed and listed (decision 10).
#[async_trait]
pub trait Advisory: Send + Sync {
    /// Run them in `mode`, from `first_idx`.
    async fn run(
        &self,
        request: &Request,
        read: &Read,
        mode: AdvisoryMode,
        limit: Limit,
        first_idx: u32,
        observer: &dyn Observer,
    ) -> Advised;
}

/// Production's advisory steps until closure exports land: one step, `advisory:none`, that faults
/// and does not count, so the record says that no advisory kernel ran and its mode is `none`.
pub struct NoAdvisory;

/// The name of [`NoAdvisory`]'s step.
pub const NO_ADVISORY_STEP: &str = "advisory:none";

#[async_trait]
impl Advisory for NoAdvisory {
    async fn run(
        &self,
        _: &Request,
        _: &Read,
        _: AdvisoryMode,
        _: Limit,
        first_idx: u32,
        observer: &dyn Observer,
    ) -> Advised {
        let at = super::steps::now();
        let step = StepRecord {
            idx: first_idx,
            name: NO_ADVISORY_STEP.into(),
            kind: qed_core::run::StepKind::Kernel,
            command: Vec::new(),
            image: String::new(),
            sandbox: String::new(),
            started_at: at.clone(),
            finished_at: at,
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: None,
            signal: None,
            verdict: qed_core::run::StepVerdict::Fault,
            counts: false,
            reason: "this worker has no advisory kernels for checks of submitted exports yet \
                     (ADR 0056, Work 12)"
                .into(),
            log: None,
            outputs: Default::default(),
        };
        observer
            .step_started(first_idx, NO_ADVISORY_STEP, step.kind, &[])
            .await;
        observer.step_finished(&step).await;
        Advised {
            mode: "none".into(),
            steps: vec![step],
        }
    }
}

/// ADR 0058's table of the library images QED takes as given, by environment and image digest.
pub trait Given: Send + Sync {
    /// Whether QED takes `image` (a reference pinned by digest) as given in `environment`.
    fn given(&self, environment: &str, image: &str) -> bool;
}

/// Production's table until ADR 0058's lands on main (`library_basis::GIVEN`, #343): no image is
/// taken as given for this kind, so every check is refused with `library_not_given` and no run of
/// this kind is sealed on an image the table does not name.
pub struct NoneGiven;

impl Given for NoneGiven {
    fn given(&self, _: &str, _: &str) -> bool {
        false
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
