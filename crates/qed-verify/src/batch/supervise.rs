//! The supervisor: what a batch pod runs (`qed-verify batch`).

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use qed_core::blob::LogCapture;
use sha2::{Digest, Sha256};

use super::{MemberResult, Plan, PlannedCommand, REPORT_FILE, REPORT_SCHEMA, Report, log_path};
use crate::local::{self, Outcome, Sandbox};

/// Run every member of `plan` in turn in `sandbox`, and write the report and the members' logs to
/// `report_dir`, which must be empty. Nothing runs unless `report_dir` and every path in `secret`
/// (the plan's own file) are hidden from every member. A member starts only with its whole time
/// limit left before `until` and its reserve free where it writes.
pub fn supervise(
    plan: &Plan,
    plan_sha256: &str,
    sandbox: Sandbox,
    report_dir: &Path,
    secret: &[&Path],
    until: Instant,
) -> anyhow::Result<Report> {
    supervise_with(
        plan,
        plan_sha256,
        sandbox,
        report_dir,
        secret,
        until,
        &free_bytes,
    )
}

pub(super) fn supervise_with(
    plan: &Plan,
    plan_sha256: &str,
    sandbox: Sandbox,
    report_dir: &Path,
    secret: &[&Path],
    until: Instant,
    free: &dyn Fn(&Path) -> Option<u64>,
) -> anyhow::Result<Report> {
    for (k, m) in plan.members.iter().enumerate() {
        for path in std::iter::once(report_dir).chain(secret.iter().copied()) {
            anyhow::ensure!(
                m.hides(path),
                "member {k} could see {}; nothing was run",
                path.display()
            );
        }
    }
    let mut members = Vec::with_capacity(plan.members.len());
    for (position, planned) in plan.members.iter().enumerate() {
        let not_started = if until.saturating_duration_since(Instant::now())
            < Duration::from_millis(planned.timeout_ms)
        {
            Some("the batch pod has less time left than the member's limit".to_string())
        } else {
            short_of_space(planned, free)
        };
        let result = match not_started {
            Some(why) => {
                // Every member has a log file, empty for one that did not start.
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(log_path(report_dir, position))?;
                MemberResult {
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
                    log_total_bytes: 0,
                    log_sha256: hex::encode(Sha256::digest(b"")),
                    log_incomplete: false,
                }
            }
            None => run_member(position, planned, sandbox, report_dir, free)?,
        };
        members.push(result);
    }
    let report = Report {
        schema: REPORT_SCHEMA.into(),
        plan_sha256: plan_sha256.into(),
        sandbox: sandbox.short().into(),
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

/// Why a filesystem the member writes has less than its reserve, if one has.
fn short_of_space(planned: &PlannedCommand, free: &dyn Fn(&Path) -> Option<u64>) -> Option<String> {
    if planned.reserve_bytes == 0 {
        return None;
    }
    planned
        .writes()
        .any(|path| free(path).is_none_or(|free| free < planned.reserve_bytes))
        .then(|| {
            format!(
                "a filesystem the member writes has less than the {} bytes it reserves",
                planned.reserve_bytes
            )
        })
}

fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs is a C struct of plain integers, for which all-zero bytes are a valid value.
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
    free: &dyn Fn(&Path) -> Option<u64>,
) -> anyhow::Result<MemberResult> {
    let mut capture = LogCapture::default();
    let outcome = local::run(sandbox, &planned.command(), &mut |chunk| {
        capture.push(chunk)
    });
    let (result, mut sandbox_error) = match outcome {
        Ok(o) => (o, None),
        Err(e) => (
            Outcome::default(),
            Some(format!("the member's sandbox could not run: {e}")),
        ),
    };
    // A member that wrote to a full volume fails the way a wrong proof does (Lean exits 1 on
    // ENOSPC). Another member, or a volume sized for the group, can fill it, so an unsuccessful
    // end below the reserve is a fault, which is no verdict.
    if sandbox_error.is_none() && result.exit_code != Some(0) {
        sandbox_error = short_of_space(planned, free)
            .map(|why| format!("the member ended without success after {why}"));
    }
    let total = capture.total();
    let (log, _, _) = capture.finish();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(log_path(report_dir, position))?
        .write_all(&log)?;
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
        log_bytes: log.len() as u64,
        log_total_bytes: total,
        log_sha256: hex::encode(Sha256::digest(&log)),
        log_incomplete: result.log_incomplete,
    })
}
