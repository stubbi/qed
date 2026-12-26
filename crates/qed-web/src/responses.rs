//! The JSON bodies of the REST API and the MCP tools, as types. Handlers serialize these, and the
//! OpenAPI document (`crate::openapi`) and the MCP output schemas (`crate::mcp`) are generated
//! from them, so a field cannot be sent without being described. `tests/openapi.rs` checks real
//! answers of a seeded server against the generated schemas.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

pub use crate::api::{TheoremItem, TheoremRef, VerificationRef};

/// The kernel verdicts QED records, as `qed_core::read::kernels::Verdict` serializes them.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum Verdict {
    /// The kernel checked the declarations and accepted them.
    Accepted,
    /// The kernel rejected a declaration.
    Rejected,
    /// The kernel does not support an axiom the declaration uses, such as `Lean.ofReduceBool`.
    Declined,
    /// The kernel ran and gave no verdict: a crash, or a time or memory limit.
    NoVerdict,
    /// The kernel was not run.
    NotRun,
}

/// A step's outcome, as `qed_core::read::runs::StepStatus` serializes it.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum StepStatus {
    Passed,
    Failed,
    Fault,
    Running,
    Queued,
    Skipped,
}

/// A page of theorems: a search, a list or a project's theorems.
#[derive(Serialize, JsonSchema)]
pub struct TheoremList {
    pub items: Vec<TheoremItem>,
    /// Matches ranked (at most 2,000) for a search; the project's or field's count for a list;
    /// null when QED cannot count cheaply.
    pub total: Option<i64>,
    /// True when more theorems match than were ranked. Add a word or a filter.
    pub total_is_lower_bound: bool,
    #[schemars(extend("enum" = ["relevance", "first_verified", "last_verified"]))]
    pub order: &'static str,
    /// `some words` when no theorem matched every word of the query; null without a query.
    #[schemars(extend("enum" = ["every word", "some words", null]))]
    pub matched: Option<&'static str>,
    /// When no theorem matched `q` as written: the query QED searched instead, with misspelt
    /// words corrected to words the registry uses. Null otherwise. `as_typed=true` turns this off.
    pub corrected_query: Option<String>,
    /// Pass back as `cursor`, with the same query and filters, for the next page. A cursor is a
    /// keyset position and stays valid as theorems are added.
    pub next_cursor: Option<String>,
    /// MCP only: what the listing means.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// What to offer while someone types a search.
#[derive(Serialize, JsonSchema)]
pub struct Suggestions {
    /// The text the suggestions are for, trimmed.
    pub q: String,
    /// Whole searches that complete q, best first: the week's popular searches, then words the
    /// registry uses, chosen so that each finds something.
    pub completions: Vec<Completion>,
    /// Theorems whose Lean name matches q: an exact name first, then names that start with q, then
    /// the most used. At most four.
    pub theorems: Vec<NameSuggestion>,
    /// Fields and areas whose names match q. At most two.
    pub fields: Vec<FieldSuggestion>,
    /// When q reads as a Lean statement: statement search for it.
    pub statement_search: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Completion {
    pub q: String,
    /// The search on the site.
    pub url: String,
}

#[derive(Serialize, JsonSchema)]
pub struct NameSuggestion {
    pub project: String,
    /// The project as pages show it: `owner/repo`, with the directory for a project inside one.
    pub project_name: String,
    pub name: String,
    #[schemars(extend("enum" = ["verified", "conditional"]))]
    pub status: String,
    /// Listed theorems whose latest declaration uses it.
    pub used_by: i64,
    /// The theorem's page.
    pub url: String,
}

#[derive(Serialize, JsonSchema)]
pub struct FieldSuggestion {
    pub id: &'static str,
    pub name: &'static str,
    /// The field's results on the site.
    pub url: String,
}

/// A theorem that matched a statement or a query, and how.
#[derive(Serialize, JsonSchema)]
pub struct MatchedItem {
    #[serde(flatten)]
    pub item: TheoremItem,
    /// How it matched. `statement_sha256` and `type_sha256` are exact. The others are candidates
    /// from the text: `same_shape` (the same text once names and notation are set aside),
    /// `similar_statement` (with `score`) and `negated_shape` (it reads as the negation of the statement given, or that statement as its
    /// negation). A candidate can state something else.
    #[serde(rename = "match")]
    #[schemars(extend("enum" = ["statement_sha256", "type_sha256", "same_shape", "similar_statement", "negated_shape"]))]
    pub how: &'static str,
    /// Text similarity from 0 to 1, for `similar_statement`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

/// What "has this been proved already?" answers.
#[derive(Serialize, JsonSchema)]
pub struct StatementMatches {
    /// In a few sentences: "Yes" for a hash match, "No exact match" when QED found only
    /// candidates from the text, "No match", or why the input could not be compared.
    pub answer: String,
    /// False when the input does not read as a Lean statement.
    pub parsed: bool,
    /// Theorems with the hash sent: an equal `statement_sha256` (the type and every definition it
    /// uses) or an equal `type_sha256` (the exported type). Empty when only text was sent.
    pub exact: Vec<MatchedItem>,
    /// Candidates: verified theorems with a similar statement, `same_shape` first, then by
    /// `score`. QED compared the text, not the types: read each statement before relying on it.
    pub similar: Vec<MatchedItem>,
    /// Candidates: verified theorems whose statement reads as the negation of the statement given,
    /// or whose statement it reads as negating (`match: negated_shape`). QED compared the text,
    /// not the types: read each statement before relying on it.
    pub negations: Vec<MatchedItem>,
    pub note: &'static str,
}

/// One kernel's verdict.
#[derive(Serialize, JsonSchema)]
pub struct KernelVerdict {
    pub name: String,
    #[schemars(with = "Verdict")]
    pub verdict: qed_core::read::kernels::Verdict,
    /// The word as recorded, such as `out_of_memory`.
    pub recorded: String,
    pub version: Option<String>,
    pub seconds: Option<f64>,
    /// Why it ended as it did, in the engine's words.
    pub reason: Option<String>,
    /// False for an advisory kernel: its verdict is recorded and did not decide the result.
    pub counts: bool,
}

impl KernelVerdict {
    pub fn of(k: &qed_core::read::kernels::KernelResult) -> KernelVerdict {
        KernelVerdict {
            name: k.name.clone(),
            verdict: k.verdict,
            recorded: k.recorded.clone(),
            version: k.version.clone(),
            seconds: k.seconds,
            reason: k.reason.clone(),
            counts: k.counts,
        }
    }
}

/// A kernel's verdict in a list of runs.
#[derive(Serialize, JsonSchema)]
pub struct KernelBrief {
    pub name: String,
    #[schemars(with = "Verdict")]
    pub verdict: qed_core::read::kernels::Verdict,
    pub counts: bool,
}

/// The run behind a theorem's status.
#[derive(Serialize, JsonSchema)]
pub struct VerificationSummary {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    pub url: String,
    pub api_url: String,
    pub result: Option<String>,
    pub finished_at: Option<String>,
    pub attestation_sha256: Option<String>,
    pub log_seq: Option<i64>,
    /// True for a development fixture.
    pub fixture: bool,
}

/// Where a run ran.
#[derive(Serialize, JsonSchema)]
pub struct Environment {
    pub id: Option<String>,
    pub toolchain: Option<String>,
    /// The packages the environment provides, by name and revision.
    pub packages: Option<Value>,
    pub image_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    /// What the library the run took as given rests on. Absent when the run took no library's
    /// compiled modules as given: an environment without a library, or kernels that check the
    /// library declarations a run uses in the run itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library: Option<Library>,
}

/// What the compiled library under a run's own modules rests on (ADR 0021, ADR 0048, ADR 0058).
/// The run's counted kernels replayed the run's own modules on top of it.
#[derive(Serialize, JsonSchema)]
pub struct Library {
    /// `given`: the run's sealed record says QED took this library image as given. Library
    /// constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
    /// build time; QED's counted kernels do not check them again (ADR 0058). When QED no longer
    /// takes the image as given, `note` says so. `replayed`: every counted kernel of the run also replayed
    /// every module of the image, in a replay QED holds (ADR 0048). `none`: neither, so the run's
    /// kernels count for nothing and its declarations are `unchecked` (ADR 0021).
    #[schemars(extend("enum" = ["given", "replayed", "none"]))]
    pub basis: &'static str,
    /// The library image, pinned by digest, when it is taken as given.
    pub image: Option<String>,
    /// The decision that takes it as given, as a path in QED's repository.
    pub decision: Option<String>,
    /// The SHA-256 of the replay set the run names, when QED holds it.
    pub replay_set_sha256: Option<String>,
    /// What this means, in one or two sentences.
    pub note: String,
}

/// A file of a pair in its repository.
#[derive(Serialize, JsonSchema)]
pub struct PairFile {
    pub path: String,
    pub url: Option<String>,
}

/// The statement and proof files of a pair read from a repository.
#[derive(Serialize, JsonSchema)]
pub struct PairFiles {
    pub statement: Option<PairFile>,
    pub proof: Option<PairFile>,
}

/// Who a repository credits for a pair, as it records it.
#[derive(Serialize, JsonSchema)]
pub struct Credit {
    pub as_recorded_by_repository: Value,
    pub note: &'static str,
}

/// A contributor a verification client reported for a published item.
#[derive(Serialize, JsonSchema)]
pub struct ReportedCredit {
    /// `github`, or the provider the client named.
    pub provider: String,
    /// As reported; a GitHub login in lower case.
    pub handle: String,
    /// The GitHub account, for a GitHub login.
    pub url: Option<String>,
    /// The QED account that claimed the login by signing in with it on GitHub.
    pub claimed_by_url: Option<String>,
    /// Who reported it: each verification client's name, once.
    pub reported_by: Vec<String>,
}

/// The repository and commit at which QED found a published item's files.
#[derive(Serialize, JsonSchema)]
pub struct PublishedFrom {
    pub repository: String,
    pub commit: String,
    /// The SPDX identifier of the licence QED recognised at the repository's root.
    pub licence: Option<String>,
    pub licence_url: Option<String>,
    /// The repository's notice file at that commit, as it reads.
    pub notice: Option<RepositoryNotice>,
    /// When QED read the repository at that commit.
    pub checked_at: Option<String>,
}

/// A repository's notice file.
#[derive(Serialize, JsonSchema)]
pub struct RepositoryNotice {
    pub path: String,
    pub text: String,
    pub url: Option<String>,
}

/// The repository QED built the theorem from: provenance, the same for every entry.
#[derive(Serialize, JsonSchema)]
pub struct Repository {
    /// `owner/name` as the repository's address gives it.
    pub name: String,
    pub url: Option<String>,
    /// The owner's page on QED, for a repository on GitHub.
    pub owner_url: Option<String>,
    pub homepage: Option<String>,
    pub licence: Option<String>,
}

/// Listed theorems that use this one.
#[derive(Serialize, JsonSchema)]
pub struct UsedBy {
    pub total: i64,
    pub total_is_lower_bound: bool,
    pub items: Vec<TheoremRef>,
}

/// One run of a theorem.
#[derive(Serialize, JsonSchema)]
pub struct TheoremRun {
    pub verification: VerificationRef,
    pub result: String,
    pub finished_at: String,
    pub toolchain: Option<String>,
    pub environment: Option<String>,
    pub log_seq: Option<i64>,
    pub fixture: bool,
    pub kernels: Vec<KernelBrief>,
}

/// One model's opinion of whether the Lean statement matches its authors' description.
#[derive(Serialize, JsonSchema)]
pub struct ModelReview {
    pub provider: String,
    pub model: String,
    pub model_version: String,
    pub prompt_version: String,
    pub date: String,
    #[schemars(extend("enum" = ["yes", "no", "unclear"]))]
    pub faithful: String,
    pub says: &'static str,
    pub summary: String,
    pub issues: Value,
}

/// Model reviews: opinions beside the status, never part of it (ADR 0001).
#[derive(Serialize, JsonSchema)]
pub struct ModelReviews {
    pub note: &'static str,
    /// Whether the reviews agree; null with fewer than two providers.
    pub agree: Option<bool>,
    pub items: Vec<ModelReview>,
}

/// One theorem with everything QED knows about it.
#[derive(Serialize, JsonSchema)]
pub struct TheoremRecord {
    pub project: String,
    pub name: String,
    /// `{project}/{name}`: the stable id of the theorem.
    pub slug: String,
    /// The theorem's page on the site, from its project's address and its name, such as
    /// `/leanprover-community/mathlib4/Nat.Prime.two_le`. `url` is this path on QED's origin, and
    /// `GET /api/v1/theorems/by-path` followed by this path returns the theorem.
    pub path: String,
    pub url: String,
    pub api_url: String,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked", "open"]))]
    pub status: String,
    /// The declaration as Lean checked it. For a disproof, the solution's theorem, which states
    /// the negation of `name`'s statement.
    pub statement: String,
    /// `disproof`: QED verified that the statement `name` refers to does not hold, and
    /// `statement` is its negation. Report it as "a disproof of {name}", never as {name} verified.
    /// `proof` (a pair) or null (a project's theorem): the record proves `statement`.
    #[schemars(extend("enum" = ["proof", "disproof", null]))]
    pub polarity: Option<String>,
    pub module: Option<String>,
    pub first_verified_at: Option<String>,
    /// When a run last listed it (verified or conditional). For a `failed` theorem this is the
    /// pass before the re-check that took it back; the run behind `status` is `verification`,
    /// with its date in `verification.finished_at`.
    pub last_verified_at: Option<String>,
    /// Counted kernels of the run behind `status` (`verification`) that accepted it, of
    /// `kernels`.
    pub kernels_accepted: usize,
    /// Kernels whose verdict counts for its Lean version; `kernel_verdicts` has each one, with
    /// `counts`.
    pub kernels: usize,
    /// Advisory kernels that also ran: recorded, never deciding.
    pub kernels_advisory: usize,
    pub nonstandard_axioms: Vec<String>,
    pub verification: Option<VerificationSummary>,
    pub listed: bool,
    /// One sentence to report: what QED verified and when, as search items give it.
    pub summary: String,
    pub note: String,
    /// The record's DOI once registered.
    pub doi: Option<String>,
    pub doi_url: Option<String>,
    pub model_reviews: ModelReviews,
    pub kind: String,
    pub type_sha256: Option<String>,
    pub statement_sha256: Option<String>,
    /// The first paragraph of the author's docstring: the author's words, not QED's.
    pub title: Option<String>,
    /// The author's docstring.
    pub docstring: Option<String>,
    pub docstring_is_authors: bool,
    /// The declaration's file, as a path from the repository's root (with the project's
    /// directory in front when the Lake project sits in one).
    pub file: Option<String>,
    pub line: Option<i32>,
    pub source_url: Option<String>,
    pub axioms: Vec<String>,
    pub kernel_verdicts: Vec<KernelVerdict>,
    pub environment: Environment,
    pub commit: Option<String>,
    pub pair_files: Option<PairFiles>,
    pub credit: Option<Credit>,
    /// Contributors a verification client reported when it published the item, with who reported
    /// them. QED did not check them, and they decide nothing about the verdict (ADR 0045).
    pub reported_credit: Vec<ReportedCredit>,
    /// Where QED confirmed a published item's files, byte for byte, before it published the
    /// item's verification (ADR 0045). Null for a theorem that was not published from a
    /// verification batch.
    pub published_from: Option<PublishedFrom>,
    pub repository: Repository,
    /// Every constant the statement and proof use.
    pub uses: Vec<String>,
    pub uses_listed: Vec<TheoremRef>,
    pub used_by: UsedBy,
    pub runs: Vec<TheoremRun>,
    /// Statement modules the latest run used instead of compiling them: an earlier run compiled
    /// each and its counted kernels accepted it. Later checks use the reused module if they run
    /// (ADR 0023).
    pub reused_modules: Vec<ReusedModule>,
    /// The SVG badge of the theorem's status.
    pub badge: String,
}

/// A module a run reused, and where it came from.
#[derive(Serialize, JsonSchema)]
pub struct ReusedModule {
    pub module: String,
    pub reused_from: ReusedFrom,
}

/// What a run checked.
#[derive(Serialize, JsonSchema)]
pub struct Subject {
    pub project: Option<String>,
    pub commit: Option<String>,
    pub candidate: Option<String>,
    pub kind: String,
}

/// One step of a run.
#[derive(Serialize, JsonSchema)]
pub struct Step {
    pub index: usize,
    pub key: String,
    pub name: String,
    #[schemars(with = "StepStatus")]
    pub status: qed_core::read::runs::StepStatus,
    pub exit_code: Option<i64>,
    pub seconds: Option<f64>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub image_digest: Option<String>,
    pub command: Option<String>,
    pub outputs: BTreeMap<String, String>,
    pub log_truncated: bool,
    pub log_sha256: Option<String>,
    pub log_url: String,
    /// For a build step that ran no build: the earlier run whose build compiled the module this
    /// run used. Later checks use the reused module if they run (ADR 0023).
    pub reused_from: Option<ReusedFrom>,
}

/// Where a run sits in the log.
#[derive(Serialize, JsonSchema)]
pub struct LogPosition {
    pub seq: Option<i64>,
    pub entry_sha256: Option<String>,
    pub prev: Option<String>,
}

/// A witness run compared with QED's.
#[derive(Serialize, JsonSchema)]
pub struct WitnessSummary {
    pub name: String,
    pub key_fingerprint: Option<String>,
    pub signature_valid: Option<bool>,
    pub qed_operated: bool,
    pub result: Option<String>,
    /// `agree`, `partial`, `disagree`, `different_subject` or `no_qed_run`.
    pub agreement: Option<String>,
}

/// One verification run.
#[derive(Serialize, JsonSchema)]
pub struct VerificationRecord {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    pub url: String,
    /// `running` while the run is under way (then `sealed` is false and `steps` grow as they
    /// start), `fault` for a run whose worker stopped before sealing it.
    #[schemars(extend("enum" = ["pass", "fail", "fault", "running"]))]
    pub result: String,
    pub reason: Option<String>,
    pub fixture: bool,
    pub started_at: String,
    /// For a run under way: when it last changed.
    pub finished_at: String,
    pub verifier: String,
    pub subject: Subject,
    pub environment: Environment,
    /// Each kernel's verdict. Empty until the run is sealed: while `result` is `running`, the
    /// `kernel:` entries in `steps` say how far each kernel has got.
    pub kernels: Vec<KernelVerdict>,
    pub steps: Vec<Step>,
    /// Declarations the run recorded.
    pub declarations: i64,
    pub attestation_sha256: String,
    pub attestation: Value,
    /// For a published batch item's public verification (ADR 0045): the record its log entry
    /// seals, which names this attestation by its SHA-256 and binds it to the repository and
    /// commit where QED found the same files. Null for any other verification.
    pub publication: Option<PublicationEvidence>,
    pub log: LogPosition,
    pub head: Option<LogHead>,
    pub witnesses: Vec<WitnessSummary>,
    /// Files QED keeps for this run: `spec.json` and `env.json` for a witness, and a submitted
    /// pair's `Challenge.lean` and `Solution.lean`. Empty until the run is sealed.
    pub files: Vec<RunFile>,
    /// False for a run QED has not sealed: it has no attestation, kernels or log entry yet.
    pub sealed: bool,
    /// For a run under way: ask again after this many seconds.
    pub poll_after_seconds: Option<i64>,
}

/// A file QED serves for a run.
#[derive(Serialize, JsonSchema)]
pub struct RunFile {
    pub name: String,
    pub url: String,
    pub about: &'static str,
}

/// A head's entry in Sigstore's Rekor.
#[derive(Serialize, JsonSchema)]
pub struct Rekor {
    pub log_index: i64,
    pub uuid: Option<String>,
    pub integrated_time: Option<i64>,
    pub url: String,
}

/// A signed head of the log.
#[derive(Serialize, JsonSchema)]
pub struct LogHead {
    pub seq: i64,
    pub head: String,
    /// The id of the key that signed it: `ed25519:` and 16 hex digits of the SHA-256 of the key.
    pub key_id: String,
    /// The 64-byte Ed25519 signature over `signed_message`, in base64.
    pub signature: String,
    /// The same signature in base64, for `base64 -d`. Equal to `signature`.
    pub signature_base64: String,
    pub signed_message: String,
    /// Whether the signature checks out against the key; null when this server does not know it.
    pub signature_valid: Option<bool>,
    pub created_at: Option<String>,
    pub rekor: Option<Rekor>,
    /// The PEM of the one key `key_id` names (`/log/keys/{key_id}.pem`).
    pub public_key_url: String,
}

/// One entry of the log.
#[derive(Serialize, JsonSchema)]
pub struct LogEntry {
    pub seq: i64,
    pub prev: String,
    /// The digest the entry seals: an attestation's SHA-256, or, where `seals` is `publication`,
    /// the SHA-256 of a publication record that names the attestation.
    pub attestation_sha256: String,
    #[schemars(extend("enum" = ["attestation", "publication"]))]
    pub seals: &'static str,
    pub entry_sha256: String,
    /// Null for a private run: the log holds its hashes only.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub verification_id: Option<Uuid>,
    pub result: String,
    pub logged_at: String,
    pub fixture: bool,
}

/// What the log entry of a published item's public verification seals.
#[derive(Serialize, JsonSchema)]
pub struct PublicationEvidence {
    /// The `qed.publication/v1` record: the attestation's SHA-256, the repository and commit,
    /// each file's path, role, git blob id and SHA-256, the licence and notice blob ids, and when
    /// QED read the repository.
    pub record: Value,
    /// The SHA-256 of the record's canonical JSON (RFC 8785): the entry's `attestation_sha256`.
    pub record_sha256: String,
}

/// Entries of the log, oldest first.
#[derive(Serialize, JsonSchema)]
pub struct LogEntryPage {
    pub entries: Vec<LogEntry>,
    /// Pass as `after` for the next page; null at the end.
    pub next_after: Option<i64>,
    /// How `entry_sha256` is computed.
    pub hash: &'static str,
}

/// A field or an area within one.
#[derive(Serialize, JsonSchema)]
pub struct Field {
    pub id: &'static str,
    pub name: &'static str,
    pub parent: Option<&'static str>,
    pub verified_theorems: i64,
    pub page: String,
}

#[derive(Serialize, JsonSchema)]
pub struct FieldList {
    pub items: Vec<Field>,
}

/// Where a Lean release stands, as `qed_core::read::toolchains::State` serializes it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainState {
    /// An environment serves it and it ran or was asked for in the window.
    Serving,
    /// Not served and wanted: enough accounts asked for it. QED adds wanted releases in the order
    /// they were asked for.
    Onboarding,
    /// Not served; at least one account old enough asked, and fewer than make it wanted.
    Requested,
    /// Served, with no run and no ask in the window.
    Dormant,
    /// Asked for, and not a release QED would serve.
    Unsupported,
}

/// A kernel of a toolchain's profile.
#[derive(Serialize, JsonSchema)]
pub struct KernelItem {
    pub name: String,
    pub version: String,
    /// `lean`, `nanoda`, `lean4lean` or `con`.
    pub family: Option<String>,
    /// Whether this kernel's verdict decides a run. A kernel that does not count is recorded and
    /// shown.
    pub counts: bool,
    /// Whether it is the toolchain's own kernel.
    pub own: bool,
}

/// A Lean release QED serves or was asked for.
#[derive(Serialize, JsonSchema)]
pub struct ToolchainItem {
    /// `leanprover/lean4:v4.36.0`
    pub toolchain: String,
    /// `v4.36.0`
    pub version: String,
    pub state: ToolchainState,
    /// Why QED does not serve it, for state unsupported.
    pub reason: Option<String>,
    pub kernel_profile: Option<String>,
    pub kernels: Vec<KernelItem>,
    /// Distinct accounts that asked within the window. An account counts when it is old enough.
    pub accounts_asking: i64,
    /// For state requested: how many more accounts make it wanted.
    pub accounts_needed: i64,
    /// Verified and conditional public theorems checked in this release.
    pub listed: i64,
    /// Date of the newest finished QED verification in this release (RFC 3339).
    pub last_run: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ToolchainList {
    pub toolchains: Vec<ToolchainItem>,
    /// Distinct accounts that make a release wanted.
    pub wanted_at_accounts: i64,
    /// Days back that a run or an ask counts.
    pub window_days: i64,
    /// An account counts when its identity is at least this many days old.
    pub min_account_age_days: i64,
}

/// A witness run QED stored and compared.
#[derive(Serialize, JsonSchema)]
pub struct WitnessPosted {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    /// `agree`, `partial`, `disagree`, `different_subject` or `no_qed_run`.
    pub agreement: Option<String>,
    pub compared_with: Option<VerificationRef>,
    pub detail: Value,
}

/// A step's log, a window of its lines (MCP `get_step_log`).
#[derive(Serialize, JsonSchema)]
pub struct StepLogPage {
    pub verification: VerificationRef,
    pub step: u64,
    pub start_line: usize,
    pub lines: usize,
    pub lines_total: usize,
    /// True when lines follow the window.
    pub more: bool,
    /// True when QED kept only part of the log when it sealed the run.
    pub cut_when_stored: bool,
    pub text: String,
}

/// A file of a run, as text (MCP `get_run_file`).
#[derive(Serialize, JsonSchema)]
pub struct RunFileText {
    pub verification: VerificationRef,
    pub name: String,
    pub text: String,
}

/// Counts the home page shows, as `qed_core::read::registry::Counts` serializes them.
#[derive(JsonSchema)]
#[allow(dead_code)]
pub struct Counts {
    pub verified: i64,
    pub conditional: i64,
    pub verifications: i64,
    pub log_entries: i64,
    pub pending_candidates: i64,
    pub has_fixtures: bool,
    pub counted_at: Option<String>,
}

/// Jobs by kind and state.
#[derive(Serialize, JsonSchema)]
pub struct JobCount {
    pub kind: String,
    pub state: String,
    pub count: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct Queue {
    pub jobs: Vec<JobCount>,
    pub oldest_queued: Option<String>,
    pub failed_last_day: i64,
    /// Queued verify jobs, by when they can be claimed. Jobs of every visibility, counted only.
    pub verify: VerifyQueue,
}

/// Queued verify jobs, by when they can be claimed.
#[derive(Serialize, JsonSchema)]
pub struct VerifyQueue {
    /// Due now: their time to run has passed. A worker claims one once it takes the job's cost
    /// class and the cluster has room for a run.
    pub ready: i64,
    /// Put back without using an attempt while QED's replay of the library of their environment
    /// was pending (ADR 0048). QED no longer replays library images (ADR 0058) and holds no new
    /// job; a worker that starts makes every job still held due, so this is 0 once one has.
    pub held: i64,
    /// Due later for another reason: the backoff after a fault or a failed attempt, or after the
    /// cluster had no room for the run.
    pub delayed: i64,
    /// The same counts for each cost class that has a queued verify job, by class.
    pub classes: Vec<VerifyClass>,
    /// The part of `ready` that a person waits for.
    pub interactive: InteractiveReady,
}

/// The verify jobs due now that a person waits for: course checks, and drafts sent from the
/// workspace, the API or the MCP server. They have a priority below zero; the rest is batch work,
/// which can be parked while these run. Checks of submitted exports are jobs of another kind and
/// are not counted here; `queue.jobs` counts them as `export_check`.
#[derive(Serialize, JsonSchema)]
pub struct InteractiveReady {
    pub ready: i64,
    /// Since when the oldest of them has been due, in RFC 3339: the later of its time to run and
    /// its creation. Null when none is ready.
    pub oldest_ready_since: Option<String>,
}

/// The queued verify jobs of one cost class.
#[derive(Serialize, JsonSchema)]
pub struct VerifyClass {
    #[schemars(extend("enum" = ["S", "M", "L", "XL"]))]
    pub cost_class: String,
    pub ready: i64,
    pub held: i64,
    pub delayed: i64,
    /// Since when the oldest ready job of the class has been due, in RFC 3339: the later of its
    /// time to run and its creation. Null when none is ready.
    pub oldest_ready_since: Option<String>,
}

/// Runs of every visibility, by how they ended. Counts and times only: no run is named.
#[derive(Serialize, JsonSchema)]
pub struct Runs {
    /// Runs that ended in the last hour.
    pub last_hour: RunCounts,
    /// Runs that ended in the last 24 hours.
    pub last_day: RunCounts,
    /// Runs under way now.
    pub running: i64,
    /// When the last run of any visibility ended with a pass, a fail or a fault, in RFC 3339;
    /// null when none has.
    pub last_finished_at: Option<String>,
}

/// Runs by how they ended. A private run's verdict is not counted on its own: the counts say
/// nothing of how a private batch went.
#[derive(Serialize, JsonSchema)]
pub struct RunCounts {
    /// Runs of every visibility that ended with a result: a pass, a fail or a fault.
    pub ended: i64,
    /// Public runs that passed.
    pub public_pass: i64,
    /// Public runs that failed.
    pub public_fail: i64,
    /// Runs of every visibility that ended without a verdict: a check that could not run. The job
    /// is tried again while it has attempts left, except after a refusal, a fault QED's input
    /// policy decided from the inputs alone, which is not tried again.
    pub fault: i64,
    /// Cut off without a result: its worker stopped or lost the job's lease, or put the job back.
    pub abandoned: i64,
}

/// Worker processes that started, as far as the last day's claims show. No table records a start,
/// so a worker counts from its first claim in the last day that still names it: each process takes
/// a new ID, and a job keeps the ID of the worker that completed it or runs it now. Only the last
/// day's claims are read, so a worker running since before the day counts in `last_day` too. A
/// claim that was put back or taken over loses the ID, so a worker whose every claim went that way
/// is not counted. A release that moves the worker or the verifier starts a new worker, so starts
/// are not a fault by themselves.
#[derive(Serialize, JsonSchema)]
pub struct WorkerStarts {
    pub last_hour: i64,
    pub last_day: i64,
    /// When each worker counted in `last_day` first claimed a job in the last day, in RFC 3339,
    /// newest first, at most 100.
    pub first_seen: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Worker {
    pub name: String,
    pub last_locked_at: String,
}

#[derive(Serialize, JsonSchema)]
pub struct StateCount {
    pub state: String,
    pub count: i64,
}

/// The state of the database, the queue and the attestation chain.
#[derive(Serialize, JsonSchema)]
pub struct Status {
    pub database: &'static str,
    #[schemars(with = "Counts")]
    pub counts: qed_core::read::registry::Counts,
    pub queue: Queue,
    pub workers: Vec<Worker>,
    pub runs: Runs,
    pub worker_starts: WorkerStarts,
    pub candidates: Vec<StateCount>,
    pub last_verification_at: Option<String>,
    pub verifications_last_day: i64,
    pub log_head: Option<LogHead>,
    pub fixtures: bool,
    /// The record of QED's replay of each library image's own modules, root by root (ADR 0048),
    /// by environment. QED no longer replays library images (ADR 0058): this is history, and
    /// nothing in it changes now. Where QED takes the image as given (`basis: given`), a run lists
    /// without a replay. Elsewhere only a run recorded with a sealed set of the replay counts its
    /// kernels. Empty when no library image was replayed.
    pub library_replays: Vec<LibraryReplay>,
    pub indexnow: IndexNow,
}

/// Theorem pages waiting to be sent to IndexNow. A page IndexNow refuses stays queued, so a small
/// `oldest_queued_seconds` while `enabled` means pages are being taken. Both counts are 0 while
/// `enabled` is false.
#[derive(Serialize, JsonSchema)]
pub struct IndexNow {
    /// Whether this site sends changed pages to IndexNow.
    pub enabled: bool,
    /// Theorems waiting, public or not, counted up to 100,000.
    pub queued: i64,
    /// How long the oldest has waited, in whole seconds; 0 when none waits.
    pub oldest_queued_seconds: i64,
}

/// The replay of one library image. A replay is keyed by the image and the kernels that replay
/// it; a new kernel profile replays every root again under a new key.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplay {
    /// The environment whose library image this is.
    pub environment: String,
    /// The image's digest, 64 hexadecimal digits.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub image_sha256: String,
    /// `given`: QED takes this image as given (ADR 0058). Runs on it count their kernels without
    /// a replay. `replayed`: QED does not; only a run recorded with a sealed set of this replay
    /// counts its kernels (ADR 0048), and since QED no longer replays images, no new run does.
    #[schemars(extend("enum" = ["given", "replayed"]))]
    pub basis: &'static str,
    /// What `basis` means for this image's runs, in one or two sentences.
    pub note: String,
    /// The key the image was last replayed under: the one whose newest root started last.
    pub current: LibraryReplayCurrent,
    /// Up to 3 keys before the current one, newest first.
    pub older: Vec<LibraryReplayKey>,
}

/// The current key of a library image's replay.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayCurrent {
    /// SHA-256 of `qed.library-replay-kernels/v1`: the kernel profile, the toolchain, the module
    /// check, each counted module kernel with the SHA-256 of its binary, and the version of QED's
    /// rules for a root.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub kernels_sha256: String,
    /// Roots by state. A root gets its row when a worker first claims it, so roots not claimed
    /// yet are not counted.
    pub roots: Vec<LibraryReplayStateCount>,
    /// True when QED sealed a set of passing roots that covers every module of the image under
    /// this key.
    pub sealed: bool,
    /// The SHA-256 of the first set sealed under this key, as a run's attestation names it in
    /// `library_replay.set_sha256`; null when none is sealed.
    pub set_sha256: Option<String>,
    /// When a root under this key last changed, in RFC 3339.
    pub updated_at: String,
    /// Up to 10 roots under this key that have not passed: fails, then faults, then roots
    /// waiting, then running ones, then roots split into halves, each the most recently updated
    /// first.
    pub not_passed: Vec<LibraryReplayRoot>,
    /// What the worker that replayed the image last planned for this key; null when it wrote none.
    pub plan: Option<LibraryReplayPlan>,
    /// Verify jobs of the environment still held for the replay (ADR 0048). A worker that starts
    /// makes them due (ADR 0058), so this is 0 once one has.
    pub held_jobs: i64,
}

/// What the worker planned for a library image under one key, and where the replay stood when it
/// last wrote the plan.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayPlan {
    /// pending: roots were left and the environment's verify jobs waited for the set. stalled:
    /// roots were left, but none ended for six hours, so the jobs ran without a set. stuck: a root
    /// faulted on each attempt and could not be split, so no set could be sealed under this key.
    /// failed: a root was rejected. sealed: a set covers the image. A plan that was not sealed
    /// when QED stopped replaying (ADR 0058) keeps the state it had.
    #[schemars(extend("enum" = ["pending", "stalled", "stuck", "failed", "sealed"]))]
    pub state: String,
    /// per-module or shared: how a root's targets share a kernel process.
    #[schemars(extend("enum" = ["per-module", "shared"]))]
    pub mode: String,
    /// The most modules the plan gives a root.
    pub modules_per_root: i32,
    /// Roots that run at once, each as a run of its own.
    pub runs: i32,
    /// The memory a root's steps ask for on its first, second and third attempt, in bytes.
    pub memory_bytes: Vec<i64>,
    /// The image's modules.
    pub modules: i32,
    /// Roots of the plan, with each split root replaced by its halves.
    pub roots: i32,
    /// Roots split into halves after they ran out of memory or time.
    pub split: i32,
    /// Roots that neither passed nor failed nor are stuck.
    pub left: i32,
    /// Up to 10 stuck roots, with why.
    pub stuck: Vec<LibraryReplayStuckRoot>,
    /// All stuck roots.
    pub stuck_count: i64,
    /// When the first root under this key got its row, in RFC 3339.
    pub started_at: Option<String>,
    /// When a root under this key last ended with a record, in RFC 3339.
    pub progress_at: Option<String>,
    /// When the worker last wrote the plan, in RFC 3339. It wrote it about once a minute while
    /// the replay ran.
    pub updated_at: String,
}

/// A root that faulted on each of its attempts and cannot be split.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayStuckRoot {
    pub root: String,
    pub why: String,
}

/// An earlier key of a library image's replay.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayKey {
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub kernels_sha256: String,
    pub roots: Vec<LibraryReplayStateCount>,
    /// When a root under this key last changed, in RFC 3339.
    pub updated_at: String,
}

/// Roots in one state.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayStateCount {
    /// running, waiting (for room, or after its run was cut off), pass, fail or fault.
    #[schemars(extend("enum" = ["running", "waiting", "pass", "fail", "fault"]))]
    pub state: String,
    pub count: i64,
}

/// A root of a library replay that has not passed.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayRoot {
    /// The root: a module with every module under it, `first..last` for consecutive such targets,
    /// or `=M` for a module checked to declare nothing.
    pub root: String,
    /// A fail is final and stops the replay. A fault is tried again after a backoff, up to 3
    /// attempts, with more memory each time. A root of several targets that ran out of memory or
    /// time is then split into halves; any other stays a fault, stuck, and no set can be sealed
    /// under this key.
    #[schemars(extend("enum" = ["running", "waiting", "fail", "fault"]))]
    pub state: String,
    /// Attempts used, of 3.
    pub attempts: i32,
    /// Runs of the root cut off without a record for a reason outside it: its worker stopped, or
    /// the cluster had no room for a step's retry with more memory. The first 40 use no attempt.
    pub interruptions: i32,
    /// Why the root ended or waits, as the worker recorded it; null while it runs. URLs are
    /// replaced with `<url>`, and a reason longer than 400 characters is cut and ends in `…`.
    pub reason: Option<String>,
    /// When the root's last run started, in RFC 3339.
    pub started_at: String,
    /// When that run ended with a record, in RFC 3339; null while the root runs or waits.
    pub finished_at: Option<String>,
    /// When the root last changed, in RFC 3339.
    pub updated_at: String,
    /// The modules the root replays.
    pub modules: i32,
    /// Times the root waited for room since its last record. Each wait doubles the one before,
    /// from one minute up to fifteen.
    pub room_waits: i32,
    /// When the root may run again, in RFC 3339.
    pub run_after: String,
    /// True when the root was split into two halves, which replace it in the plan.
    pub split: bool,
    /// Why the root stays a fault under this key, when the worker found it stuck; null otherwise.
    pub stuck: Option<String>,
    /// What the root's last record says of its steps; null before its first record.
    pub evidence: Option<LibraryReplayEvidence>,
}

/// What a root's last record says of its attempt: numbers and QED's own step names, no log.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayEvidence {
    /// The attempt the record is of.
    pub attempt: Option<u32>,
    /// per-module or shared.
    pub mode: Option<String>,
    /// The root's modules and kernel targets.
    pub modules: Option<u64>,
    pub targets: Option<u64>,
    /// The memory the attempt's steps asked for, in bytes; null in records before 19 Dec 2026.
    pub memory_bytes: Option<u64>,
    /// The memory a step asked for that the cluster had no room for, in bytes, when the root had
    /// no interruption left to wait with: the attempt ended as a fault for want of memory. Null
    /// otherwise.
    pub refused_memory_bytes: Option<u64>,
    /// The steps the cluster had no room for, by name; empty otherwise.
    pub refused_steps: Vec<String>,
    /// Each step that ran, in order.
    pub steps: Vec<LibraryReplayStep>,
}

/// One step of a root's attempt.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayStep {
    /// `check:library-parts`, `check:modules`, or `kernel:<name>` for a counted kernel.
    pub name: String,
    #[schemars(extend("enum" = ["ok", "rejected", "fault"]))]
    pub verdict: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub wall_ms: Option<u64>,
    /// The most resident memory measured, in bytes; null in the cluster, which measures none.
    pub peak_memory_bytes: Option<u64>,
    /// shared or per-module, for a kernel step.
    pub module_replay_mode: Option<String>,
    /// For a fault: memory (killed at its limit), exit_128 (the container runtime's code, which
    /// runsc 20261012.0 also gives a memory kill), or time (its time limit). Null otherwise.
    #[schemars(extend("enum" = ["memory", "exit_128", "time", null]))]
    pub resource: Option<String>,
    /// Each run of the step in the cluster, in order.
    pub runs: Vec<LibraryReplayStepRun>,
}

/// One run of a step in the cluster.
#[derive(Serialize, JsonSchema)]
pub struct LibraryReplayStepRun {
    /// The pod's memory limit, in bytes.
    pub memory_limit_bytes: u64,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub out_of_memory: Option<bool>,
    pub timed_out: Option<bool>,
    /// The container's own run time, in milliseconds.
    pub container_wall_ms: Option<u64>,
}

/// What went wrong with one field of a request.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FieldError {
    pub field: String,
    pub code: String,
    pub message: String,
    pub next: String,
}

/// An error.
#[derive(Serialize, JsonSchema)]
pub struct ErrorDetail {
    #[schemars(extend("enum" = ["bad_request", "not_found", "invalid", "not_supported", "rate_limited", "unavailable", "internal", "unknown_witness", "refused", "duplicate", "version_exists", "unavailable_release", "authentication_required", "invalid_body", "verification_changed", "unsupported_toolchain", "no_listable_theorems", "reused_verification"]))]
    pub code: String,
    /// What went wrong.
    pub message: String,
    /// What to do next.
    pub next: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<FieldError>>,
    /// Up to three names, slugs or parameters the caller may have meant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub did_you_mean: Option<Vec<Value>>,
}

/// Every error: `{"error": {"code", "message", "next"}}`.
#[derive(Serialize, JsonSchema)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

/// What this server was built from (`GET /api/v1/version`).
#[derive(JsonSchema)]
#[allow(dead_code)]
pub struct Version {
    pub version: String,
    pub commit: Option<String>,
    /// When the release was built, from its tag.
    pub built_at: Option<String>,
    pub tag: Option<String>,
    /// The images the deployment runs, by role.
    pub images: BTreeMap<String, String>,
}

/// A module record: a compiled Lean module that a QED run built in a sandbox and every counted
/// kernel of that run replayed (ADR 0023). A later run of the same source and imports in that
/// environment may reuse it. Later checks use the reused module if they run.
#[derive(Serialize, JsonSchema)]
pub struct ModuleRecord {
    /// SHA-256 of the canonical JSON (RFC 8785) of schema `qed.module-key/v1`, environment,
    /// environment_image, lean_sha256, module, source_sha256 and imports.
    pub key: String,
    /// The Lean module name.
    pub module: String,
    /// The environment id: the toolchain and the libraries it was compiled against.
    pub environment: String,
    /// The environment's library image by digest, or empty when the environment has none.
    pub environment_image: String,
    /// SHA-256 of the module's source file.
    pub source_sha256: String,
    /// SHA-256 of the lean binary that compiled it.
    pub lean_sha256: String,
    /// The compiled SHA-256 of each module the run compiled before it, in build order.
    pub imports: Vec<String>,
    /// What the kernels did, and nothing more. kernels_accepted: every counted kernel of the run
    /// replayed the module and accepted it, and they meet the kernel count of QED's listing rule.
    /// unchecked: they replayed it on top of a library whose record names neither QED's decision
    /// to take it as given (ADR 0058) nor a replay by the same kernels, or were fewer than the
    /// rule needs. Neither says anything of the axioms or
    /// sorry the module holds.
    #[schemars(extend("enum" = ["kernels_accepted", "unchecked"]))]
    pub status: String,
    pub compiled: CompiledModule,
    pub verification: ModuleVerification,
    /// public, or private: seen only by the verification client whose run recorded it.
    #[schemars(extend("enum" = ["public", "private"]))]
    pub visibility: String,
    /// What the record means, in a few sentences.
    pub note: String,
}

/// The compiled module's file.
#[derive(Serialize, JsonSchema)]
pub struct CompiledModule {
    /// SHA-256 of the file, as the run sealed it.
    pub sha256: String,
    pub bytes: i64,
    /// Where to download these exact bytes, including the record's verification id. The
    /// response's X-QED-SHA256 header repeats sha256.
    pub url: String,
}

/// The verification whose build compiled a module.
#[derive(Serialize, JsonSchema)]
pub struct ModuleVerification {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    /// pass, fail or fault: the run's own result. Its counted kernels accepted the module whatever
    /// the result, since a run can fail on its solution after that.
    #[schemars(extend("enum" = ["pass", "fail", "fault"]))]
    pub result: String,
    pub attestation_sha256: String,
    /// When the run finished, in RFC 3339: the date of the run behind the record.
    pub finished_at: String,
    /// The build step that compiled the module, such as build:challenge:Statements.S_1.
    pub step: String,
    /// The run's page, for a public run.
    pub url: Option<String>,
    /// The run's JSON: for a public run its verification, for a private batch run the batch
    /// item's evidence for this exact verification id, which the same credential reads.
    pub api_url: Option<String>,
}

/// The answer to "has QED compiled this module already?".
#[derive(Serialize, JsonSchema)]
pub struct ModuleMatch {
    /// One sentence that answers the question.
    pub answer: String,
    /// The module's key: the record's, or the one the inputs make when both lean_sha256 and
    /// environment_image were given.
    pub key: Option<String>,
    pub module: Option<ModuleRecord>,
}

/// A build step that used a module an earlier run compiled, instead of compiling it.
#[derive(Serialize, JsonSchema, Clone)]
pub struct ReusedFrom {
    /// The attestation of the earlier run, whose build step compiled the module.
    pub attestation_sha256: String,
    /// That run's verification, for links.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub verification: Option<Uuid>,
    /// Its page and JSON, when the earlier run is public.
    pub url: Option<String>,
    pub api_url: Option<String>,
}

/// A profile: a QED account, or a GitHub owner whose repositories QED verified. The text fields
/// are the owner's own words, never a verdict.
#[derive(Serialize, JsonSchema)]
pub struct Profile {
    /// The name in the profile's address, in lower case, as in `canonical_url`.
    pub handle: String,
    /// `account` for a QED account, `github_owner` for a GitHub owner. A GitHub owner may be
    /// claimed (`claimed`, `claimed_by`) and still answers as `github_owner`.
    #[schemars(extend("enum" = ["account", "github_owner"]))]
    pub kind: &'static str,
    /// The account's name, or the owner's login.
    pub display_name: String,
    /// Plain text, at most 160 characters; null when unset.
    pub biography: Option<String>,
    /// Plain text, at most 100 characters; null when unset.
    pub affiliation: Option<String>,
    /// Plain text, at most 60 characters; null when unset.
    pub location: Option<String>,
    /// One https address, at most 200 characters; null when unset.
    pub website: Option<String>,
    /// An ORCID iD with a valid check digit, as the owner entered it; null when unset.
    pub orcid: Option<String>,
    /// The GitHub login: the one the account signs in with, or the owner's.
    pub github: Option<String>,
    pub canonical_url: String,
    /// An absolute https address of the picture at 460 pixels; null when there is none.
    pub avatar_url: Option<String>,
    /// False for a GitHub owner nobody has claimed.
    pub claimed: bool,
    /// The handle of the QED account that claimed this GitHub owner; null for an account and for
    /// an unclaimed owner.
    pub claimed_by: Option<String>,
    /// When the account was created, RFC 3339; null for a GitHub owner.
    pub joined: Option<String>,
    pub followers: i64,
    /// Accounts this account follows; null for a GitHub owner.
    pub following: Option<i64>,
    /// Results QED verified with no conditions.
    pub verified: i64,
    /// Results QED verified that depend on assumptions beyond the standard axioms.
    pub conditional: i64,
    /// How many times other results use these.
    pub uses: i64,
    /// When QED last ran one of these projects; null before the first run.
    pub last_checked: Option<String>,
    /// Up to six results the account chose to show first, each with its status and the dates of
    /// its runs. Empty for a GitHub owner.
    pub pinned: Vec<TheoremItem>,
}

/// One entry of the feed.
#[derive(Serialize, JsonSchema)]
pub struct FeedEvent {
    #[schemars(extend("enum" = ["verified", "checked_again", "followed"]))]
    pub kind: &'static str,
    /// When it happened, RFC 3339.
    pub at: String,
    /// The event in one sentence.
    pub summary: String,
    /// The GitHub owner or account handle of the project; null for a follow and for a project
    /// that has no owner.
    pub owner: Option<String>,
    pub project: Option<String>,
    pub repo_url: Option<String>,
    /// `verified`: the day the results were first verified, `YYYY-MM-DD`.
    pub run_day: Option<String>,
    /// `verified`: how many results; exact up to 10,000.
    pub count: Option<i64>,
    /// `verified`: true when more than `count` results were verified, and `count` is 10,000.
    pub more_than: Option<bool>,
    /// `verified`: the newest results of the day, each with its status and the dates of its runs.
    pub first: Vec<TheoremItem>,
    /// `checked_again`: the run.
    pub verification: Option<VerificationRef>,
    /// `checked_again`: whether the run passed.
    pub passed: Option<bool>,
    pub toolchain: Option<String>,
    /// `followed`: the handle of the account that followed.
    pub by: Option<String>,
    /// `followed`: that account's profile.
    pub by_url: Option<String>,
}

/// A page of the feed, newest first.
#[derive(Serialize, JsonSchema)]
pub struct Feed {
    #[schemars(extend("enum" = ["following", "all", "you"]))]
    pub tab: &'static str,
    pub events: Vec<FeedEvent>,
    /// Pass as `after` for the next page; null on the last page. The text is opaque.
    pub next_cursor: Option<String>,
}

/// `GET /api/v1/account/limits`: the limits in force for the account the credential belongs to.
/// Every account is on the plan `default` and gets the same limits, unless QED's operator raised
/// one for it.
#[derive(Serialize, JsonSchema)]
pub struct AccountLimits {
    /// The account the credential belongs to.
    pub account: Uuid,
    /// The plan the account is on.
    pub plan: String,
    /// Whether the account holds a verification client grant. Only such an account can send
    /// verification batches, so the three batch limits apply to it alone. QED's operator grants
    /// access; raising a limit is a step of its own.
    pub batch_access: bool,
    pub limits: LimitValues,
}

/// Each limit by its name, whose last words are its unit.
#[derive(Serialize, JsonSchema)]
pub struct LimitValues {
    /// Requests to `/api/v1` with this account's QED access token or verification credential, a
    /// minute. They do not count against the address's reads.
    pub api_requests_per_minute: LimitValue,
    /// MCP requests with this account's credential, a minute.
    pub mcp_requests_per_minute: LimitValue,
    /// New drafts in the last hour, from the API, MCP and `/workspace`.
    pub drafts_per_hour: LimitValue,
    /// Verification batch items accepted in the last hour.
    pub batch_items_per_hour: LimitValue,
    /// Bytes of verification batch requests accepted in the last hour.
    pub batch_bytes_per_hour: LimitValue,
    /// Verification batch items queued or running at once.
    pub batch_items_in_flight: LimitValue,
    /// Check requests of submitted exports, a minute. Not counted yet.
    pub check_requests_per_minute: LimitValue,
    /// Checks of submitted exports in flight at once. Not counted yet.
    pub export_checks_in_flight: LimitValue,
    /// Kernel-CPU seconds past each counted kernel's first 30 s, a month, for checks that ask for
    /// more time. Not counted yet.
    pub kernel_seconds_past_30s_per_month: LimitValue,
    /// Bytes of exports uploaded in the last 24 hours. Not counted yet.
    pub upload_bytes_per_day: LimitValue,
}

/// One limit and what the account used of it.
#[derive(Serialize, JsonSchema)]
pub struct LimitValue {
    /// The limit in force. 0 means the action is refused for this account.
    pub limit: i64,
    /// `account` when QED's operator set this value for the account, `plan` when it is the
    /// plan's.
    pub from: LimitFrom,
    /// What the account used of it now; null where QED does not count it yet. A count a minute is
    /// that of the server process that answered. The others come from the database and hold across
    /// processes.
    pub used: Option<i64>,
}

/// Where a limit's value comes from.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitFrom {
    Plan,
    Account,
}
