//! The JSON bodies of the REST API and the MCP tools, as types. Handlers serialize these, and the
//! OpenAPI document (`crate::openapi`) and the MCP output schemas (`crate::mcp`) are generated
//! from them, so a field cannot be sent without being described. `tests/openapi.rs` checks real
//! answers of a seeded server against the generated schemas.
//!
//! Records mark which fields `fields=` always keeps and which `detail: concise` sends
//! (`crate::select`). A new field of a record needs no other change to be selectable.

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
    /// Pass back as `cursor`, with the same query and filters, for the next page. A cursor is a
    /// keyset position and stays valid as theorems are added.
    pub next_cursor: Option<String>,
    /// With a query, on the first page, on a server that runs a Lean checker: theorems found by
    /// meaning, with the same filters. Left out when the server has none (`GET /api/v1/status`,
    /// `pisa.status` "not configured").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similar_in_meaning: Option<Vec<MatchedItem>>,
    /// MCP only: what the listing means.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// A theorem that matched a statement or a query, and how.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "theorem"))]
pub struct MatchedItem {
    #[serde(flatten)]
    pub item: TheoremItem,
    /// How it matched.
    #[serde(rename = "match")]
    #[schemars(extend("enum" = ["statement_sha256", "type_sha256", "same_statement", "similar_statement", "similar_in_meaning", "negation"], "x-detail" = "always"))]
    pub how: &'static str,
    /// Text similarity from 0 to 1, for `similar_statement`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-detail" = "always"))]
    pub score: Option<f64>,
}

/// What "has this been proved already?" answers. `detail: concise` leaves out `note`.
#[derive(Serialize, JsonSchema)]
pub struct StatementMatches {
    /// Yes, Probably, Probably disproved, No match, or why the input could not be compared, in a
    /// few sentences.
    #[schemars(extend("x-detail" = "concise"))]
    pub answer: String,
    /// False when the input does not read as a Lean statement.
    #[schemars(extend("x-detail" = "concise"))]
    pub parsed: bool,
    #[schemars(extend("x-detail" = "concise"))]
    pub exact: Vec<MatchedItem>,
    #[schemars(extend("x-detail" = "concise"))]
    pub similar: Vec<MatchedItem>,
    /// Theorems QED verified that state the negation of this statement (`polarity: disproof` for
    /// a pair), or whose statement this one negates: the statement does not hold as written. Each
    /// has `match: negation`.
    #[schemars(extend("x-detail" = "concise"))]
    pub disproved: Vec<MatchedItem>,
    /// How QED matches.
    pub note: &'static str,
}

/// One answer per statement of `POST /api/v1/statements/find/batch` and MCP `find_statements`,
/// in the order asked.
#[derive(Serialize, JsonSchema)]
pub struct StatementBatch {
    pub items: Vec<StatementAnswer>,
}

/// What QED found for one statement, or why it could not look.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub enum StatementAnswer {
    Found(Box<StatementMatches>),
    Refused(ItemError),
}

/// One answer per reference of `POST /api/v1/theorems/batch` and MCP `get_theorems`, in the
/// order asked.
#[derive(Serialize, JsonSchema)]
pub struct TheoremBatch {
    pub items: Vec<TheoremAnswer>,
}

/// The record of one referenced theorem, or why QED has none.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub enum TheoremAnswer {
    Found(Box<TheoremRecord>),
    Refused(ItemError),
}

/// A batch's answer for one reference or statement QED could not read.
#[derive(Serialize, JsonSchema, Clone)]
pub struct ItemError {
    pub error: ErrorDetail,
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

/// The lines that put a listed theorem to use in another Lake project, as the theorem page shows
/// them. A line is null when QED cannot write it; `note` says why.
#[derive(Serialize, JsonSchema)]
pub struct UseIt {
    /// The Lake package name the project's lakefile declares at `commit`, as QED's reader found it
    /// in the run's sandbox. Null for a pair, for a run made before QED recorded it, and when QED
    /// could not read it from the lakefile. QED never guesses it.
    pub package: Option<String>,
    /// A `[[require]]` table for lakefile.toml with `name`, `git` and `rev`, pinned to `commit`.
    pub require_toml: Option<String>,
    /// The same for lakefile.lean: `require <package> from git "<repository>" @ "<commit>"`.
    pub require_lean: Option<String>,
    /// `lake update <package>`, quoted for a POSIX shell: it fetches the dependency once the
    /// lakefile requires it. Null when there is no `require` entry.
    pub update: Option<String>,
    /// `import <module>`: the module that declares the theorem.
    pub import: Option<String>,
    /// `#check @<name>`, which prints the statement once the module is imported.
    pub check: Option<String>,
    /// The line for your project's `lean-toolchain` file, to set before the dependency: the
    /// toolchain QED verified the project with, which is the line in the project's own
    /// `lean-toolchain`. Null for a pair.
    pub lean_toolchain: Option<String>,
    /// False for a challenge and solution pair: its files are not a library, and `pair_files` or
    /// the run's files hold them.
    pub library: bool,
    /// What to do with the lines, or why a line is null.
    pub note: String,
}

/// Who a repository credits for a pair, as it records it.
#[derive(Serialize, JsonSchema)]
pub struct Credit {
    pub as_recorded_by_repository: Value,
    pub note: &'static str,
}

/// The project a theorem belongs to.
#[derive(Serialize, JsonSchema)]
pub struct ProjectInfo {
    pub slug: String,
    pub name: String,
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub licence: Option<String>,
    pub url: String,
}

/// The source a project comes from.
#[derive(Serialize, JsonSchema)]
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    pub url: Option<String>,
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

/// A declaration's `deprecated` attribute, as the project's source wrote it: metadata about the
/// source. It decides no status. The project names `replacement` instead; it may state something
/// else, or not be listed: check its record (`replacement_url`) before you use it.
#[derive(Serialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Deprecation {
    /// The attribute's `since` text, as the source wrote it (usually a date).
    pub since: Option<String>,
    /// The name the attribute points to instead, as the source wrote it.
    pub replacement: Option<String>,
    /// The replacement's record, when QED lists it in the same project; null otherwise.
    pub replacement_url: Option<String>,
    /// Whether the listed replacement's type hash equals this theorem's: the same statement shape.
    /// Null when the replacement is not listed.
    pub same_type: Option<bool>,
}

impl Deprecation {
    pub fn of(
        st: &crate::state::AppState,
        d: &qed_core::read::theorems::Deprecated,
    ) -> Option<Deprecation> {
        d.get().map(|x| Deprecation {
            since: x.since,
            replacement: x.replacement,
            replacement_url: d
                .replacement_slug
                .as_deref()
                .map(|s| st.cfg.url(&crate::util::slug_path(s))),
            same_type: d.replacement_same_type,
        })
    }
}

/// A name the theorem had at an earlier commit, from a rename QED derived from its runs.
#[derive(Serialize, JsonSchema)]
pub struct FormerName {
    pub name: String,
    /// The commit that no longer declared the old name: the rename happened there.
    pub commit: Option<String>,
    pub renamed_at: String,
    /// What the old name's address does now: `redirects_here`, `redirects_elsewhere` (a later
    /// rename of the old name), `old_record` (no later rename carries its type to a listed theorem,
    /// so the address shows the old record), `listed` (QED lists the old name again) or
    /// `not_listed`.
    #[schemars(extend("enum" = ["redirects_here", "redirects_elsewhere", "old_record", "listed", "not_listed"]))]
    pub old_address: &'static str,
    /// The old record's version address, when the old name's address or this record shows
    /// another statement now.
    pub old_record_url: Option<String>,
}

/// A statement the name had at an earlier commit, with its version address.
#[derive(Serialize, JsonSchema)]
pub struct EarlierStatement {
    pub statement_sha256: String,
    /// The Lean statement as that run recorded it.
    pub statement: String,
    /// The listing rule's judgement of it in that run.
    #[schemars(extend("enum" = ["verified", "conditional"]))]
    pub status: String,
    pub url: String,
    pub api_url: String,
    /// The last run that listed it, and the commit it checked.
    pub verification: VerificationRef,
    pub last_verified_at: String,
    pub commit: Option<String>,
}

/// What a version record is: an earlier statement of `current`'s name.
#[derive(Serialize, JsonSchema)]
pub struct VersionOf {
    pub statement_sha256: String,
    /// The current record of the name, or of the name it continues under after a rename.
    pub current: TheoremRef,
    pub note: String,
}

/// The answer to a renamed theorem's address: the name the same type continues under. The REST
/// API answers 301 with this body and `Location` set to `to.api_url`.
#[derive(Serialize, JsonSchema)]
pub struct Moved {
    pub from: TheoremRef,
    pub to: TheoremRef,
    /// `to`'s status now, and when QED last ran it.
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked", "renamed"]))]
    pub to_status: String,
    pub to_last_verified_at: Option<String>,
    #[schemars(extend("enum" = ["renamed"]))]
    pub reason: &'static str,
    pub note: String,
}

/// A rename QED derived from recorded runs: a commit that descends from the one `from` was listed
/// at no longer declared it, and exactly one theorem of its run has the same type: `to`.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "rename"))]
pub struct Rename {
    #[schemars(extend("x-detail" = "concise"))]
    pub project: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub from: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub to: String,
    pub from_url: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub to_url: String,
    pub type_sha256: String,
    pub from_statement_sha256: Option<String>,
    pub to_statement_sha256: Option<String>,
    /// The commit `from` was last listed at, and the commit of the run that showed the rename.
    pub from_commit: Option<String>,
    pub commit: Option<String>,
    pub verification: VerificationRef,
    /// The log position of that run: the list's order, and what `after` takes.
    #[schemars(extend("x-detail" = "always"))]
    pub log_seq: i64,
    /// When the run was recorded.
    #[schemars(extend("x-detail" = "always"))]
    pub recorded_at: String,
    /// A later failed run of the same commit in the same environment took the run back: the rename
    /// no longer counts.
    #[schemars(extend("x-detail" = "always"))]
    pub taken_back: bool,
    /// True while this is the rename `from_url` follows: the old name rests on this rename's run
    /// and it was not taken back. The address leads to `to_url`, or along later renames with the
    /// same type to the listed theorem they carry it to; when no later rename carries it to a listed
    /// theorem, it shows the old record. GET `from_url` for where it leads now. False once taken back, once QED lists `from`
    /// again, or once a later rename of `from` replaces this one.
    #[schemars(extend("x-detail" = "concise"))]
    pub redirects: bool,
}

/// Renames in log order.
#[derive(Serialize, JsonSchema)]
pub struct RenameList {
    pub items: Vec<Rename>,
    /// Pass back as `cursor` for the next page; null on the last one.
    pub next_cursor: Option<String>,
    /// Where this answer ends, on every page: keep it, and pass it as `cursor` later to read only
    /// the renames after it. It names the last item (its log position and its id), so a run whose
    /// renames span pages is never cut; on an empty page it is the place the request started from.
    /// Null only when the list is empty and the request named no place.
    pub resume_cursor: Option<String>,
    pub note: &'static str,
}

/// One theorem with everything QED knows about it.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "theorem"))]
pub struct TheoremRecord {
    #[schemars(extend("x-detail" = "concise"))]
    pub project: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub name: String,
    /// `{project}/{name}`: the stable id of the theorem.
    pub slug: String,
    /// The theorem's page.
    #[schemars(extend("x-detail" = "concise"))]
    pub url: String,
    pub api_url: String,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked", "renamed"], "x-detail" = "always"))]
    pub status: String,
    /// When the run behind `status` finished: `verification.finished_at`. Null while no run has
    /// finished.
    #[schemars(extend("x-detail" = "always"))]
    pub checked_at: Option<String>,
    /// The declaration as Lean checked it. For a disproof, the solution's theorem, which states
    /// the negation of `name`'s statement.
    #[schemars(extend("x-detail" = "concise"))]
    pub statement: String,
    /// `disproof`: QED verified that the statement `name` refers to does not hold, and
    /// `statement` is its negation. Report it as "a disproof of {name}", never as {name} verified.
    /// `proof` (a pair) or null (a project's theorem): the record proves `statement`.
    #[schemars(extend("enum" = ["proof", "disproof", null], "x-detail" = "always"))]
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
    /// Axioms beyond propext, Classical.choice and Quot.sound.
    #[schemars(extend("x-detail" = "concise"))]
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
    /// The author's title.
    pub title: Option<String>,
    /// The author's docstring.
    pub docstring: Option<String>,
    pub docstring_is_authors: bool,
    pub file: Option<String>,
    pub line: Option<i32>,
    pub source_url: Option<String>,
    pub axioms: Vec<String>,
    pub kernel_verdicts: Vec<KernelVerdict>,
    pub environment: Environment,
    pub commit: Option<String>,
    pub pair_files: Option<PairFiles>,
    /// How to depend on the theorem from another Lake project, pinned to `commit`. Null when the
    /// theorem is not listed; an earlier statement's record (`version` set) has the lines for its
    /// own run's commit.
    #[serde(rename = "use")]
    pub use_it: Option<UseIt>,
    pub credit: Option<Credit>,
    pub project_info: ProjectInfo,
    pub source: SourceInfo,
    /// Every constant the statement and proof use.
    pub uses: Vec<String>,
    pub uses_listed: Vec<TheoremRef>,
    pub used_by: UsedBy,
    pub runs: Vec<TheoremRun>,
    /// The SVG badge of the theorem's current status, also on an earlier statement's record.
    pub badge: String,
    /// The project's own `deprecated` attribute on the declaration; null when it has none.
    #[schemars(extend("x-detail" = "concise"))]
    pub deprecated: Option<Deprecation>,
    /// Names the theorem had at earlier commits, newest first, at most 10.
    pub former_names: Vec<FormerName>,
    /// True when it had more former names than `former_names` holds.
    pub former_names_truncated: bool,
    /// Statements the name had at earlier commits, each with its version address, newest first,
    /// at most 10.
    pub earlier_statements: Vec<EarlierStatement>,
    /// True when it had more earlier statements than `earlier_statements` holds.
    pub earlier_statements_truncated: bool,
    /// Set when this record is an earlier statement (a version address); null for the current one.
    /// Sent whatever `fields` or `detail` names, since it says whose status `status` is.
    #[schemars(extend("x-detail" = "always"))]
    pub version: Option<VersionOf>,
    /// The renamed theorem a request named, whose record this is now: set by MCP and by batches,
    /// which have no redirect; null otherwise. Sent whatever `fields` or `detail` names, since it
    /// says why `name` is not the name asked for.
    #[schemars(extend("x-detail" = "always"))]
    pub redirected_from: Option<TheoremRef>,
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
#[schemars(extend("x-record" = "verification"))]
pub struct VerificationRecord {
    #[schemars(with = "String", extend("format" = "uuid", "x-detail" = "concise"))]
    pub id: Uuid,
    /// The run's page.
    #[schemars(extend("x-detail" = "concise"))]
    pub url: String,
    /// `running` while the run is under way (then `sealed` is false and `steps` grow as they
    /// start), `fault` for a run whose worker stopped before sealing it.
    #[schemars(extend("enum" = ["pass", "fail", "fault", "running"], "x-detail" = "always"))]
    pub result: String,
    /// Why it ended as it did, such as the step that failed.
    #[schemars(extend("x-detail" = "concise"))]
    pub reason: Option<String>,
    pub fixture: bool,
    pub started_at: String,
    /// For a run under way: when it last changed.
    #[schemars(extend("x-detail" = "always"))]
    pub finished_at: String,
    pub verifier: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub subject: Subject,
    pub environment: Environment,
    #[schemars(extend("x-detail" = "concise"))]
    pub kernels: Vec<KernelVerdict>,
    pub steps: Vec<Step>,
    /// Declarations the run recorded.
    pub declarations: i64,
    pub attestation_sha256: String,
    pub attestation: Value,
    pub log: LogPosition,
    pub head: Option<LogHead>,
    pub witnesses: Vec<WitnessSummary>,
    /// Files QED keeps for this run: `spec.json` and `env.json` for a witness, and a submitted
    /// pair's `Challenge.lean` and `Solution.lean`. Empty until the run is sealed.
    pub files: Vec<RunFile>,
    /// False for a run QED has not sealed: it has no attestation, kernels or log entry yet.
    #[schemars(extend("x-detail" = "concise"))]
    pub sealed: bool,
    /// For a run under way: ask again after this many seconds.
    #[schemars(extend("x-detail" = "concise"))]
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
#[schemars(extend("x-record" = "log entry"))]
pub struct LogEntry {
    pub seq: i64,
    pub prev: String,
    pub attestation_sha256: String,
    pub entry_sha256: String,
    /// Null for a private run: the log holds its hashes only.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub verification_id: Option<Uuid>,
    /// The result of the run the entry seals.
    #[schemars(extend("x-detail" = "always"))]
    pub result: String,
    #[schemars(extend("x-detail" = "always"))]
    pub logged_at: String,
    pub fixture: bool,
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

/// Candidates of a source by state.
#[derive(Serialize, JsonSchema)]
pub struct CandidateCounts {
    pub total: i64,
    pub waiting: i64,
    pub verified: i64,
    pub not_passed: i64,
}

/// A source QED reads candidates from.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "source"))]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: Option<String>,
    pub licence: Option<String>,
    pub description: Option<String>,
    pub verified_theorems: i64,
    pub projects: i64,
    pub candidates: CandidateCounts,
    pub last_verified_at: Option<String>,
    pub page: String,
}

#[derive(Serialize, JsonSchema)]
pub struct SourceList {
    pub items: Vec<Source>,
}

/// A project with verified theorems.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "project"))]
pub struct Project {
    #[schemars(extend("x-detail" = "concise"))]
    pub slug: String,
    #[schemars(extend("x-detail" = "concise"))]
    pub name: String,
    /// The id of its source.
    pub source: String,
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub licence: Option<String>,
    pub description: Option<String>,
    #[schemars(extend("x-detail" = "concise"))]
    pub verified_theorems: i64,
    #[schemars(extend("x-detail" = "concise"))]
    pub conditional: i64,
    pub latest_commit: Option<String>,
    pub latest_toolchain: Option<String>,
    #[schemars(extend("x-detail" = "concise"))]
    pub last_verified_at: Option<String>,
    /// The project's page.
    #[schemars(extend("x-detail" = "concise"))]
    pub page: String,
    /// Its theorems over the API.
    pub theorems_url: String,
}

#[derive(Serialize, JsonSchema)]
pub struct ProjectList {
    pub items: Vec<Project>,
}

/// A field or an area within one.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "field or area"))]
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

/// A submission QED queued, or found already queued.
#[derive(Serialize, JsonSchema)]
pub struct SubmissionCreated {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub submission_id: Uuid,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub candidate_id: Uuid,
    pub state: String,
    pub already_submitted: bool,
    pub status_url: String,
    pub api_url: String,
    pub next: &'static str,
}

/// A run of a submission.
#[derive(Serialize, JsonSchema)]
pub struct SubmissionRun {
    pub verification: VerificationRef,
    pub result: String,
    pub reason: Option<String>,
    pub finished_at: String,
}

/// A theorem a submission's run checked, with its status.
#[derive(Serialize, JsonSchema)]
pub struct CheckedTheorem {
    #[serde(flatten)]
    pub theorem: TheoremRef,
    #[schemars(extend("enum" = ["verified", "conditional", "failed", "pending", "incomplete", "unchecked", "renamed"]))]
    pub status: String,
    /// When the run behind `status` finished.
    pub checked_at: String,
    /// Why it is not listed; null when it is.
    pub reason: Option<&'static str>,
}

/// Where a submission stands. `fields` always keeps `state` and `finished`, what a caller that
/// polls needs; each theorem it names carries its status and the date of the run behind it.
#[derive(Serialize, JsonSchema)]
#[schemars(extend("x-record" = "submission"))]
pub struct Submission {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    pub via: String,
    pub created_at: String,
    pub kind: Option<String>,
    #[schemars(extend("x-detail" = "always"))]
    pub state: Option<String>,
    #[schemars(extend("x-detail" = "concise"))]
    pub reason: Option<String>,
    /// True once QED has a result; stop polling then.
    #[schemars(extend("x-detail" = "always"))]
    pub finished: bool,
    /// Its place in the queue while it waits.
    #[schemars(extend("x-detail" = "concise"))]
    pub queue_position: Option<i64>,
    /// When not finished: ask again after this many seconds.
    #[schemars(extend("x-detail" = "concise"))]
    pub poll_after_seconds: Option<i64>,
    /// Finished runs, newest first.
    pub runs: Vec<SubmissionRun>,
    /// The run under way, while there is one. `get_verification` (or its `api_url`) gives its
    /// steps so far with `sealed: false`, and `get_step_log` each step's output.
    #[schemars(extend("x-detail" = "concise"))]
    pub running: Option<VerificationRef>,
    #[schemars(extend("x-detail" = "concise"))]
    pub listed: Vec<CheckedTheorem>,
    #[schemars(extend("x-detail" = "concise"))]
    pub not_listed: Vec<CheckedTheorem>,
    pub status_url: String,
}

/// PISA's check result, with QED's note.
#[derive(Serialize, JsonSchema)]
pub struct CheckAnswer {
    #[serde(flatten)]
    pub result: serde_json::Map<String, Value>,
    pub note: &'static str,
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
    pub projects: i64,
    pub sources: i64,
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

/// The state of the database, PISA, the queue and the log.
#[derive(Serialize, JsonSchema)]
pub struct Status {
    pub database: &'static str,
    pub pisa: crate::pisa::PisaHealth,
    #[schemars(with = "Counts")]
    pub counts: qed_core::read::registry::Counts,
    pub queue: Queue,
    pub workers: Vec<Worker>,
    pub candidates: Vec<StateCount>,
    pub last_verification_at: Option<String>,
    pub verifications_last_day: i64,
    pub log_head: Option<LogHead>,
    pub fixtures: bool,
}

/// What went wrong with one field of a request.
#[derive(Serialize, JsonSchema, Clone)]
pub struct FieldError {
    pub field: String,
    pub code: String,
    pub message: String,
    pub next: String,
}

/// An error.
#[derive(Serialize, JsonSchema, Clone)]
pub struct ErrorDetail {
    #[schemars(extend("enum" = ["bad_request", "not_found", "method_not_allowed", "invalid", "not_supported", "rate_limited", "unavailable", "internal", "unknown_witness", "refused", "duplicate", "not_available"]))]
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

crate::selectable!(
    TheoremItem,
    MatchedItem,
    TheoremRecord,
    StatementMatches,
    VerificationRecord,
    Project,
    Source,
    Field,
    LogEntry,
    Submission,
    Rename,
);
