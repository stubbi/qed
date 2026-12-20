//! The sealed record of one verification run: schema `qed.attestation/v3`.
//!
//! `attestation_sha256` is the SHA-256 of the canonical JSON (see [`crate::canonical`]) of the
//! record without that field. The log chains these digests; nothing else about a verification is
//! ever signed. The format is documented field by field in `docs/verification.md`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{self, CanonicalError};
pub use crate::library_basis::LibraryRecord;
pub use crate::library_replay::LibraryReplayRef;
use crate::run::{RunResult, StepRecord, StepVerdict};

pub const SCHEMA: &str = "qed.attestation/v3";

/// One input file of a run, read by QED before anything ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFile {
    /// `challenge` or `solution` for a pair; `source` for a project file QED read itself.
    pub role: String,
    /// The Lean module the file becomes, e.g. `Statements.S_x`.
    pub module: String,
    /// The path in the source repository, e.g. `statements/x.lean`.
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

/// A challenge and a solution checked against it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSubject {
    pub source: String,
    pub external_id: String,
    /// The repository and commit the files came from. Provenance only.
    pub origin: Option<Origin>,
    /// Challenge modules in build order, then the solution.
    pub inputs: Vec<InputFile>,
    /// The registered statement: its full name and the module that must declare it.
    pub target: String,
    pub target_module: String,
    /// The names the solution may declare its theorem under, in order of preference.
    pub candidates: Vec<String>,
}

/// A Lean project at a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSubject {
    pub source: String,
    pub external_id: String,
    pub repo: String,
    pub commit: String,
    /// The Lake project's directory inside the repository, when it is not the root. Left out of
    /// the canonical form when absent, so attestations of root projects keep their digests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Explicit comparator configurations, relative to the project directory. An empty set
    /// uses the default discovery rule and keeps the canonical shape of earlier attestations.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub comparators: BTreeSet<String>,
    /// The lean-toolchain file's content and the lake-manifest.json's SHA-256, as fetched (from
    /// the project's directory).
    pub toolchain_file: String,
    pub manifest_sha256: String,
}

/// A QED-native source revision, from which QED generated the Lake project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSubject {
    /// The source revision's identity, including its toolchain and optional citation.
    pub revision_sha256: String,
    pub toolchain: String,
    pub input: InputFile,
    pub lakefile_sha256: String,
    pub manifest_sha256: String,
}

/// A submitted export, checked without a build (ADR 0056; the run kind `export`). Only inputs: two
/// checks of the same export with the same request have the same subject digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSubject {
    /// The Lean module the export declares, as its header names it.
    pub module: String,
    /// The export as the client sent it (`sha256/<hex>` in the blob store).
    pub submitted: crate::export_check::Stored,
    /// QED's canonical form of the export's own declarations, which the counted kernels read.
    pub canonical: CanonicalExport,
    /// The source as the client sent it; shown to people, never read by a check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::export_check::Stored>,
    /// The library modules the header imports, by name.
    pub library_modules: Vec<String>,
    /// The registry modules the header imports, by hash.
    pub imports: Vec<crate::export_check::Import>,
    /// The library the export is checked against, taken as given (ADR 0058).
    pub library: ExportLibrary,
    /// What the request asks of the export: a pair's target, a challenge's statements, or nothing
    /// more than the module.
    pub asks: crate::export_check::Subject,
    /// The library constant's `closure_sha256` or the statement entry's `entry_sha256` that a pair's
    /// target resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_sha256: Option<String>,
    pub namespace: String,
    pub visibility: crate::export_check::Visibility,
}

/// QED's canonical form of a submitted export (`qed.canonical-export/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalExport {
    pub sha256: String,
    pub bytes: u64,
    pub form: String,
}

/// The library image a check of a submitted export rests on: its digest, the SHA-256 of its name
/// table, and the basis `given`, never a replay (ADR 0056, decision 5; ADR 0058).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportLibrary {
    pub image: String,
    pub name_table_sha256: String,
    pub basis: String,
}

/// The only basis of a check of a submitted export's library.
pub const LIBRARY_GIVEN: &str = "given";

/// How a check of a submitted export ran (ADR 0056, decisions 4, 10 and 12): what is not an input,
/// so not in the subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportCheckRecord {
    /// The check, as `export_checks.id`.
    pub check: String,
    /// Where the request came from: `rest`, `batch`, `mcp` or `cli`.
    pub via: String,
    /// The kernel time asked for: `check` (30 s of CPU per counted kernel) or `batch`.
    pub kernel_time: String,
    /// Every attempt of the counted kernels, in order; the last decided the run.
    pub attempts: Vec<ExportAttempt>,
    /// The advisory steps' mode: `full`, or `trimmed` while the backlog passed an hour.
    pub advisory: String,
    /// When the requester had the counted result: `at_seal` until the journal of ADR 0056
    /// decision 5 is built.
    pub counted_result: String,
    /// For a known-declarations run: each entry it reused, with the run and kernel results that
    /// accepted it. Left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reused: Vec<ReusedEntry>,
}

/// One attempt of a check's counted kernels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportAttempt {
    pub number: u8,
    /// `lane` (a warm slot) or `batch` (one-shot step pods).
    pub path: String,
    /// Why it ran on that path: `request`, `batch_item`, `no_slot`, `lane_fault` or
    /// `lane_time_limit`.
    pub why: String,
    /// The CPU each counted kernel could use, in seconds.
    pub cpu_limit_s: u64,
    pub kernels: Vec<ExportKernel>,
}

/// How one counted kernel of an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportKernel {
    /// The step's name, `kernel:<name>`.
    pub name: String,
    /// `accepted`, `rejected`, `time_limit` or `fault`.
    pub end: String,
    pub cpu_ms: u64,
    pub wall_ms: u64,
    /// The slot pool it ran in, on the lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// An entry a known-declarations run reused, and the counted kernel results that accepted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReusedEntry {
    pub entry_sha256: String,
    /// The verification whose counted kernels accepted it.
    pub verification: String,
    pub kernels: Vec<ReusedKernel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReusedKernel {
    pub kernel: String,
    pub binary_sha256: String,
    /// The `qed.kernel-build/v1` identity.
    pub kernel_build_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub repo: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    Pair(PairSubject),
    Project(ProjectSubject),
    Source(SourceSubject),
    Export(ExportSubject),
}

impl Subject {
    pub fn source(&self) -> &str {
        match self {
            Subject::Pair(p) => &p.source,
            Subject::Project(p) => &p.source,
            Subject::Source(_) => "native",
            Subject::Export(_) => "export",
        }
    }

    pub fn external_id(&self) -> &str {
        match self {
            Subject::Pair(p) => &p.external_id,
            Subject::Project(p) => &p.external_id,
            Subject::Source(s) => &s.revision_sha256,
            Subject::Export(e) => &e.canonical.sha256,
        }
    }

    /// SHA-256 of the canonical subject: two runs on the same inputs have the same subject digest.
    /// Witness runs are matched to QED's run by it.
    pub fn digest(&self) -> Result<String, CanonicalError> {
        canonical::sha256_of_serializable(self)
    }
}

/// A component of the run's environment, with what identifies it exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    /// `lean`, `lean4export`, `nanoda`, `con-leche`, …
    pub name: String,
    pub version: String,
    /// SHA-256 of the executable that ran.
    pub sha256: String,
    /// The toolchain it comes from, e.g. `leanprover/lean4:v4.36.0`.
    pub from: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentRecord {
    /// `<toolchain>-<8 hex of the package set>`, as `environments.id`.
    pub id: String,
    pub toolchain: String,
    pub lean_githash: String,
    /// Package name to git revision, e.g. `mathlib` to a commit.
    pub packages: BTreeMap<String, String>,
    /// Image role to image reference with digest.
    pub images: BTreeMap<String, String>,
    pub tools: Vec<Tool>,
    /// `qed-verify <version>`, and the SHA-256 of its binary.
    pub verifier: String,
    pub verifier_sha256: String,
    /// The kernel configuration this toolchain gets, by name (see `docs/verification.md`).
    pub kernel_profile: String,
    /// The library image QED takes as given, by digest, and the decision that does (ADR 0058).
    /// Left out in every other environment, so that earlier attestations keep their digests.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_library"
    )]
    pub library: Option<LibraryRecord>,
}

fn deserialize_library<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<LibraryRecord>, D::Error> {
    // The absent field is the ordinary form; an explicit null records no basis and is refused.
    LibraryRecord::deserialize(deserializer).map(Some)
}

/// An export file the run produced and checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRef {
    /// `challenge`, `solution` or `project`.
    pub role: String,
    pub sha256: String,
    pub bytes: u64,
    pub format_version: String,
    /// Declarations in the file (kernel records: inductive blocks count each type, constructor and recursor).
    pub declarations: u64,
    /// Where the file is kept, when it is kept (`sha256/<hex>` in the blob store).
    pub stored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarationsDigest {
    /// Declarations QED lists from this run.
    pub count: u64,
    /// SHA-256 of the canonical JSON array of `[name, kind, type_sha256, statement_sha256, axioms]`
    /// for every listed declaration, sorted by name. Equal digests mean equal listings.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub exports: Vec<ExportRef>,
    pub declarations: DeclarationsDigest,
    /// The toolchain's own constants (kernel primitives and Init) found identical to a reference
    /// export of the toolchain made by QED: how many were compared, and the reference's SHA-256.
    pub reference_constants: u64,
    pub reference_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub result: RunResult,
    /// Empty on a pass.
    pub reason: String,
    /// For a pair: `proof` or `disproof` (the theorem states the negation of the target).
    pub polarity: Option<String>,
    /// For a pair: the solution's theorem that was checked.
    pub theorem: Option<String>,
    /// For a pair: the registered statement.
    pub target: Option<String>,
    /// For a pair: the axioms the theorem depends on. For a project: the union over its theorems.
    pub axioms: Vec<String>,
    /// True when an axiom outside `propext`, `Classical.choice`, `Quot.sound` is used: the theorem
    /// is proved from those assumptions, not outright.
    pub conditional: bool,
    /// Each kernel's verdict, by step name.
    pub kernels: BTreeMap<String, StepVerdict>,
    /// For a project: each comparator configuration it compared, with every named theorem's
    /// result. Left out of the canonical form when empty, so earlier attestations keep their
    /// digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<Comparison>,
}

/// QED's statement check of one comparator configuration in a project run: each theorem the
/// configuration names must be a theorem of the solution module with the challenge module's
/// statement. `lake comparator`'s verdict on the same configuration is its own step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    /// The configuration's path inside the project's directory, and the SHA-256 of its bytes.
    pub config: String,
    pub config_sha256: String,
    pub challenge_module: String,
    pub solution_module: String,
    /// `ok` when every named theorem matched; `rejected` when one did not; `fault` when the check
    /// could not reach a verdict; `skipped` when an earlier step decided the run.
    pub verdict: StepVerdict,
    pub theorems: Vec<ComparedTheorem>,
}

/// One theorem a comparison named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparedTheorem {
    pub name: String,
    pub verdict: StepVerdict,
    /// Why it did not match; empty when it did.
    pub reason: String,
    /// The statement both modules state, when it matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    /// Who ran it: `qed` for QED's own run, `qed-second` for QED's second, separately placed run,
    /// or a witness key id. Only `qed` runs decide a verdict.
    pub runner: String,
    /// `qed` or `witness`.
    pub operated_by: String,
    pub run_id: String,
    pub started_at: String,
    pub finished_at: String,
    /// Where it ran: node name or host, for the reader. Not verified.
    pub host: String,
    pub limits: BTreeMap<String, u64>,
}

/// Counted evidence-capture step of an operator-selected private full-fresh base.
pub const DEPENDENCY_BASE_CAPTURE_STEP: &str = "capture:dependency-base";

/// Identity of the separately qualified private dependency evidence. The marker itself is not a
/// coverage or admission decision. A trusted recording intent must independently match it.
pub const RESEARCH_DEPENDENCY_SCHEMA: &str = "qed.research-dependency/v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchDependencyEvidence {
    pub schema: String,
    pub bundle_sha256: String,
    pub check_report_sha256: String,
}

impl ResearchDependencyEvidence {
    pub fn valid(&self) -> bool {
        self.schema == RESEARCH_DEPENDENCY_SCHEMA
            && crate::module::is_sha256(&self.bundle_sha256)
            && crate::module::is_sha256(&self.check_report_sha256)
    }
}

fn deserialize_research_dependency<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ResearchDependencyEvidence>, D::Error> {
    // The absent field is the ordinary form; an explicit null is not a research marker.
    ResearchDependencyEvidence::deserialize(deserializer).map(Some)
}

fn deserialize_library_replay<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<LibraryReplayRef>, D::Error> {
    // The absent field is the ordinary form; an explicit null names no replay and is refused.
    LibraryReplayRef::deserialize(deserializer).map(Some)
}

/// A sealed attestation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attestation {
    pub schema: String,
    pub subject: Subject,
    pub environment: EnvironmentRecord,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_research_dependency"
    )]
    pub research_dependency: Option<ResearchDependencyEvidence>,
    /// The passing replay of the library image's own modules that the run rests on (ADR 0048).
    /// Left out when the run names none, so that earlier attestations keep their digests.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_library_replay"
    )]
    pub library_replay: Option<LibraryReplayRef>,
    pub steps: Vec<StepRecord>,
    pub evidence: Evidence,
    pub claim: Claim,
    pub run: RunInfo,
    /// How a check of a submitted export ran (the run kind `export`). Left out of every other
    /// kind, so that earlier attestations keep their digests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_check: Option<ExportCheckRecord>,
    #[serde(default)]
    pub attestation_sha256: String,
}

impl Attestation {
    /// The digest of the record without its `attestation_sha256` field.
    pub fn compute_digest(&self) -> Result<String, CanonicalError> {
        let mut v =
            serde_json::to_value(self).map_err(|e| CanonicalError::Serialize(e.to_string()))?;
        if let Value::Object(map) = &mut v {
            map.remove("attestation_sha256");
        }
        canonical::sha256_of(&v)
    }

    /// Fill in `attestation_sha256`. The claim's result must be what the steps imply.
    pub fn seal(mut self) -> Result<Attestation, SealError> {
        let implied = RunResult::of_steps(&self.steps);
        if implied != self.claim.result {
            return Err(SealError::ResultMismatch {
                claimed: self.claim.result,
                implied,
            });
        }
        if self.schema != SCHEMA {
            return Err(SealError::Schema(self.schema));
        }
        if self
            .research_dependency
            .as_ref()
            .is_some_and(|e| !e.valid())
        {
            return Err(SealError::ResearchDependency);
        }
        if self.library_replay.as_ref().is_some_and(|r| !r.valid()) {
            return Err(SealError::LibraryReplay);
        }
        if !self.export_library_holds() {
            return Err(SealError::ExportLibrary);
        }
        if !self.library_well_formed() {
            return Err(SealError::Library);
        }
        self.attestation_sha256 = self.compute_digest()?;
        Ok(self)
    }

    /// For a check of a submitted export: its library is taken as given (ADR 0058), by an image
    /// pinned by digest in `environment.images.environment`, with the SHA-256 of its name table.
    /// The image comes from the mounted environment, never from the submission or the reader. True
    /// for every other kind.
    fn export_library_holds(&self) -> bool {
        let Subject::Export(s) = &self.subject else {
            return true;
        };
        s.library.basis == LIBRARY_GIVEN
            && crate::library_replay::image_sha256(&s.library.image).is_some()
            && crate::library_replay::is_sha256(&s.library.name_table_sha256)
            && self.environment.images.get("environment") == Some(&s.library.image)
    }

    /// True when the record's digest is the one it carries.
    pub fn check_seal(&self) -> bool {
        self.research_dependency
            .as_ref()
            .is_none_or(ResearchDependencyEvidence::valid)
            && self
                .library_replay
                .as_ref()
                .is_none_or(LibraryReplayRef::valid)
            && self.export_library_holds()
            && self.library_well_formed()
            && matches!(self.compute_digest(), Ok(d) if d == self.attestation_sha256)
    }

    /// The library the record takes as given, if any, is well formed and is the image the run
    /// mounted (`environment.images.environment`). Whether QED takes that image as given is the
    /// listing rule's question (`listing::library_given`), not the seal's: a record stays sealed
    /// when the table of given images changes.
    fn library_well_formed(&self) -> bool {
        self.environment.library.as_ref().is_none_or(|l| {
            l.valid() && self.environment.images.get("environment") == Some(&l.image)
        })
    }

    /// The canonical bytes of the sealed record, as stored and published.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, CanonicalError> {
        canonical::to_vec_of(self)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("the claim says {claimed:?} but the steps imply {implied:?}")]
    ResultMismatch {
        claimed: RunResult,
        implied: RunResult,
    },
    #[error("unknown schema {0}")]
    Schema(String),
    #[error("the research dependency evidence identity is invalid")]
    ResearchDependency,
    #[error("the library replay the run names is not well formed")]
    LibraryReplay,
    #[error(
        "the export check needs its mounted library image, pinned by digest and taken as given, and the SHA-256 of its name table"
    )]
    ExportLibrary,
    #[error("the library the run takes as given is not well formed, or not the image it mounted")]
    Library,
    #[error(transparent)]
    Canonical(#[from] CanonicalError),
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::run::{StepKind, StepRecord};

    /// [`sample`] as a check of a submitted export whose library is `image` and whose environment
    /// holds `env_image`.
    fn export_sample(image: &str, env_image: &str, basis: &str) -> Attestation {
        let mut a = sample();
        a.environment
            .images
            .insert("environment".into(), env_image.into());
        a.subject = Subject::Export(ExportSubject {
            module: "OMA.Solution".into(),
            submitted: crate::export_check::Stored {
                sha256: "a".repeat(64),
                bytes: 10,
            },
            canonical: CanonicalExport {
                sha256: "b".repeat(64),
                bytes: 9,
                form: "qed.canonical-export/v1".into(),
            },
            source: None,
            library_modules: vec!["Init".into()],
            imports: Vec::new(),
            library: ExportLibrary {
                image: image.into(),
                name_table_sha256: "c".repeat(64),
                basis: basis.into(),
            },
            asks: crate::export_check::Subject::Module,
            target_sha256: None,
            namespace: "n".into(),
            visibility: crate::export_check::Visibility::Private,
        });
        a
    }

    #[test]
    fn an_export_check_seals_only_on_its_environments_own_image_taken_as_given() {
        let pinned = format!("ghcr.io/stubbi/qed-env@sha256:{}", "e".repeat(64));
        let other = format!("ghcr.io/stubbi/qed-env@sha256:{}", "f".repeat(64));
        let sealed = export_sample(&pinned, &pinned, LIBRARY_GIVEN)
            .seal()
            .unwrap();
        assert!(sealed.check_seal());
        // The reader's or the client's image, not the environment's.
        assert!(matches!(
            export_sample(&other, &pinned, LIBRARY_GIVEN).seal(),
            Err(SealError::ExportLibrary)
        ));
        // A different role can hold another pinned image. It is not the library.
        let mut wrong_role = export_sample(&other, &pinned, LIBRARY_GIVEN);
        wrong_role
            .environment
            .images
            .insert("kernel".into(), other.clone());
        assert!(matches!(wrong_role.seal(), Err(SealError::ExportLibrary)));
        // Not pinned by digest.
        assert!(matches!(
            export_sample(
                "ghcr.io/stubbi/qed-env:latest",
                "ghcr.io/stubbi/qed-env:latest",
                LIBRARY_GIVEN
            )
            .seal(),
            Err(SealError::ExportLibrary)
        ));
        // Any other basis.
        assert!(matches!(
            export_sample(&pinned, &pinned, "replayed").seal(),
            Err(SealError::ExportLibrary)
        ));
        // A record whose digest was made again over another image does not check either.
        let mut changed = sealed.clone();
        if let Subject::Export(s) = &mut changed.subject {
            s.library.image = other.clone();
        }
        changed.attestation_sha256 = changed.compute_digest().unwrap();
        assert!(!changed.check_seal());
    }

    #[test]
    fn an_export_check_needs_the_sha256_of_the_library_name_table() {
        let pinned = format!("ghcr.io/stubbi/qed-env@sha256:{}", "e".repeat(64));
        for digest in [
            String::new(),
            "a".repeat(63),
            "g".repeat(64),
            "A".repeat(64),
        ] {
            let mut a = export_sample(&pinned, &pinned, LIBRARY_GIVEN);
            let Subject::Export(s) = &mut a.subject else {
                unreachable!()
            };
            s.library.name_table_sha256 = digest;
            assert!(matches!(a.clone().seal(), Err(SealError::ExportLibrary)));
            a.attestation_sha256 = a.compute_digest().unwrap();
            assert!(!a.check_seal());
        }
    }

    pub fn sample() -> Attestation {
        let step = StepRecord {
            idx: 0,
            name: "kernel:nanoda".into(),
            kind: StepKind::Kernel,
            command: vec!["nanoda_bin".into(), "config.json".into()],
            image: "local:abc".into(),
            sandbox: "bwrap".into(),
            started_at: "2026-12-02T10:00:00Z".into(),
            finished_at: "2026-12-02T10:00:01Z".into(),
            wall_ms: 1000,
            cpu_ms: 900,
            peak_memory_bytes: 1 << 20,
            exit_code: Some(0),
            signal: None,
            verdict: StepVerdict::Ok,
            counts: true,
            reason: String::new(),
            log: None,
            outputs: BTreeMap::new(),
        };
        Attestation {
            schema: SCHEMA.into(),
            research_dependency: None,
            library_replay: None,
            subject: Subject::Pair(PairSubject {
                source: "catalogue".into(),
                external_id: "x-1".into(),
                origin: None,
                inputs: vec![],
                target: "Cat.S_x.main".into(),
                target_module: "CatStatements.S_x".into(),
                candidates: vec!["Cat.solution".into()],
            }),
            environment: EnvironmentRecord {
                id: "v4.36.0-00000000".into(),
                toolchain: "leanprover/lean4:v4.36.0".into(),
                lean_githash: "611c117".into(),
                packages: BTreeMap::new(),
                images: BTreeMap::new(),
                tools: vec![],
                verifier: "qed-verify 0.1.0".into(),
                verifier_sha256: "00".into(),
                kernel_profile: "lean-4.36-six".into(),
                library: None,
            },
            steps: vec![step],
            evidence: Evidence {
                exports: vec![],
                declarations: DeclarationsDigest {
                    count: 0,
                    sha256: String::new(),
                },
                reference_constants: 0,
                reference_sha256: String::new(),
            },
            claim: Claim {
                result: RunResult::Pass,
                reason: String::new(),
                polarity: Some("proof".into()),
                theorem: Some("Cat.solution".into()),
                target: Some("Cat.S_x.main".into()),
                axioms: vec![],
                conditional: false,
                kernels: BTreeMap::new(),
                comparisons: vec![],
            },
            run: RunInfo {
                runner: "qed".into(),
                operated_by: "qed".into(),
                run_id: "r".into(),
                started_at: "2026-12-02T10:00:00Z".into(),
                finished_at: "2026-12-02T10:00:02Z".into(),
                host: "local".into(),
                limits: BTreeMap::new(),
            },
            export_check: None,
            attestation_sha256: String::new(),
        }
    }

    #[test]
    fn research_dependency_marker_is_sealed_without_changing_old_seals() {
        let ordinary = sample().seal().unwrap();
        let mut raw = serde_json::to_value(&ordinary).unwrap();
        assert!(raw.get("research_dependency").is_none());
        let old: Attestation = serde_json::from_value(raw.clone()).unwrap();
        assert!(old.check_seal());
        assert_eq!(
            old.canonical_bytes().unwrap(),
            ordinary.canonical_bytes().unwrap()
        );
        raw["research_dependency"] = serde_json::json!({
            "schema": "qed.research-dependency/v1",
            "bundle_sha256": "a".repeat(64),
            "check_report_sha256": "b".repeat(64),
        });
        let marked: Attestation = serde_json::from_value(raw).unwrap();
        assert!(!marked.check_seal(), "adding the marker changes the seal");
        let sealed = marked.seal().unwrap();
        assert!(sealed.check_seal());
        assert_ne!(sealed.attestation_sha256, ordinary.attestation_sha256);
        let mut raw = serde_json::to_value(&sealed).unwrap();
        raw.as_object_mut().unwrap().remove("research_dependency");
        let missing: Attestation = serde_json::from_value(raw).unwrap();
        assert!(!missing.check_seal());
    }

    #[test]
    fn research_dependency_marker_requires_exact_schema_and_digests() {
        for (schema, bundle, report) in [
            ("qed.research-dependency/v2", "a".repeat(64), "b".repeat(64)),
            ("qed.research-dependency/v1", "a".repeat(63), "b".repeat(64)),
            ("qed.research-dependency/v1", "a".repeat(64), "B".repeat(64)),
        ] {
            let mut raw = serde_json::to_value(sample()).unwrap();
            raw["research_dependency"] = serde_json::json!({
                "schema": schema, "bundle_sha256": bundle, "check_report_sha256": report,
            });
            let mut marked: Attestation = serde_json::from_value(raw).unwrap();
            marked.attestation_sha256 = marked.compute_digest().unwrap();
            assert!(!marked.check_seal());
            assert!(marked.seal().is_err());
        }
        let mut raw = serde_json::to_value(sample()).unwrap();
        raw["research_dependency"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Attestation>(raw.clone()).is_err());
        raw["research_dependency"] = serde_json::json!({
            "schema": "qed.research-dependency/v1", "bundle_sha256": "a".repeat(64),
            "check_report_sha256": "b".repeat(64), "unknown": true,
        });
        assert!(serde_json::from_value::<Attestation>(raw).is_err());
    }

    #[test]
    fn a_library_replay_is_sealed_without_changing_old_seals() {
        let ordinary = sample().seal().unwrap();
        let raw = serde_json::to_value(&ordinary).unwrap();
        assert!(raw.get("library_replay").is_none());
        let mut named = ordinary.clone();
        named.library_replay = Some(crate::library_replay::tests::set().reference().unwrap());
        let named = named.seal().unwrap();
        assert!(named.check_seal());
        assert_ne!(named.attestation_sha256, ordinary.attestation_sha256);
        let mut raw = serde_json::to_value(&named).unwrap();
        raw.as_object_mut().unwrap().remove("library_replay");
        let dropped: Attestation = serde_json::from_value(raw).unwrap();
        assert!(!dropped.check_seal(), "removing the replay breaks the seal");
    }

    #[test]
    fn a_library_replay_must_be_well_formed() {
        let mut bad = sample();
        let mut r = crate::library_replay::tests::set().reference().unwrap();
        r.set_sha256 = "short".into();
        bad.library_replay = Some(r);
        assert!(matches!(bad.clone().seal(), Err(SealError::LibraryReplay)));
        bad.attestation_sha256 = bad.compute_digest().unwrap();
        assert!(!bad.check_seal());
        let mut raw = serde_json::to_value(sample()).unwrap();
        raw["library_replay"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Attestation>(raw).is_err());
    }

    /// A library taken as given (ADR 0058) is part of the seal, and leaves every other record as
    /// it was.
    #[test]
    fn a_library_taken_as_given_is_sealed_without_changing_old_seals() {
        let ordinary = sample().seal().unwrap();
        let raw = serde_json::to_value(&ordinary).unwrap();
        assert!(raw["environment"].get("library").is_none());
        let image = crate::library_basis::tests::given_image();
        let mut given = ordinary.clone();
        given.environment.id = "v4.33.1-fc-9097e2f9".into();
        given
            .environment
            .images
            .insert("environment".into(), image.clone());
        let unnamed = given.clone().seal().unwrap();
        given.environment.library = LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
        let given = given.seal().unwrap();
        assert!(given.check_seal());
        assert_ne!(given.attestation_sha256, unnamed.attestation_sha256);
        let raw = serde_json::to_value(&given).unwrap();
        assert_eq!(raw["environment"]["library"]["basis"], "given");
        assert_eq!(raw["environment"]["library"]["image"], image.as_str());
        let mut dropped = raw.clone();
        dropped["environment"]
            .as_object_mut()
            .unwrap()
            .remove("library");
        let dropped: Attestation = serde_json::from_value(dropped).unwrap();
        assert!(
            !dropped.check_seal(),
            "removing the library breaks the seal"
        );
        let mut null = raw;
        null["environment"]["library"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<Attestation>(null).is_err());
    }

    /// The library a record takes as given must be the image the run mounted.
    #[test]
    fn a_library_taken_as_given_must_be_the_mounted_image() {
        let image = crate::library_basis::tests::given_image();
        let mut a = sample();
        a.environment.id = "v4.33.1-fc-9097e2f9".into();
        a.environment.library = LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
        assert!(matches!(a.clone().seal(), Err(SealError::Library)));
        a.environment
            .images
            .insert("environment".into(), image.replace("ab24", "ab25"));
        assert!(matches!(a.clone().seal(), Err(SealError::Library)));
        a.environment.images.insert("environment".into(), image);
        assert!(a.clone().seal().is_ok());
        if let Some(l) = a.environment.library.as_mut() {
            l.basis = crate::library_basis::Basis::Replayed;
        }
        assert!(matches!(a.seal(), Err(SealError::Library)));
    }

    #[test]
    fn seal_and_check() {
        let a = sample().seal().unwrap();
        assert_eq!(a.attestation_sha256.len(), 64);
        assert!(a.check_seal());
        let mut b = a.clone();
        b.claim.axioms.push("sorryAx".into());
        assert!(!b.check_seal());
    }

    #[test]
    fn a_project_subject_seals_the_explicit_comparator_set() -> anyhow::Result<()> {
        let legacy = serde_json::json!({
            "kind": "project", "source": "s", "external_id": "p", "repo": "https://github.com/o/p",
            "commit": "sha", "toolchain_file": "leanprover/lean4:v4.36.0", "manifest_sha256": "hash"
        });
        let implicit: Subject = serde_json::from_value(legacy.clone())?;
        assert_eq!(serde_json::to_value(&implicit)?, legacy);
        assert_eq!(
            implicit.digest()?,
            canonical::sha256_of_serializable(&legacy)?
        );

        let explicit = |paths| -> anyhow::Result<Subject> {
            let mut value = legacy.clone();
            value["comparators"] = serde_json::json!(paths);
            Ok(serde_json::from_value(value)?)
        };
        let a = explicit(vec!["z.json", "a.json", "z.json"])?;
        let b = explicit(vec!["a.json", "z.json"])?;
        assert_eq!(a.digest()?, b.digest()?);
        assert_eq!(
            serde_json::to_value(&a)?["comparators"],
            serde_json::json!(["a.json", "z.json"])
        );
        assert_ne!(a.digest()?, explicit(vec!["a.json"])?.digest()?);
        assert_ne!(
            implicit.digest()?,
            explicit(vec!["comparator.json"])?.digest()?
        );
        Ok(())
    }

    #[test]
    fn a_claim_that_contradicts_its_steps_cannot_be_sealed() {
        let mut a = sample();
        a.steps[0].verdict = StepVerdict::Rejected;
        assert!(matches!(a.seal(), Err(SealError::ResultMismatch { .. })));
    }

    /// A project at the repository's root has the canonical form it had before projects could sit
    /// in a directory, so its attestations keep their digests; the directory is part of the
    /// subject, so two directories of one commit are two subjects.
    #[test]
    fn a_projects_directory_is_part_of_its_subject() {
        let root = r#"{"kind":"project","source":"s","external_id":"https://github.com/o/r@c","repo":"https://github.com/o/r","commit":"c","toolchain_file":"t","manifest_sha256":"m"}"#;
        let s: Subject = serde_json::from_str(root).unwrap();
        assert_eq!(
            crate::canonical::to_vec_of(&s).unwrap(),
            crate::canonical::to_vec_of(&serde_json::from_str::<serde_json::Value>(root).unwrap())
                .unwrap()
        );
        let Subject::Project(p) = &s else {
            panic!("{s:?}")
        };
        let mut eth = p.clone();
        eth.path = Some("eth".into());
        let mut lattices = p.clone();
        lattices.path = Some("lattices".into());
        let digests: std::collections::BTreeSet<String> = [p.clone(), eth, lattices]
            .into_iter()
            .map(|p| Subject::Project(p).digest().unwrap())
            .collect();
        assert_eq!(digests.len(), 3);
    }

    /// A claim without comparisons has the canonical form it had before projects compared
    /// configurations; one with them carries every theorem's result.
    #[test]
    fn comparisons_are_left_out_when_there_are_none() {
        let a = sample().seal().unwrap();
        let text = String::from_utf8(a.canonical_bytes().unwrap()).unwrap();
        assert!(!text.contains("comparisons"), "{text}");
        let mut b = sample();
        b.claim.comparisons.push(Comparison {
            config: "comparator.json".into(),
            config_sha256: "00".into(),
            challenge_module: "Challenge".into(),
            solution_module: "Solution".into(),
            verdict: StepVerdict::Ok,
            theorems: vec![ComparedTheorem {
                name: "main".into(),
                verdict: StepVerdict::Ok,
                reason: String::new(),
                statement_sha256: Some("ab".into()),
            }],
        });
        let b = b.seal().unwrap();
        assert_ne!(a.attestation_sha256, b.attestation_sha256);
        let back: Attestation = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert!(back.check_seal());
        assert_eq!(back.claim.comparisons[0].theorems[0].name, "main");
    }

    #[test]
    fn the_digest_survives_a_round_trip_through_json() {
        let a = sample().seal().unwrap();
        let text = serde_json::to_string_pretty(&a).unwrap();
        let back: Attestation = serde_json::from_str(&text).unwrap();
        assert!(back.check_seal());
        assert_eq!(back.attestation_sha256, a.attestation_sha256);
    }
}
