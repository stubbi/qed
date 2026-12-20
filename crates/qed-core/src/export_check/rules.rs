//! Where a check's counted kernels run, with what CPU limit, and what follows each attempt (ADR
//! 0056, decisions 1, 4 and 12).
//!
//! Every kernel of a check gets 30 s of CPU, counted and advisory, in the lane and on the batch
//! path. Only a request with `kernel_time: "batch"` gets more, and only on the batch path, from its
//! account's budget. A check runs at most twice:
//!
//! - in the lane, when a slot can take it at once; otherwise, or for a batch item, on the batch
//!   path ([`first`]);
//! - once more on the batch path, when a kernel faulted in the lane (a slot that ran out of memory,
//!   a slot that broke), or when a kernel reached 30 s in the lane and the request opted in
//!   ([`after`]).
//!
//! A kernel that reaches its limit without the opt-in, or on the second attempt, ends the check in
//! a fault with `kernel_time_limit`, never a rejection and never a pass. A second fault ends it in
//! a fault. A rejection by any counted kernel is a verdict, whatever the other kernels did, as
//! `RunResult::of_steps` reads it.

use std::time::Duration;

use super::{Code, KERNEL_CPU_SECS, KernelTime, Path, Request, STEP_LIMIT_SECS};

/// The CPU limit of an attempt's counted kernels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limit {
    /// 30 s of CPU per kernel.
    Check,
    /// The step limit, 1,800 s, on the batch path, reserved from the account's budget.
    Step,
}

impl Limit {
    pub fn cpu_secs(self) -> u64 {
        match self {
            Limit::Check => KERNEL_CPU_SECS,
            Limit::Step => STEP_LIMIT_SECS,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Limit::Check => "check",
            Limit::Step => "step",
        }
    }

    /// Whether an attempt with this limit reserves from the account's budget when it starts.
    pub fn reserves(self) -> bool {
        self == Limit::Step
    }
}

/// Why an attempt runs on the batch path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Why {
    /// A batch item.
    BatchItem,
    /// A slot could not take the check at once, or slots are off: one-shot step pods instead.
    NoSlot,
    /// The retry after a fault in the lane.
    LaneFault,
    /// The retry with the step limit after a kernel reached 30 s in the lane, which the request
    /// asked for.
    LaneTimeLimit,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::BatchItem => "batch_item",
            Why::NoSlot => "no_slot",
            Why::LaneFault => "lane_fault",
            Why::LaneTimeLimit => "lane_time_limit",
        }
    }
}

/// One run of a check's counted kernels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Attempt {
    /// 1 or 2: a check runs at most twice.
    pub number: u8,
    pub path: Path,
    pub limit: Limit,
    /// Why it runs on the batch path; `None` in the lane.
    pub why: Option<Why>,
}

impl Attempt {
    /// The CPU limit of each of this attempt's counted kernels.
    pub fn kernel_limit(&self) -> Duration {
        Duration::from_secs(self.limit.cpu_secs())
    }
}

/// The CPU limit of every advisory kernel, on every path, with or without the opt-in.
pub fn advisory_limit() -> Duration {
    Duration::from_secs(KERNEL_CPU_SECS)
}

/// The limit of an attempt on the batch path: the step limit for a request with the opt-in,
/// 30 s otherwise.
fn batch_limit(kernel_time: KernelTime) -> Limit {
    match kernel_time {
        KernelTime::Batch => Limit::Step,
        KernelTime::Check => Limit::Check,
    }
}

/// The first attempt of `request`'s check: in the lane when it tries the lane first and a slot
/// can take it at once, on the batch path otherwise.
pub fn first(request: &Request, slot_ready: bool) -> Attempt {
    match (request.first_path(), slot_ready) {
        (Path::Lane, true) => Attempt {
            number: 1,
            path: Path::Lane,
            limit: Limit::Check,
            why: None,
        },
        (path, _) => Attempt {
            number: 1,
            path: Path::Batch,
            limit: batch_limit(request.kernel_time),
            why: Some(if path == Path::Batch {
                Why::BatchItem
            } else {
                Why::NoSlot
            }),
        },
    }
}

/// How one counted kernel ended, as the trusted side reads it: its exit code and what the
/// executor or the slot reported, never its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KernelEnd {
    /// Exit 0 within its limit: it accepted every new declaration and every rule held.
    Accepted,
    /// A non-zero exit within its limit: it did not accept.
    Rejected,
    /// It reached its CPU limit and was killed.
    TimeLimit,
    /// No verdict: its sandbox ran out of memory or broke, its slot could not be leased or read,
    /// or it was ended by a signal before its limit.
    Fault,
}

/// What the executor or the slot reports of one kernel process. Both times are measured outside
/// the kernel's sandbox: `cpu_ms` where the executor can read it (0 where it cannot, as on
/// Kubernetes), `wall_ms` from the container's or the process's start to its end. A kernel step
/// has one CPU, so its CPU time never passes its wall time; the larger of the two is what it used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ended {
    pub exit_code: Option<i32>,
    pub cpu_ms: u64,
    pub wall_ms: u64,
    /// The executor ended it at its deadline.
    pub timed_out: bool,
    /// The sandbox, the slot or the transport failed, or it ran out of memory.
    pub fault: bool,
}

impl Ended {
    /// What the kernel used of its limit `limit`, as it is judged and charged: the larger of its
    /// CPU and wall times, and the whole limit when the executor ended it at its deadline.
    pub fn used_ms(&self, limit: Duration) -> u64 {
        let used = self.cpu_ms.max(self.wall_ms);
        if self.timed_out {
            used.max(millis(limit))
        } else {
            used
        }
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// [`KernelEnd`] of a kernel that ran with a CPU limit of `limit`. A kernel that used its whole
/// limit by [`Ended::used_ms`], or that the executor ended at its deadline, reached the limit; that
/// is checked before its exit code, since a kernel killed at its limit may report any code. A
/// report without a CPU time is judged by its wall time.
pub fn classify(e: Ended, limit: Duration) -> KernelEnd {
    if e.fault {
        return KernelEnd::Fault;
    }
    if e.timed_out || e.used_ms(limit) >= millis(limit) {
        return KernelEnd::TimeLimit;
    }
    match e.exit_code {
        Some(0) => KernelEnd::Accepted,
        Some(_) => KernelEnd::Rejected,
        None => KernelEnd::Fault,
    }
}

/// What the counted kernels decided, when they decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counted {
    /// Every counted kernel accepted.
    Accepted,
    /// A counted kernel did not accept.
    Rejected,
}

/// What follows an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The counted kernels decided.
    Decided(Counted),
    /// Run once more, as this attempt says.
    Retry(Attempt),
    /// End in a fault with this code and reason: no verdict.
    Fault { code: Code, reason: String },
}

/// What follows `attempt` of a check whose request asked for `kernel_time`, after its counted
/// kernels ended as `ends`. An attempt without a kernel never decides: it is a fault.
pub fn after(kernel_time: KernelTime, attempt: &Attempt, ends: &[KernelEnd]) -> Next {
    if ends.is_empty() {
        return Next::Fault {
            code: Code::Fault,
            reason: "no counted kernel ran".into(),
        };
    }
    if ends.contains(&KernelEnd::Rejected) {
        return Next::Decided(Counted::Rejected);
    }
    if ends.iter().all(|e| *e == KernelEnd::Accepted) {
        return Next::Decided(Counted::Accepted);
    }
    let reached_limit = ends.contains(&KernelEnd::TimeLimit);
    if reached_limit {
        if attempt.number == 1
            && attempt.limit == Limit::Check
            && attempt.path == Path::Lane
            && kernel_time == KernelTime::Batch
        {
            return Next::Retry(Attempt {
                number: 2,
                path: Path::Batch,
                limit: Limit::Step,
                why: Some(Why::LaneTimeLimit),
            });
        }
        return Next::Fault {
            code: Code::KernelTimeLimit,
            reason: time_limit_reason(attempt.limit, kernel_time),
        };
    }
    if attempt.number == 1 && attempt.path == Path::Lane {
        return Next::Retry(Attempt {
            number: 2,
            path: Path::Batch,
            limit: batch_limit(kernel_time),
            why: Some(Why::LaneFault),
        });
    }
    Next::Fault {
        code: Code::Fault,
        reason: if attempt.number == 2 {
            "a counted kernel faulted in the lane and again on the batch path".into()
        } else {
            "a counted kernel faulted on the batch path".into()
        },
    }
}

fn time_limit_reason(limit: Limit, kernel_time: KernelTime) -> String {
    match (limit, kernel_time) {
        (Limit::Step, _) => {
            format!("a counted kernel reached the step limit of {STEP_LIMIT_SECS} s of CPU")
        }
        (Limit::Check, KernelTime::Check) => format!(
            "a counted kernel reached {KERNEL_CPU_SECS} s of CPU. Send it again with \
             kernel_time: \"batch\" to run it on the batch path with the step limit, charged past \
             {KERNEL_CPU_SECS} s to the account's monthly kernel-CPU budget"
        ),
        (Limit::Check, KernelTime::Batch) => {
            format!("a counted kernel reached {KERNEL_CPU_SECS} s of CPU")
        }
    }
}

/// How an attempt's reports meet the environment's counted kernels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matched {
    /// For each report, in order: whether it stands for one of the expected kernels that no report
    /// before it stood for. A report that does not counts as a fault.
    pub counts: Vec<bool>,
    /// The expected kernels no report stands for: each counts as a fault.
    pub missing: Vec<String>,
}

/// Match the names an attempt's path reported (`reported`) to the environment's counted kernels
/// (`expected`). Every expected kernel must report exactly once; a missing kernel, a second report
/// of one, and a report of a kernel the environment does not count are each a fault, so a path
/// that reports fewer kernels, or other ones, never decides a pass (decision 5).
pub fn matched(expected: &[&str], reported: &[&str]) -> Matched {
    let mut seen: Vec<&str> = Vec::new();
    let counts = reported
        .iter()
        .map(|r| {
            let fits = expected.contains(r) && !seen.contains(r);
            seen.push(r);
            fits
        })
        .collect();
    let missing = expected
        .iter()
        .filter(|e| !reported.contains(e))
        .map(|e| (*e).to_string())
        .collect();
    Matched { counts, missing }
}

/// Whether a run may be a pass by its counted kernels: the kernels that accepted (`accepted`, by
/// name, as many times as they accepted) are exactly the environment's counted kernels
/// (`expected`), each once, and there is at least one.
pub fn pass_holds(expected: &[&str], accepted: &[&str]) -> bool {
    let mut a: Vec<&str> = accepted.to_vec();
    a.sort_unstable();
    let mut e: Vec<&str> = expected.to_vec();
    e.sort_unstable();
    let distinct = e.windows(2).all(|w| w[0] != w[1]);
    !e.is_empty() && distinct && a == e
}

/// The advisory kernels' mode (decision 10, owner question 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvisoryMode {
    /// Option (a): every advisory kernel checks the assembled closure export before the seal.
    Full,
    /// Option (d): an advisory kernel loads the library image's closure without checking it and
    /// checks only the imported entries and the submission's declarations.
    Trimmed,
}

impl AdvisoryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AdvisoryMode::Full => "full",
            AdvisoryMode::Trimmed => "trimmed",
        }
    }
}

/// How long the backlog may be before the advisory kernels are trimmed: the oldest check whose
/// counted kernels are done and whose run is not sealed.
pub const BACKLOG_TRIM_AFTER: Duration = Duration::from_secs(3600);

/// The mode of an advisory kernel, given the age of the oldest unsealed check with a counted
/// result (`None` when there is none) and whether that kernel's trimmed mode passed ADR 0052
/// decision 3's gate. Option (a) until the backlog passes an hour, then (d), each kernel once its
/// change has passed the gate.
pub fn advisory_mode(backlog: Option<Duration>, trimmed_qualified: bool) -> AdvisoryMode {
    match backlog {
        Some(age) if age > BACKLOG_TRIM_AFTER && trimmed_qualified => AdvisoryMode::Trimmed,
        _ => AdvisoryMode::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_check::Via;
    use crate::export_check::tests::sample_request;
    use KernelEnd::*;

    fn lane() -> Attempt {
        Attempt {
            number: 1,
            path: Path::Lane,
            limit: Limit::Check,
            why: None,
        }
    }

    #[test]
    fn a_check_takes_the_lane_only_when_a_slot_is_ready() {
        let r = sample_request();
        assert_eq!(first(&r, true), lane());
        let a = first(&r, false);
        assert_eq!(
            (a.path, a.limit, a.why),
            (Path::Batch, Limit::Check, Some(Why::NoSlot))
        );
        let mut item = sample_request();
        item.via = Via::Batch;
        let a = first(&item, true);
        assert_eq!(
            (a.path, a.limit, a.why),
            (Path::Batch, Limit::Check, Some(Why::BatchItem))
        );
    }

    #[test]
    fn only_the_opt_in_on_the_batch_path_gets_the_step_limit() {
        let mut r = sample_request();
        r.kernel_time = KernelTime::Batch;
        assert_eq!(first(&r, true).limit, Limit::Check, "the lane keeps 30 s");
        assert_eq!(first(&r, false).limit, Limit::Step);
        r.via = Via::Batch;
        assert_eq!(first(&r, true).limit, Limit::Step);
        assert!(Limit::Step.reserves() && !Limit::Check.reserves());
        assert_eq!(Limit::Check.cpu_secs(), 30);
        assert_eq!(Limit::Step.cpu_secs(), 1800);
        assert_eq!(advisory_limit(), Duration::from_secs(30));
    }

    #[test]
    fn a_rejection_decides_whatever_else_happened() {
        for others in [Accepted, TimeLimit, Fault] {
            assert_eq!(
                after(KernelTime::Batch, &lane(), &[others, Rejected]),
                Next::Decided(Counted::Rejected)
            );
        }
        assert_eq!(
            after(KernelTime::Check, &lane(), &[Accepted, Accepted]),
            Next::Decided(Counted::Accepted)
        );
    }

    #[test]
    fn no_kernel_is_no_verdict() {
        assert!(matches!(
            after(KernelTime::Check, &lane(), &[]),
            Next::Fault {
                code: Code::Fault,
                ..
            }
        ));
    }

    #[test]
    fn thirty_seconds_without_the_opt_in_is_a_fault_with_its_code() {
        for attempt in [
            lane(),
            Attempt {
                number: 1,
                path: Path::Batch,
                limit: Limit::Check,
                why: Some(Why::BatchItem),
            },
            Attempt {
                number: 2,
                path: Path::Batch,
                limit: Limit::Check,
                why: Some(Why::LaneFault),
            },
        ] {
            let Next::Fault { code, reason } =
                after(KernelTime::Check, &attempt, &[Accepted, TimeLimit])
            else {
                panic!("{attempt:?} retried");
            };
            assert_eq!(code, Code::KernelTimeLimit);
            assert!(reason.contains("kernel_time: \"batch\""), "{reason}");
        }
    }

    #[test]
    fn thirty_seconds_in_the_lane_with_the_opt_in_runs_once_more_with_the_step_limit() {
        assert_eq!(
            after(KernelTime::Batch, &lane(), &[TimeLimit, Accepted]),
            Next::Retry(Attempt {
                number: 2,
                path: Path::Batch,
                limit: Limit::Step,
                why: Some(Why::LaneTimeLimit),
            })
        );
        let step = Attempt {
            number: 2,
            path: Path::Batch,
            limit: Limit::Step,
            why: Some(Why::LaneTimeLimit),
        };
        let Next::Fault { code, reason } = after(KernelTime::Batch, &step, &[TimeLimit, Accepted])
        else {
            panic!("the step limit retried");
        };
        assert_eq!(code, Code::KernelTimeLimit);
        assert!(reason.contains("step limit"));
    }

    #[test]
    fn a_fault_in_the_lane_runs_once_more_on_the_batch_path_and_a_second_ends_it() {
        for kt in [KernelTime::Check, KernelTime::Batch] {
            let Next::Retry(again) = after(kt, &lane(), &[Fault, Accepted]) else {
                panic!("a lane fault was not retried");
            };
            assert_eq!(again.number, 2);
            assert_eq!(again.path, Path::Batch);
            assert_eq!(again.why, Some(Why::LaneFault));
            assert_eq!(again.limit == Limit::Step, kt == KernelTime::Batch);
            assert!(matches!(
                after(kt, &again, &[Fault, Accepted]),
                Next::Fault {
                    code: Code::Fault,
                    ..
                }
            ));
        }
        let item = Attempt {
            number: 1,
            path: Path::Batch,
            limit: Limit::Check,
            why: Some(Why::BatchItem),
        };
        assert!(matches!(
            after(KernelTime::Check, &item, &[Fault, Accepted]),
            Next::Fault {
                code: Code::Fault,
                ..
            }
        ));
    }

    #[test]
    fn a_kernel_at_its_limit_is_no_verdict_whatever_its_exit_code() {
        let limit = Duration::from_secs(30);
        let e = |exit_code, cpu_ms, timed_out, fault| Ended {
            exit_code,
            cpu_ms,
            wall_ms: 0,
            timed_out,
            fault,
        };
        assert_eq!(classify(e(Some(0), 120, false, false), limit), Accepted);
        assert_eq!(classify(e(Some(1), 120, false, false), limit), Rejected);
        assert_eq!(classify(e(Some(0), 30_000, false, false), limit), TimeLimit);
        assert_eq!(classify(e(Some(1), 31_000, false, false), limit), TimeLimit);
        assert_eq!(classify(e(Some(0), 10, true, false), limit), TimeLimit);
        assert_eq!(classify(e(None, 10, false, false), limit), Fault);
        assert_eq!(classify(e(Some(0), 10, false, true), limit), Fault);
        assert_eq!(classify(e(Some(1), 40_000, true, true), limit), Fault);
    }

    #[test]
    fn a_kernel_without_a_cpu_time_is_judged_and_charged_by_its_wall_time() {
        let limit = Duration::from_secs(30);
        // Kubernetes reports no CPU time: a kernel that took 50 s of wall time and exited 0 did
        // not accept within its limit.
        let slow = Ended {
            exit_code: Some(0),
            cpu_ms: 0,
            wall_ms: 50_000,
            timed_out: false,
            fault: false,
        };
        assert_eq!(classify(slow, limit), TimeLimit);
        assert_eq!(slow.used_ms(limit), 50_000);
        let quick = Ended {
            wall_ms: 1_200,
            ..slow
        };
        assert_eq!(classify(quick, limit), Accepted);
        assert_eq!(quick.used_ms(limit), 1_200);
        // CPU past wall time (more than one thread) is what it used.
        let threads = Ended {
            cpu_ms: 31_000,
            wall_ms: 20_000,
            ..slow
        };
        assert_eq!(classify(threads, limit), TimeLimit);
        assert_eq!(threads.used_ms(limit), 31_000);
        // Ended at its deadline before either time says so: charged the whole limit.
        let killed = Ended {
            exit_code: None,
            cpu_ms: 0,
            wall_ms: 12_000,
            timed_out: true,
            fault: false,
        };
        assert_eq!(classify(killed, limit), TimeLimit);
        assert_eq!(killed.used_ms(Duration::from_secs(1800)), 1_800_000);
    }

    #[test]
    fn every_counted_kernel_reports_exactly_once() {
        let expected = ["lean4checker", "nanoda"];
        assert_eq!(
            matched(&expected, &["nanoda", "lean4checker"]),
            Matched {
                counts: vec![true, true],
                missing: vec![]
            }
        );
        // A path that reports one kernel leaves the other missing.
        assert_eq!(
            matched(&expected, &["lean4checker"]),
            Matched {
                counts: vec![true],
                missing: vec!["nanoda".into()]
            }
        );
        // A second report of one kernel, and a kernel the environment does not count.
        assert_eq!(
            matched(&expected, &["lean4checker", "lean4checker", "other"]),
            Matched {
                counts: vec![true, false, false],
                missing: vec!["nanoda".into()]
            }
        );
        assert_eq!(
            matched(&expected, &[]),
            Matched {
                counts: vec![],
                missing: vec!["lean4checker".into(), "nanoda".into()]
            }
        );
    }

    #[test]
    fn a_pass_needs_every_counted_kernel_and_no_other() {
        let expected = ["lean4checker", "nanoda"];
        assert!(pass_holds(&expected, &["nanoda", "lean4checker"]));
        assert!(!pass_holds(&expected, &["lean4checker"]));
        assert!(!pass_holds(&expected, &["lean4checker", "lean4checker"]));
        assert!(!pass_holds(&expected, &["lean4checker", "nanoda", "other"]));
        assert!(!pass_holds(
            &expected,
            &["lean4checker", "nanoda", "nanoda"]
        ));
        assert!(!pass_holds(&[], &[]));
        assert!(!pass_holds(&["a", "a"], &["a", "a"]));
    }

    #[test]
    fn the_advisory_kernels_are_trimmed_only_past_an_hour_and_once_qualified() {
        let hour = Duration::from_secs(3600);
        assert_eq!(advisory_mode(None, true), AdvisoryMode::Full);
        assert_eq!(advisory_mode(Some(hour), true), AdvisoryMode::Full);
        let past = hour + Duration::from_secs(1);
        assert_eq!(advisory_mode(Some(past), false), AdvisoryMode::Full);
        assert_eq!(advisory_mode(Some(past), true), AdvisoryMode::Trimmed);
    }
}
