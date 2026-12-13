//! The batch pod's plan and report, and the trusted side's check of the report (ADR 0046).
//!
//! A batch holds at most one command of each member of a pair group. The supervisor
//! ([`supervise`]) runs the members one after another, each in a sandbox of its own
//! ([`Sandbox::Nested`] in a pod), and writes what each did to a report in a directory no member
//! sees. It runs no submitted code itself: the trusted worker writes the plan, and reads the
//! report only when the pod's own exit code, from the API server, is 0.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::local::{self, Command, Outcome, Sandbox};

mod supervise;
pub use supervise::{Free, supervise};

pub const PLAN_SCHEMA: &str = "qed.batch-plan/v1";
pub const REPORT_SCHEMA: &str = "qed.batch-report/v1";
pub const MAX_PLAN_BYTES: usize = 1 << 20;
pub const MAX_REPORT_BYTES: usize = 1 << 20;
pub const MAX_MEMBERS: usize = 256;
/// A member's log file keeps the first 4 MiB and the last 1 MiB of its output, as a step's log
/// does, with one marker line where bytes were dropped.
pub const MAX_MEMBER_LOG_BYTES: u64 =
    (qed_core::blob::LOG_HEAD_CAP + qed_core::blob::LOG_TAIL_CAP) as u64 + 1024;
/// The report's file in its directory. A member's log is `m<k>.log` beside it.
pub const REPORT_FILE: &str = "report.json";
/// The longest reason the report may give for a member.
const MAX_REASON_CHARS: usize = 1024;

/// What the worker asks a batch pod to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub schema: String,
    pub members: Vec<PlannedCommand>,
}

/// One member's command: the paths, environment and limits a step pod of its own would have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedCommand {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub ro: Vec<PathBuf>,
    pub rw: Vec<PathBuf>,
    pub scratch: Vec<PathBuf>,
    pub stdout_to: Option<PathBuf>,
    pub timeout_ms: u64,
    pub max_file_bytes: u64,
    /// Free space each filesystem the member writes must keep: before it starts, and after an
    /// unsuccessful end, when less is a fault (a full volume is no verdict).
    pub reserve_bytes: u64,
    /// Free inodes each filesystem the member writes must keep, as for `reserve_bytes`: a member
    /// can use up a volume's inodes while bytes are left, and Lean exits 1 when it cannot create
    /// its output.
    pub reserve_inodes: u64,
    /// Covered with an empty tmpfs in the member's sandbox: the other members, the plan and the
    /// report. None of the member's own paths may contain one.
    pub hide: Vec<PathBuf>,
}

/// What a member must leave free on each filesystem it writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reserve {
    pub bytes: u64,
    pub inodes: u64,
}

impl PlannedCommand {
    /// The planned form of a pipeline command. A batch runs plain steps only: never one with a
    /// network, a canary, a dependency readback or a prepared copy-in, which run alone.
    pub fn of(cmd: &Command, reserve: Reserve, hide: &[PathBuf]) -> anyhow::Result<Self> {
        anyhow::ensure!(!cmd.network, "a batch never runs a command with a network");
        anyhow::ensure!(
            !cmd.strict_dependency_readback
                && !cmd.replay_memory_canary
                && cmd.replay_retry_deadline.is_none()
                && !cmd.stage_codec_canary
                && !cmd.warm_placement_canary
                && cmd.prestage.is_none(),
            "a batch never runs a canary, a dependency readback or a prepared copy-in"
        );
        anyhow::ensure!(
            cmd.hide.is_empty(),
            "only the batch plan decides what a member's sandbox hides"
        );
        Ok(PlannedCommand {
            argv: cmd.argv.clone(),
            env: cmd.env.clone(),
            cwd: cmd.cwd.clone(),
            ro: cmd.ro.clone(),
            rw: cmd.rw.clone(),
            scratch: cmd.scratch.clone(),
            stdout_to: cmd.stdout_to.clone(),
            timeout_ms: u64::try_from(cmd.timeout.as_millis()).unwrap_or(u64::MAX),
            max_file_bytes: cmd.max_file_bytes,
            reserve_bytes: reserve.bytes,
            reserve_inodes: reserve.inodes,
            hide: hide.to_vec(),
        })
    }

    pub fn command(&self) -> Command {
        Command {
            argv: self.argv.clone(),
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            ro: self.ro.clone(),
            rw: self.rw.clone(),
            scratch: self.scratch.clone(),
            stdout_to: self.stdout_to.clone(),
            timeout: Duration::from_millis(self.timeout_ms),
            max_file_bytes: self.max_file_bytes,
            hide: self.hide.clone(),
            ..Default::default()
        }
    }

    /// What the member's sandbox binds.
    fn binds(&self) -> impl Iterator<Item = &PathBuf> {
        self.ro.iter().chain(&self.rw).chain(&self.scratch)
    }

    /// The directories the member writes in.
    fn writes(&self) -> impl Iterator<Item = &Path> {
        self.rw
            .iter()
            .chain(&self.scratch)
            .map(PathBuf::as_path)
            .chain(self.stdout_to.iter().filter_map(|p| p.parent()))
    }

    /// What only this member may see: what it writes, and what it binds back from under a
    /// directory its sandbox hides or covers, as [`PlannedCommand::hides`] counts them. Every
    /// other member must hide each of these.
    fn private(&self) -> impl Iterator<Item = &Path> {
        let hidden = |p: &&PathBuf| self.hide.iter().any(|h| p.starts_with(h)) || local::covered(p);
        self.writes()
            .chain(self.binds().filter(hidden).map(PathBuf::as_path))
    }

    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.binds()
            .chain(&self.hide)
            .chain(self.stdout_to.iter())
            .chain(std::iter::once(&self.cwd))
    }

    /// Whether `path` is out of the member's sight: under a directory its sandbox covers, and
    /// under none that it binds.
    pub fn hides(&self, path: &Path) -> bool {
        let covered = self.hide.iter().any(|h| path.starts_with(h)) || local::covered(path);
        covered && !self.binds().any(|b| path.starts_with(b))
    }
}

impl Plan {
    pub fn new(members: Vec<PlannedCommand>) -> Plan {
        Plan {
            schema: PLAN_SCHEMA.into(),
            members,
        }
    }

    /// The plan's bytes, as written for the pod, and their SHA-256, which the report echoes.
    pub fn to_bytes(&self) -> anyhow::Result<(Vec<u8>, String)> {
        let bytes = serde_json::to_vec(self)?;
        anyhow::ensure!(
            bytes.len() <= MAX_PLAN_BYTES,
            "a batch plan of {} bytes is over the {MAX_PLAN_BYTES}-byte limit",
            bytes.len()
        );
        let sha = hex::encode(Sha256::digest(&bytes));
        Ok((bytes, sha))
    }

    /// Read a plan with the bounds the supervisor holds it to. A member whose own paths contain
    /// a directory it should not see is refused: hiding fails closed.
    pub fn parse(bytes: &[u8]) -> anyhow::Result<Plan> {
        anyhow::ensure!(
            bytes.len() <= MAX_PLAN_BYTES,
            "the batch plan is over {MAX_PLAN_BYTES} bytes"
        );
        let plan: Plan = serde_json::from_slice(bytes)?;
        anyhow::ensure!(
            plan.schema == PLAN_SCHEMA,
            "unknown batch plan {:?}",
            plan.schema
        );
        anyhow::ensure!(
            (1..=MAX_MEMBERS).contains(&plan.members.len()),
            "a batch plan names 1 to {MAX_MEMBERS} members, not {}",
            plan.members.len()
        );
        for (k, m) in plan.members.iter().enumerate() {
            anyhow::ensure!(!m.argv.is_empty(), "member {k} has no command");
            anyhow::ensure!(m.timeout_ms > 0, "member {k} has no time limit");
            for p in m.paths() {
                anyhow::ensure!(
                    p.is_absolute()
                        && p.components()
                            .all(|c| !matches!(c, std::path::Component::ParentDir)),
                    "member {k} names a path that is not absolute or has `..`: {}",
                    p.display()
                );
            }
            for h in &m.hide {
                anyhow::ensure!(
                    h.parent().is_some(),
                    "member {k} hides the whole file system"
                );
                anyhow::ensure!(
                    m.hides(h),
                    "member {k} binds a path that contains {}, which it must not see",
                    h.display()
                );
            }
        }
        for (j, seer) in plan.members.iter().enumerate() {
            for (k, other) in plan.members.iter().enumerate().filter(|&(k, _)| k != j) {
                for p in other.private() {
                    anyhow::ensure!(
                        seer.hides(p),
                        "member {j} could see {}, which is member {k}'s",
                        p.display()
                    );
                }
                for p in other.writes() {
                    anyhow::ensure!(
                        !seer.binds().any(|b| b.starts_with(p)),
                        "member {j} binds into {}, which member {k} writes",
                        p.display()
                    );
                }
            }
        }
        Ok(plan)
    }
}

/// What the supervisor reports for the whole batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub schema: String,
    pub plan_sha256: String,
    /// The members' sandbox ([`Sandbox::short`]).
    pub sandbox: String,
    pub members: Vec<MemberResult>,
}

/// How one member's command ended, as the supervisor saw it from outside its sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberResult {
    pub position: usize,
    /// Why the member did not start; then it has no exit code, signal or log.
    pub not_started: Option<String>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub sandbox_error: Option<String>,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub peak_memory_bytes: u64,
    /// Bytes in the member's log file, the bytes the member wrote in all, and the file's SHA-256.
    pub log_bytes: u64,
    pub log_total_bytes: u64,
    pub log_sha256: String,
    /// The member's output streams did not close, or could not be read, when it ended.
    pub log_incomplete: bool,
}

impl MemberResult {
    /// The member's outcome as the pipeline classifies it, the way the Kubernetes executor reports
    /// a step of its own: a log read back from the pod is never known to be complete, and a member
    /// that did not start is a sandbox error, a fault and never a verdict.
    pub fn outcome(&self) -> Outcome {
        Outcome {
            exit_code: self.exit_code,
            signal: self.signal,
            timed_out: self.timed_out,
            wall_ms: self.wall_ms,
            cpu_ms: self.cpu_ms,
            peak_memory_bytes: self.peak_memory_bytes,
            log_incomplete: true,
            log_transport_interrupted: self.log_incomplete,
            sandbox_error: self
                .not_started
                .clone()
                .or_else(|| self.sandbox_error.clone()),
            ..Default::default()
        }
    }
}

/// A member's log file in the report directory.
pub fn log_path(report_dir: &Path, position: usize) -> PathBuf {
    report_dir.join(format!("m{position}.log"))
}

/// The trusted side's reading of a report: bounded, for exactly this plan and sandbox, one entry
/// per member in plan order, and consistent. Anything else faults every member of the batch.
pub fn read_report(
    bytes: &[u8],
    plan: &Plan,
    plan_sha256: &str,
    sandbox: Sandbox,
) -> anyhow::Result<Report> {
    anyhow::ensure!(
        bytes.len() <= MAX_REPORT_BYTES,
        "the batch report is over {MAX_REPORT_BYTES} bytes"
    );
    let report: Report = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        report.schema == REPORT_SCHEMA,
        "unknown batch report {:?}",
        report.schema
    );
    anyhow::ensure!(
        report.plan_sha256 == plan_sha256,
        "the batch report is for another plan"
    );
    anyhow::ensure!(
        report.sandbox == sandbox.short(),
        "the batch report's members ran in {:?}, not {:?}",
        report.sandbox,
        sandbox.short()
    );
    anyhow::ensure!(
        report.members.len() == plan.members.len(),
        "the batch report names {} members, the plan {}",
        report.members.len(),
        plan.members.len()
    );
    for (k, m) in report.members.iter().enumerate() {
        anyhow::ensure!(
            m.position == k,
            "the batch report's members are out of order"
        );
        anyhow::ensure!(
            m.not_started.is_none()
                || (m.exit_code.is_none() && m.signal.is_none() && m.log_bytes == 0),
            "member {k} did not start but has an outcome"
        );
        anyhow::ensure!(
            m.exit_code.is_none() || m.signal.is_none(),
            "member {k} has both an exit code and a signal"
        );
        anyhow::ensure!(
            m.log_bytes <= MAX_MEMBER_LOG_BYTES
                && m.log_bytes <= m.log_total_bytes.saturating_add(1024)
                && m.log_sha256.len() == 64,
            "member {k}'s log is out of bounds"
        );
        for reason in [&m.not_started, &m.sandbox_error].into_iter().flatten() {
            anyhow::ensure!(
                reason.chars().count() <= MAX_REASON_CHARS,
                "member {k}'s reason is too long"
            );
        }
    }
    Ok(report)
}

/// A member's log as the worker read it back must be the one the report describes.
pub fn check_log(result: &MemberResult, log: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(
        log.len() as u64 == result.log_bytes
            && hex::encode(Sha256::digest(log)) == result.log_sha256,
        "member {}'s log is not the one the report describes",
        result.position
    );
    Ok(())
}

#[cfg(test)]
mod tests;
