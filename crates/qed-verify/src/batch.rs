//! The supervisor of a batch pod, and the trusted side's check of what it reports (ADR 0046).
//!
//! A batch holds at most one command of each member of a pair group. The supervisor runs the
//! members one after another, each in a sandbox of its own ([`Sandbox::Nested`] in a pod), and
//! writes what each did to a report in a directory no member binds. It runs no submitted code
//! itself: the trusted worker writes the plan, and reads the report only when the pod's own exit
//! code, from the API server, is 0.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::local::{self, Command, Outcome, Sandbox};

pub const PLAN_SCHEMA: &str = "qed.batch-plan/v1";
pub const REPORT_SCHEMA: &str = "qed.batch-report/v1";
pub const MAX_PLAN_BYTES: usize = 1 << 20;
pub const MAX_REPORT_BYTES: usize = 1 << 20;
pub const MAX_MEMBERS: usize = 256;
/// A member's log file keeps at most this many bytes; the report counts the rest.
pub const MAX_MEMBER_LOG_BYTES: u64 = 8 << 20;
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
    /// Free space each of the member's writable paths must have before it starts.
    pub reserve_bytes: u64,
    /// Covered with an empty tmpfs in the member's sandbox: the other members and the report.
    pub hide: Vec<PathBuf>,
}

impl PlannedCommand {
    /// The planned form of a pipeline command. A batch never holds a command with a network.
    pub fn of(cmd: &Command, reserve_bytes: u64, hide: &[PathBuf]) -> anyhow::Result<Self> {
        anyhow::ensure!(!cmd.network, "a batch never runs a command with a network");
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
            reserve_bytes,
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

    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.ro
            .iter()
            .chain(&self.rw)
            .chain(&self.scratch)
            .chain(&self.hide)
            .chain(self.stdout_to.iter())
            .chain(std::iter::once(&self.cwd))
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

    /// Read a plan with the bounds the supervisor holds it to.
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
    /// Bytes in the member's log file, bytes the supervisor did not keep, and the file's SHA-256.
    pub log_bytes: u64,
    pub log_dropped_bytes: u64,
    pub log_sha256: String,
    /// The member's output streams did not close when it ended.
    pub log_incomplete: bool,
}

impl MemberResult {
    /// The member's outcome as the pipeline classifies it. A member that did not start is a
    /// sandbox error: a fault, never a verdict.
    pub fn outcome(&self) -> Outcome {
        Outcome {
            exit_code: self.exit_code,
            signal: self.signal,
            timed_out: self.timed_out,
            wall_ms: self.wall_ms,
            cpu_ms: self.cpu_ms,
            peak_memory_bytes: self.peak_memory_bytes,
            log_incomplete: self.log_incomplete || self.log_dropped_bytes > 0,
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

/// Run every member of `plan` in turn in `sandbox`, and write the report and the members' logs to
/// `report_dir`, which must be empty and bound into no member's sandbox. A member starts only with
/// its whole time limit left before `until` and its reserve free on its writable paths.
pub fn supervise(
    plan: &Plan,
    plan_sha256: &str,
    sandbox: Sandbox,
    report_dir: &Path,
    until: Instant,
) -> anyhow::Result<Report> {
    let mut members = Vec::with_capacity(plan.members.len());
    for (position, planned) in plan.members.iter().enumerate() {
        let not_started = if until.saturating_duration_since(Instant::now())
            < Duration::from_millis(planned.timeout_ms)
        {
            Some("the batch pod has less time left than the member's limit".to_string())
        } else {
            short_of_space(planned)
        };
        let result = match not_started {
            Some(why) => MemberResult {
                position,
                not_started: Some(why),
                exit_code: None,
                signal: None,
                timed_out: false,
                sandbox_error: None,
                wall_ms: 0,
                cpu_ms: 0,
                peak_memory_bytes: 0,
                log_bytes: 0,
                log_dropped_bytes: 0,
                log_sha256: hex::encode(Sha256::digest(b"")),
                log_incomplete: false,
            },
            None => run_member(position, planned, sandbox, report_dir)?,
        };
        members.push(result);
    }
    let report = Report {
        schema: REPORT_SCHEMA.into(),
        plan_sha256: plan_sha256.into(),
        members,
    };
    let bytes = serde_json::to_vec(&report)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(report_dir.join(REPORT_FILE))?
        .write_all(&bytes)?;
    Ok(report)
}

/// Why a member cannot start for lack of space, if it cannot.
fn short_of_space(planned: &PlannedCommand) -> Option<String> {
    if planned.reserve_bytes == 0 {
        return None;
    }
    for path in &planned.rw {
        let free = free_bytes(path);
        if free.is_none_or(|free| free < planned.reserve_bytes) {
            return Some(format!(
                "a writable path has less than the {} bytes the member reserves",
                planned.reserve_bytes
            ));
        }
    }
    None
}

fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `s` a writable statvfs of the right size.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

fn run_member(
    position: usize,
    planned: &PlannedCommand,
    sandbox: Sandbox,
    report_dir: &Path,
) -> anyhow::Result<MemberResult> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(log_path(report_dir, position))?;
    let mut kept = 0u64;
    let mut dropped = 0u64;
    let mut hash = Sha256::new();
    let mut write_error = None;
    let outcome = local::run(sandbox, &planned.command(), &mut |chunk| {
        let room = MAX_MEMBER_LOG_BYTES.saturating_sub(kept);
        let take = chunk.len().min(usize::try_from(room).unwrap_or(usize::MAX));
        if take > 0 && write_error.is_none() {
            match file.write_all(&chunk[..take]) {
                Ok(()) => {
                    hash.update(&chunk[..take]);
                    kept += take as u64;
                }
                Err(e) => write_error = Some(e),
            }
        }
        dropped += (chunk.len() - take) as u64;
    });
    if let Some(e) = write_error {
        anyhow::bail!("the supervisor could not write member {position}'s log: {e}");
    }
    let (result, sandbox_error) = match outcome {
        Ok(o) => (o, None),
        Err(e) => (
            Outcome::default(),
            Some(format!("the member's sandbox could not run: {e}")),
        ),
    };
    Ok(MemberResult {
        position,
        not_started: None,
        exit_code: result.exit_code,
        signal: result.signal,
        timed_out: result.timed_out,
        sandbox_error: sandbox_error.or(result.sandbox_error),
        wall_ms: result.wall_ms,
        cpu_ms: result.cpu_ms,
        peak_memory_bytes: result.peak_memory_bytes,
        log_bytes: kept,
        log_dropped_bytes: dropped,
        log_sha256: hex::encode(hash.finalize()),
        log_incomplete: result.log_incomplete,
    })
}

/// The trusted side's reading of a report: bounded, for exactly this plan, one entry per member
/// in plan order, and consistent. Anything else faults every member of the batch.
pub fn read_report(bytes: &[u8], plan: &Plan, plan_sha256: &str) -> anyhow::Result<Report> {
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
            m.log_bytes <= MAX_MEMBER_LOG_BYTES && m.log_sha256.len() == 64,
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
mod tests {
    use super::*;

    fn member(argv: &[&str], rw: &[&Path]) -> PlannedCommand {
        PlannedCommand {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: PathBuf::from("/"),
            ro: vec![],
            rw: rw.iter().map(|p| p.to_path_buf()).collect(),
            scratch: vec![],
            stdout_to: None,
            timeout_ms: 20_000,
            max_file_bytes: 1 << 20,
            reserve_bytes: 0,
            hide: vec![],
        }
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(600)
    }

    #[test]
    fn a_plan_is_read_back_only_within_its_bounds() {
        let plan = Plan::new(vec![member(&["true"], &[])]);
        let (bytes, _) = plan.to_bytes().unwrap();
        assert_eq!(Plan::parse(&bytes).unwrap(), plan);

        let mut other = plan.clone();
        other.schema = "qed.batch-plan/v0".into();
        assert!(Plan::parse(&serde_json::to_vec(&other).unwrap()).is_err());

        assert!(Plan::parse(&serde_json::to_vec(&Plan::new(vec![])).unwrap()).is_err());
        let many = Plan::new(vec![member(&["true"], &[]); MAX_MEMBERS + 1]);
        assert!(Plan::parse(&serde_json::to_vec(&many).unwrap()).is_err());

        for bad in [PathBuf::from("relative"), PathBuf::from("/w/../etc")] {
            let mut m = member(&["true"], &[]);
            m.rw.push(bad.clone());
            let p = serde_json::to_vec(&Plan::new(vec![m])).unwrap();
            assert!(Plan::parse(&p).is_err(), "{}", bad.display());
        }

        let mut unknown: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        unknown["members"][0]["network"] = serde_json::json!(true);
        assert!(Plan::parse(&serde_json::to_vec(&unknown).unwrap()).is_err());

        assert!(Plan::parse(&vec![b' '; MAX_PLAN_BYTES + 1]).is_err());
    }

    #[test]
    fn a_command_with_a_network_is_never_planned() {
        let cmd = Command {
            argv: vec!["git".into()],
            network: true,
            ..Default::default()
        };
        assert!(PlannedCommand::of(&cmd, 0, &[]).is_err());
    }

    /// The supervisor's own run of a report and its logs, without a sandbox, read back as the
    /// trusted side reads them.
    #[test]
    fn members_run_one_after_another_and_the_report_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let report_dir = dir.path().join("report");
        std::fs::create_dir(&report_dir).unwrap();
        let plan = Plan::new(vec![
            member(&["sh", "-c", "echo first; exit 0"], &[]),
            member(&["sh", "-c", "echo second >&2; exit 1"], &[]),
            member(&["sh", "-c", "kill -SEGV $$"], &[]),
        ]);
        let (_, sha) = plan.to_bytes().unwrap();
        let report = supervise(&plan, &sha, Sandbox::None, &report_dir, far()).unwrap();
        let bytes = std::fs::read(report_dir.join(REPORT_FILE)).unwrap();
        let read = read_report(&bytes, &plan, &sha).unwrap();
        assert_eq!(read, report);
        let codes: Vec<_> = read
            .members
            .iter()
            .map(|m| (m.exit_code, m.signal))
            .collect();
        assert_eq!(codes, [(Some(0), None), (Some(1), None), (None, Some(11))]);
        for m in &read.members {
            let log = std::fs::read(log_path(&report_dir, m.position)).unwrap();
            check_log(m, &log).unwrap();
        }
        let first = std::fs::read(log_path(&report_dir, 0)).unwrap();
        assert_eq!(first, b"first\n");
        assert!(check_log(&read.members[0], b"forged\n").is_err());
        assert!(read_report(&bytes, &plan, &"0".repeat(64)).is_err());
    }

    #[test]
    fn a_member_without_its_time_or_space_does_not_start_and_faults() {
        let dir = tempfile::tempdir().unwrap();
        let report_dir = dir.path().join("report");
        std::fs::create_dir(&report_dir).unwrap();
        let mut greedy = member(&["true"], &[dir.path()]);
        greedy.reserve_bytes = u64::MAX;
        let plan = Plan::new(vec![member(&["true"], &[]), greedy]);
        let (_, sha) = plan.to_bytes().unwrap();
        let late = supervise(&plan, &sha, Sandbox::None, &report_dir, Instant::now()).unwrap();
        assert!(late.members.iter().all(|m| m.not_started.is_some()));
        let o = late.members[0].outcome();
        assert!(o.sandbox_error.is_some() && o.exit_code.is_none());

        let again = dir.path().join("again");
        std::fs::create_dir(&again).unwrap();
        let r = supervise(&plan, &sha, Sandbox::None, &again, far()).unwrap();
        assert_eq!(r.members[0].exit_code, Some(0));
        assert!(
            r.members[1]
                .not_started
                .as_deref()
                .unwrap()
                .contains("reserves")
        );
    }

    #[test]
    fn a_report_that_does_not_match_its_plan_is_refused() {
        let plan = Plan::new(vec![member(&["true"], &[]), member(&["true"], &[])]);
        let (_, sha) = plan.to_bytes().unwrap();
        let ok = MemberResult {
            position: 0,
            not_started: None,
            exit_code: Some(0),
            signal: None,
            timed_out: false,
            sandbox_error: None,
            wall_ms: 1,
            cpu_ms: 1,
            peak_memory_bytes: 1,
            log_bytes: 0,
            log_dropped_bytes: 0,
            log_sha256: hex::encode(Sha256::digest(b"")),
            log_incomplete: false,
        };
        let second = MemberResult {
            position: 1,
            ..ok.clone()
        };
        let report = |members: Vec<MemberResult>| {
            serde_json::to_vec(&Report {
                schema: REPORT_SCHEMA.into(),
                plan_sha256: sha.clone(),
                members,
            })
            .unwrap()
        };
        assert!(read_report(&report(vec![ok.clone(), second.clone()]), &plan, &sha).is_ok());
        assert!(read_report(&report(vec![ok.clone()]), &plan, &sha).is_err());
        assert!(read_report(&report(vec![second.clone(), ok.clone()]), &plan, &sha).is_err());
        let both = MemberResult {
            signal: Some(9),
            ..second.clone()
        };
        assert!(read_report(&report(vec![ok.clone(), both]), &plan, &sha).is_err());
        let unstarted_with_code = MemberResult {
            not_started: Some("no time".into()),
            ..second.clone()
        };
        assert!(read_report(&report(vec![ok.clone(), unstarted_with_code]), &plan, &sha).is_err());
        assert!(read_report(&vec![b' '; MAX_REPORT_BYTES + 1], &plan, &sha).is_err());
    }
}
