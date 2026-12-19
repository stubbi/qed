//! The interfaces check-only intake (ADR 0056, Work 7) calls, and the doubles its tests use.
//!
//! Intake owns the request, its limits, the cap of checks in flight per account and the `queued`
//! state with its deadline (`db::checks`). Two parts it calls are built on other branches:
//!
//! - [`CheckRuns`], the run kind of Work 6 (branch `feat/check-run`): it starts the run of an
//!   admitted check, on the lane or on the batch path, and says when runs end. Everything from
//!   the reader to the seal is its own: the 30 s kernel limit, the opt-in and its budget, the
//!   defect gate, the refusals of decisions 2 to 4.
//! - [`Registry`], registry entries and modules of Work 5 (branch `feat/registry-entries`): the
//!   registry modules a check imports, as its account may see them, with the sizes their
//!   closures recorded, so that intake refuses a closure over decision 1's limit before any work.
//!
//! Until those land, the site runs with [`Unavailable`] for both, and `QED_EXPORT_CHECKS` stays
//! off: a site that names an environment there without them keeps the kind off and says so.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

use async_trait::async_trait;
use qed_source::check::{CheckRequest, Closure, ExportSummary};
use uuid::Uuid;

/// Why a check ended without a verdict, or why it was refused: a code, a message and a next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub code: String,
    pub message: String,
    pub next: String,
}

impl Reason {
    pub fn new(code: &str, message: impl Into<String>, next: impl Into<String>) -> Reason {
        Reason {
            code: code.into(),
            message: message.into(),
            next: next.into(),
        }
    }
}

impl From<qed_source::check::Refusal> for Reason {
    fn from(r: qed_source::check::Refusal) -> Reason {
        Reason {
            code: r.code.into(),
            message: r.message,
            next: r.next,
        }
    }
}

/// Where a check runs (decisions 1 and 12): the interactive lane, under its account's cap, or the
/// batch path, in the batch queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Lane,
    Batch,
}

impl Path {
    pub fn as_str(self) -> &'static str {
        match self {
            Path::Lane => "lane",
            Path::Batch => "batch",
        }
    }
}

/// A check intake admitted: under its account's cap for the lane, or a batch item.
#[derive(Debug, Clone)]
pub struct Admitted {
    pub id: Uuid,
    pub owner: Uuid,
    pub path: Path,
    pub request: CheckRequest,
    /// What the intake scan found in the export. Its bytes are in the blob store under
    /// `export.sha256`.
    pub export: ExportSummary,
}

#[derive(Debug)]
pub enum StartError {
    /// The run kind refused the check (an `environment_defect`, an `entry_not_counted`, a budget
    /// that cannot hold the opt-in's reservation): the check ends with this reason.
    Refused(Reason),
    /// The run kind could not answer now. The check stays queued and admission tries again.
    Unavailable(anyhow::Error),
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub run: Uuid,
    /// `pass` or `fail`: a verdict. `None` with a reason: a fault or a refusal, no verdict.
    pub verdict: Option<Verdict>,
    pub reason: Option<Reason>,
    pub verification_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pass => "pass",
            Verdict::Fail => "fail",
        }
    }
}

/// The run kind of ADR 0056 Work 6, as intake calls it.
#[async_trait]
pub trait CheckRuns: Send + Sync {
    /// Start the run of an admitted check, and return its id. It must be idempotent by
    /// `check.id`: intake may call it again for a check whose start it did not record, after a
    /// restart or a lost commit, and must get the same run back.
    async fn start(&self, check: &Admitted) -> Result<Uuid, StartError>;
    /// Which of `runs` have ended, and how. Runs still under way are left out.
    async fn ended(&self, runs: &[Uuid]) -> anyhow::Result<Vec<Ended>>;
}

/// The registry modules a check imports, resolved for its account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The transitive closure of every module found, each module counted once.
    pub closure: Closure,
    /// The hashes the account may not see: none exists, or another account's private module.
    /// Both answer the same (decision 6, "Privacy").
    pub unknown: Vec<String>,
}

/// Registry modules of ADR 0056 Work 5, as intake reads them.
#[async_trait]
pub trait Registry: Send + Sync {
    /// The closure of the registry modules `modules` names, in `environment`, as `owner` may see
    /// them: its own and public ones. Sizes are the ones each module recorded (decision 6).
    async fn closure(
        &self,
        owner: Uuid,
        environment: &str,
        modules: &[String],
    ) -> anyhow::Result<Resolved>;
}

/// What a build without the run kind and registry answers: nothing starts, nothing resolves.
pub struct Unavailable;

#[async_trait]
impl CheckRuns for Unavailable {
    async fn start(&self, _: &Admitted) -> Result<Uuid, StartError> {
        Err(StartError::Refused(Reason::new(
            "export_checks_off",
            "This QED build cannot run checks of submitted exports yet.",
            "Send the Lean source instead: POST /api/v1/native/projects/{project}/drafts.",
        )))
    }
    async fn ended(&self, _: &[Uuid]) -> anyhow::Result<Vec<Ended>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl Registry for Unavailable {
    async fn closure(&self, _: Uuid, _: &str, modules: &[String]) -> anyhow::Result<Resolved> {
        Ok(Resolved {
            closure: Closure::default(),
            unknown: modules.to_vec(),
        })
    }
}

/// A run kind in memory, for tests: every start makes a run that stays under way until the test
/// ends it.
#[derive(Default)]
pub struct FakeRuns {
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    by_check: HashMap<Uuid, Uuid>,
    started: Vec<Admitted>,
    ended: BTreeMap<Uuid, Ended>,
    refuse: Option<Reason>,
    unavailable: bool,
}

impl FakeRuns {
    /// Checks started, in order.
    pub fn started(&self) -> Vec<Admitted> {
        self.lock().started.clone()
    }
    /// The run of a check, once started.
    pub fn run_of(&self, check: Uuid) -> Option<Uuid> {
        self.lock().by_check.get(&check).copied()
    }
    /// End a run with a verdict.
    pub fn end(&self, run: Uuid, verdict: Option<Verdict>, reason: Option<Reason>) {
        self.lock().ended.insert(
            run,
            Ended {
                run,
                verdict,
                reason,
                verification_id: Some(run),
            },
        );
    }
    /// Refuse every later start with `reason`, or stop refusing.
    pub fn refuse(&self, reason: Option<Reason>) {
        self.lock().refuse = reason;
    }
    /// Answer every later start as unavailable, or stop.
    pub fn unavailable(&self, yes: bool) {
        self.lock().unavailable = yes;
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl CheckRuns for FakeRuns {
    async fn start(&self, check: &Admitted) -> Result<Uuid, StartError> {
        let mut s = self.lock();
        if s.unavailable {
            return Err(StartError::Unavailable(anyhow::anyhow!("fake unavailable")));
        }
        if let Some(reason) = &s.refuse {
            return Err(StartError::Refused(reason.clone()));
        }
        if let Some(run) = s.by_check.get(&check.id) {
            return Ok(*run);
        }
        let run = Uuid::new_v4();
        s.by_check.insert(check.id, run);
        s.started.push(check.clone());
        Ok(run)
    }
    async fn ended(&self, runs: &[Uuid]) -> anyhow::Result<Vec<Ended>> {
        let s = self.lock();
        Ok(runs
            .iter()
            .filter_map(|r| s.ended.get(r).cloned())
            .collect())
    }
}

/// A registry in memory, for tests: modules by hash, each with its owner (`None` for public), its
/// own size and its imports.
#[derive(Default)]
pub struct FakeRegistry {
    modules: Mutex<HashMap<String, FakeModule>>,
}

#[derive(Clone)]
struct FakeModule {
    owner: Option<Uuid>,
    size: Closure,
    imports: Vec<String>,
}

impl FakeRegistry {
    /// Add a module. `size.modules` is ignored: each module counts once.
    pub fn add(&self, hash: &str, owner: Option<Uuid>, size: Closure, imports: &[&str]) {
        self.modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                hash.into(),
                FakeModule {
                    owner,
                    size,
                    imports: imports.iter().map(|s| s.to_string()).collect(),
                },
            );
    }
}

#[async_trait]
impl Registry for FakeRegistry {
    async fn closure(&self, owner: Uuid, _: &str, modules: &[String]) -> anyhow::Result<Resolved> {
        let all = self.modules.lock().unwrap_or_else(|e| e.into_inner());
        let visible = |h: &str| {
            all.get(h)
                .filter(|m| m.owner.is_none_or(|o| o == owner))
                .cloned()
        };
        let mut out = Resolved::default();
        let mut seen = BTreeSet::new();
        let mut todo: Vec<String> = Vec::new();
        for h in modules {
            if visible(h).is_some() {
                todo.push(h.clone());
            } else {
                out.unknown.push(h.clone());
            }
        }
        while let Some(h) = todo.pop() {
            if !seen.insert(h.clone()) {
                continue;
            }
            let Some(m) = visible(&h) else { continue };
            out.closure.modules += 1;
            out.closure.bytes += m.size.bytes;
            out.closure.declarations += m.size.declarations;
            todo.extend(m.imports);
        }
        Ok(out)
    }
}
