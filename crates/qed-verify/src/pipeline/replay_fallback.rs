//! A resource fault in a shared module replay may reflect the size of the union of otherwise
//! admissible import closures. Retry the complete list once as single-module processes, without
//! changing the input, the memory limit, the binary, or what counts as acceptance. An end the
//! cluster's runtime also gives a memory kill (`Outcome::runtime_error_exit`) retries it too.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use super::{Command, Executor, Outcome};
use crate::telemetry::{KubernetesStepTiming, KubernetesTimingError};

/// The bounded second attempt. Its arguments come from the same trusted kernel profile, expanded
/// once per module in the same order.
pub(super) struct Fallback {
    pub argv: Vec<String>,
    pub recorded_argv: Vec<String>,
}

pub(super) struct Replay {
    pub outcome: anyhow::Result<Outcome>,
    pub evidence: Option<Value>,
    pub retried: bool,
    /// Resource use to retain if the second executor invocation returns an error.
    pub prior_usage: Outcome,
}

fn attempt(outcome: &Outcome, mode: &str) -> Value {
    json!({
        "module_replay_mode": mode,
        "exit_code": outcome.exit_code,
        "signal": outcome.signal,
        "out_of_memory_limit_bytes": outcome.out_of_memory,
        "runtime_error_exit": outcome.runtime_error_exit,
        "timed_out": outcome.timed_out,
        "wall_ms": outcome.wall_ms,
        "cpu_ms": outcome.cpu_ms,
        "peak_memory_bytes": outcome.peak_memory_bytes,
        "log_incomplete": outcome.log_incomplete,
    })
}

fn combined_timings(
    first: Option<KubernetesStepTiming>,
    later: Option<KubernetesStepTiming>,
) -> Option<KubernetesStepTiming> {
    match (first, later) {
        (Some(mut first), Some(later)) => {
            first.append_attempts(later);
            Some(first)
        }
        (Some(mut known), None) | (None, Some(mut known)) => {
            // Preserve known phases, but do not claim aggregate samples for both invocations.
            known.cpu_ms = None;
            known.peak_memory_bytes = None;
            Some(known)
        }
        (None, None) => None,
    }
}

/// Build the recorder's outcome for an executor error, without consuming or replacing the
/// original typed error. An attempted fallback may have phases even if it cannot return a
/// process outcome. Keep those phases after the first invocation's phases and retain the
/// first invocation's known legacy usage.
pub(super) fn fault_outcome(prior: Outcome, retried: bool, error: &anyhow::Error) -> Outcome {
    let timing = KubernetesTimingError::timing(error).cloned();
    Outcome {
        wall_ms: prior.wall_ms,
        cpu_ms: prior.cpu_ms,
        peak_memory_bytes: prior.peak_memory_bytes,
        log_incomplete: true,
        log_transport_interrupted: true,
        kubernetes_timing: if retried {
            combined_timings(prior.kubernetes_timing, timing)
        } else {
            timing
        },
        ..Outcome::default()
    }
}

pub(super) async fn run(
    executor: &dyn Executor,
    cmd: Command,
    fallback: Option<Fallback>,
    log: Sender<Vec<u8>>,
) -> Replay {
    let plain = |outcome| Replay {
        outcome,
        evidence: None,
        retried: false,
        prior_usage: Outcome::default(),
    };
    let Some(fallback) = fallback else {
        return plain(executor.run(cmd, log).await);
    };
    let start = Instant::now();
    let first = match executor.run(cmd.clone(), log.clone()).await {
        Ok(outcome) => outcome,
        Err(err) => return plain(Err(err)),
    };
    if !first.may_be_out_of_memory() || first.timed_out || first.sandbox_error.is_some() {
        return plain(Ok(first));
    }

    // The second attempt shares the first attempt's budget. Round down to whole seconds, as a
    // Kubernetes Job's deadline is specified in seconds. Some executors raise short deadlines;
    // do not retry when the remaining budget is below the executor's enforceable minimum.
    // A member of a pair group waited for its batch before it ran; that wait is not the step's
    // own time, so its budget counts only what it ran (ADR 0046).
    let observed = Instant::now();
    let elapsed = if first.batch.is_some() {
        Duration::from_millis(first.wall_ms)
    } else {
        observed
            .saturating_duration_since(start)
            .max(Duration::from_millis(first.wall_ms))
    };
    let remaining = cmd.timeout.saturating_sub(elapsed).as_secs();
    let tier = cmd.replay_memory_canary;
    let mut evidence = json!({
        "first": attempt(&first, "shared"),
        "fallback_command": fallback.recorded_argv,
        "fallback_mode": "per-module",
        "timeout_remaining_secs": remaining,
        "second": null,
        "kubernetes_attempt_counts": {
            "shared": first.kubernetes_timing.as_ref().map(|t| t.attempts.len()),
            "per_module": null,
        },
    });
    let minimum = executor.minimum_step_timeout();
    if remaining == 0 || Duration::from_secs(remaining) < minimum {
        evidence["skipped_reason"] = json!("insufficient enforceable step time remains");
        evidence["minimum_timeout_secs"] = json!(minimum.as_secs());
        return Replay {
            outcome: Ok(first),
            evidence: Some(evidence),
            retried: false,
            prior_usage: Outcome::default(),
        };
    }

    let retry_deadline = if tier {
        // Carry the remaining budget, including any wait to send the log or prepare the next
        // Job, to the executor. A stale duration must not start a late singleton replay.
        let Some(deadline) = observed.checked_add(Duration::from_secs(remaining)) else {
            evidence["skipped_reason"] = json!("absolute retry deadline is out of range");
            return Replay {
                outcome: Ok(first),
                evidence: Some(evidence),
                retried: false,
                prior_usage: Outcome::default(),
            };
        };
        Some(deadline)
    } else {
        cmd.replay_retry_deadline
    };

    let notice = if first.out_of_memory.is_some() {
        "shared import exceeded the memory limit; replaying every module separately".to_string()
    } else {
        format!(
            "the shared replay ended with exit code 128. {}. It replays every module separately",
            crate::local::RUNTIME_ERROR_WHY
        )
    };
    let _ = log
        .send(
            format!(
                "\n[qed: {notice}]\n$ {}\n",
                fallback.recorded_argv.join(" ")
            )
            .into_bytes(),
        )
        .await;
    // The read-only sealed inputs, isolation, environment, stage and binary stay the same.
    // A reduced-tier trial has already been followed by a full-tier invocation if it failed.
    // Any subsequent singleton fallback must run at the full limit too.
    let retry = Command {
        argv: fallback.argv,
        timeout: Duration::from_secs(remaining),
        memory: if tier { None } else { cmd.memory },
        replay_memory_canary: false,
        replay_retry_deadline: retry_deadline,
        ..cmd
    };
    let result = if tier {
        crate::local::capture_retry_log(&log, |retry_log| executor.run(retry, retry_log)).await
    } else {
        executor.run(retry, log).await
    };
    let outcome = match result {
        Ok(mut second) => {
            evidence["second"] = attempt(&second, "per-module");
            evidence["kubernetes_attempt_counts"]["per_module"] =
                json!(second.kubernetes_timing.as_ref().map(|t| t.attempts.len()));
            let kubernetes_timing = combined_timings(
                first.kubernetes_timing.clone(),
                second.kubernetes_timing.take(),
            );
            Ok(Outcome {
                wall_ms: first.wall_ms.saturating_add(second.wall_ms),
                cpu_ms: first.cpu_ms.saturating_add(second.cpu_ms),
                peak_memory_bytes: first.peak_memory_bytes.max(second.peak_memory_bytes),
                log_incomplete: first.log_incomplete || second.log_incomplete,
                log_transport_interrupted: first.log_transport_interrupted
                    || second.log_transport_interrupted,
                kubernetes_timing,
                ..second
            })
        }
        // In particular preserve NoRoom, so the worker defers the entire run rather than
        // persisting a verdict based on the first, incomplete attempt.
        Err(err) => {
            evidence["kubernetes_attempt_counts"]["per_module"] =
                json!(KubernetesTimingError::timing(&err).map(|t| t.attempts.len()));
            Err(err)
        }
    };
    Replay {
        outcome,
        evidence: Some(evidence),
        retried: true,
        prior_usage: first,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;

    struct Fake {
        outcomes: Mutex<VecDeque<anyhow::Result<Outcome>>>,
        commands: Mutex<Vec<Command>>,
        minimum: Duration,
        /// How long the first command waits before it runs, as a group member waits for its
        /// batch.
        wait: Duration,
    }

    #[async_trait]
    impl Executor for Fake {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            let first = self.commands.lock().unwrap().is_empty();
            if first {
                tokio::time::sleep(self.wait).await;
            }
            self.commands.lock().unwrap().push(cmd);
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(anyhow::anyhow!("unexpected attempt")))
        }

        fn minimum_step_timeout(&self) -> Duration {
            self.minimum
        }

        fn sandbox(&self) -> String {
            "fake".into()
        }

        fn image(&self) -> String {
            "fake".into()
        }

        fn host(&self) -> String {
            "fake".into()
        }
    }

    fn oom(wall_ms: u64) -> Outcome {
        Outcome {
            exit_code: Some(137),
            out_of_memory: Some(10 << 30),
            wall_ms,
            cpu_ms: 1200,
            peak_memory_bytes: 10 << 30,
            ..Outcome::default()
        }
    }

    fn complete(code: i32) -> Outcome {
        Outcome {
            exit_code: Some(code),
            wall_ms: 500,
            cpu_ms: 600,
            peak_memory_bytes: 4 << 30,
            ..Outcome::default()
        }
    }

    async fn execute(outcomes: Vec<Outcome>, capable: bool) -> (Replay, Vec<Command>) {
        execute_with_minimum(outcomes, capable, Duration::ZERO).await
    }

    async fn execute_with_minimum(
        outcomes: Vec<Outcome>,
        capable: bool,
        minimum: Duration,
    ) -> (Replay, Vec<Command>) {
        execute_results(outcomes.into_iter().map(Ok).collect(), capable, minimum).await
    }

    async fn execute_results(
        outcomes: Vec<anyhow::Result<Outcome>>,
        capable: bool,
        minimum: Duration,
    ) -> (Replay, Vec<Command>) {
        let fake = Fake {
            outcomes: Mutex::new(outcomes.into()),
            commands: Mutex::new(vec![]),
            minimum,
            wait: Duration::ZERO,
        };
        let command = Command {
            argv: vec!["kernel".into(), "One".into(), "Two".into()],
            cwd: "/tmp".into(),
            ro: vec![PathBuf::from("/sealed")],
            env: vec![("LEAN_PATH".into(), "/sealed".into())],
            memory: Some(10 << 30),
            timeout: Duration::from_secs(10),
            ..Command::default()
        };
        let fallback = capable.then(|| Fallback {
            argv: vec!["single-module-loop".into(), "One".into(), "Two".into()],
            recorded_argv: vec!["single-module-loop".into(), "One".into(), "Two".into()],
        });
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let replay = run(&fake, command, fallback, tx).await;
        (replay, fake.commands.into_inner().unwrap())
    }

    /// Review of #268, round 2, L4: a group member's wait for its batch does not use up its own
    /// budget for the per-module retry; a step alone's wait does, as before.
    #[tokio::test]
    async fn a_wait_for_the_batch_is_not_the_steps_own_time() {
        for in_batch in [true, false] {
            let mut first = oom(500);
            if in_batch {
                first.batch = Some(crate::group::BatchPlacement {
                    id: "b".into(),
                    members: 2,
                    position: 0,
                    sandbox: "fake".into(),
                });
            }
            let fake = Fake {
                outcomes: Mutex::new(vec![Ok(first), Ok(complete(0))].into()),
                commands: Mutex::new(vec![]),
                minimum: Duration::ZERO,
                wait: Duration::from_millis(2500),
            };
            let command = Command {
                argv: vec!["kernel".into(), "One".into()],
                timeout: Duration::from_secs(3),
                ..Command::default()
            };
            let fallback = Some(Fallback {
                argv: vec!["single-module-loop".into(), "One".into()],
                recorded_argv: vec!["single-module-loop".into(), "One".into()],
            });
            let (tx, _rx) = tokio::sync::mpsc::channel(4);
            let replay = run(&fake, command, fallback, tx).await;
            let commands = fake.commands.into_inner().unwrap();
            assert_eq!(commands.len(), if in_batch { 2 } else { 1 }, "{in_batch}");
            if in_batch {
                assert_eq!(commands[1].timeout, Duration::from_secs(2));
                assert!(replay.outcome.unwrap().ok());
            }
        }
    }

    #[tokio::test]
    async fn resource_fault_retries_the_whole_replay_with_the_remaining_budget() {
        let (run, commands) = execute(vec![oom(3000), complete(0)], true).await;
        assert_eq!(commands.len(), 2);
        let (first, second) = (&commands[0], &commands[1]);
        assert_eq!(first.ro, second.ro);
        assert_eq!(first.rw, second.rw);
        assert_eq!(first.env, second.env);
        assert_eq!(first.cwd, second.cwd);
        assert_eq!(first.memory, second.memory);
        assert_eq!(first.network, second.network);
        assert_eq!(first.stage, second.stage);
        assert_eq!(second.argv, ["single-module-loop", "One", "Two"]);
        assert_eq!(second.timeout, Duration::from_secs(7));
        let final_outcome = run.outcome.unwrap();
        assert!(final_outcome.ok());
        assert_eq!(final_outcome.out_of_memory, None);
        assert_eq!(final_outcome.wall_ms, 3500);
        assert_eq!(final_outcome.cpu_ms, 1800);
        assert_eq!(final_outcome.peak_memory_bytes, 10 << 30);
        let evidence = run.evidence.unwrap();
        assert_eq!(evidence["first"]["out_of_memory_limit_bytes"], 10u64 << 30);
        assert_eq!(evidence["second"]["exit_code"], 0);
    }

    fn timing(limits: &[u64], cpu_ms: Option<u64>) -> crate::telemetry::KubernetesStepTiming {
        crate::telemetry::KubernetesStepTiming {
            attempts: limits
                .iter()
                .map(|&limit| crate::telemetry::KubernetesAttemptTiming {
                    memory_limit_bytes: limit,
                    ..Default::default()
                })
                .collect(),
            cpu_ms,
            peak_memory_bytes: cpu_ms.map(|_| 12),
        }
    }

    fn limits(timing: &crate::telemetry::KubernetesStepTiming) -> Vec<u64> {
        timing
            .attempts
            .iter()
            .map(|attempt| attempt.memory_limit_bytes)
            .collect()
    }

    #[tokio::test]
    async fn tier_then_full_shared_oom_falls_back_at_full_memory() {
        // The Kube worker returns the final full shared OOM, retaining both earlier timings.
        let mut first = oom(3000);
        first.kubernetes_timing = Some(timing(&[5 << 30, 10 << 30], None));
        let mut second = complete(0);
        second.kubernetes_timing = Some(timing(&[10 << 30], None));
        let fake = Fake {
            outcomes: Mutex::new([Ok(first), Ok(second)].into()),
            commands: Mutex::new(vec![]),
            minimum: Duration::ZERO,
            wait: Duration::ZERO,
        };
        let command = Command {
            argv: vec!["kernel".into(), "One".into(), "Two".into()],
            memory: Some(crate::local::REPLAY_MEMORY_CANARY_BYTES),
            replay_memory_canary: true,
            stage_codec_canary: true,
            warm_placement_canary: true,
            timeout: Duration::from_secs(10),
            ..Default::default()
        };
        let fallback = Fallback {
            argv: vec!["single-module-loop".into(), "One".into(), "Two".into()],
            recorded_argv: vec!["single-module-loop".into(), "One".into(), "Two".into()],
        };
        let (log, mut rx) = tokio::sync::mpsc::channel(8);
        let (run, ()) = tokio::join!(run(&fake, command, Some(fallback), log), async {
            while rx.recv().await.is_some() {}
        });
        let commands = fake.commands.into_inner().unwrap();
        assert_eq!(commands[0].memory, Some(5 << 30));
        assert!(commands[0].replay_memory_canary);
        assert_eq!(commands[1].memory, None);
        assert!(!commands[1].replay_memory_canary);
        assert!(commands[1].stage_codec_canary);
        assert!(commands[1].warm_placement_canary);
        let deadline = commands[1]
            .replay_retry_deadline
            .expect("full singleton fallback keeps the absolute budget");
        assert!(deadline.saturating_duration_since(Instant::now()) <= commands[1].timeout);
        let final_outcome = run.outcome.unwrap();
        assert_eq!(final_outcome.exit_code, Some(0));
        assert_eq!(
            limits(&final_outcome.kubernetes_timing.unwrap()),
            [5 << 30, 10 << 30, 10 << 30]
        );
    }

    #[tokio::test]
    async fn shared_then_singleton_appends_all_kubernetes_attempts_in_order() {
        let mut first = oom(3000);
        first.kubernetes_timing = Some(timing(&[1, 2], Some(3)));
        let mut second = complete(0);
        second.kubernetes_timing = Some(timing(&[3, 4], None));
        second.container_wall_ms = Some(100);
        let (run, _) = execute(vec![first, second], true).await;
        let outcome = run.outcome.unwrap();
        assert_eq!(outcome.container_wall_ms, Some(100));
        assert_eq!(outcome.wall_ms, 3500);
        let timing = outcome.kubernetes_timing.unwrap();
        assert_eq!(limits(&timing), [1, 2, 3, 4]);
        assert_eq!(timing.cpu_ms, None);
        assert_eq!(timing.peak_memory_bytes, None);
        let ev = run.evidence.unwrap();
        assert_eq!(ev["first"]["module_replay_mode"], "shared");
        assert_eq!(ev["second"]["module_replay_mode"], "per-module");
        assert_eq!(
            ev["kubernetes_attempt_counts"],
            json!({"shared":2,"per_module":2})
        );
    }

    #[tokio::test]
    async fn failed_singleton_invocation_keeps_first_usage_error_chain_and_both_timings() {
        use crate::telemetry::KubernetesTimingError;
        let mut first = oom(3000);
        first.kubernetes_timing = Some(timing(&[1, 2], Some(3)));
        let error: anyhow::Error = KubernetesTimingError::new(
            std::io::Error::other("the cluster refused the Job").into(),
            timing(&[3], None),
        )
        .into();
        let (run, _) = execute_results(vec![Ok(first), Err(error)], true, Duration::ZERO).await;
        let error = run.outcome.unwrap_err();
        assert!(error.chain().any(|cause| cause.is::<std::io::Error>()));
        assert_eq!(error.to_string(), "the cluster refused the Job");
        assert_eq!(
            run.evidence.unwrap()["kubernetes_attempt_counts"],
            json!({"shared":2,"per_module":1})
        );
        let outcome = fault_outcome(run.prior_usage, run.retried, &error);
        assert_eq!(outcome.wall_ms, 3000);
        assert_eq!(outcome.cpu_ms, 1200);
        assert_eq!(outcome.peak_memory_bytes, 10 << 30);
        assert!(outcome.log_incomplete && outcome.log_transport_interrupted);
        let timing = outcome.kubernetes_timing.unwrap();
        assert_eq!(limits(&timing), [1, 2, 3]);
        assert_eq!(timing.cpu_ms, None);
        assert_eq!(timing.peak_memory_bytes, None);
    }

    #[test]
    fn missing_invocation_timing_remains_unavailable_without_discarding_known_phases() {
        let first = Some(timing(&[1], Some(3)));
        for combined in [
            combined_timings(first.clone(), None),
            combined_timings(None, first),
        ] {
            let timing = combined.unwrap();
            assert_eq!(limits(&timing), [1]);
            assert_eq!(timing.cpu_ms, None);
            assert_eq!(timing.peak_memory_bytes, None);
        }
        assert!(combined_timings(None, None).is_none());
    }

    #[tokio::test]
    async fn a_second_fault_or_rejection_is_final() {
        for second in [oom(1000), complete(1)] {
            let (run, commands) = execute(vec![oom(1000), second.clone()], true).await;
            assert_eq!(commands.len(), 2);
            let final_outcome = run.outcome.unwrap();
            assert_eq!(final_outcome.exit_code, second.exit_code);
            assert_eq!(final_outcome.out_of_memory, second.out_of_memory);
            assert!(!final_outcome.ok());
            assert!(run.retried);
        }
    }

    /// What runsc 20261012.0 under the systemd cgroup driver reports for a memory kill, as the
    /// Kubernetes executor reads it (google/gvisor#14905).
    fn runtime_error(wall_ms: u64) -> Outcome {
        Outcome {
            runtime_error_exit: true,
            wall_ms,
            ..complete(crate::local::RUNTIME_ERROR_EXIT)
        }
    }

    /// An end the cluster's runtime also gives a memory kill retries the whole replay, as a memory
    /// kill does, and is recorded as exit code 128. A second such end is final: no verdict.
    #[tokio::test]
    async fn a_runtime_error_exit_retries_the_whole_replay_and_a_second_is_final() {
        let (run, commands) = execute(vec![runtime_error(3000), complete(0)], true).await;
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[1].argv, ["single-module-loop", "One", "Two"]);
        assert_eq!(commands[1].memory, commands[0].memory);
        assert!(run.retried);
        assert!(run.outcome.unwrap().ok());
        let evidence = run.evidence.unwrap();
        assert_eq!(evidence["first"]["exit_code"], 128);
        assert_eq!(evidence["first"]["runtime_error_exit"], true);
        assert_eq!(evidence["first"]["out_of_memory_limit_bytes"], Value::Null);
        assert_eq!(evidence["second"]["runtime_error_exit"], false);

        let (run, commands) = execute(vec![runtime_error(1000), runtime_error(1000)], true).await;
        assert_eq!(commands.len(), 2);
        let last = run.outcome.unwrap();
        assert_eq!((last.exit_code, last.out_of_memory), (Some(128), None));
        assert!(last.runtime_error_exit && !last.ok());

        // Exit 128 that the executor does not report so, a local process's own, is final.
        let (run, commands) = execute(vec![complete(128)], true).await;
        assert_eq!(commands.len(), 1);
        assert!(!run.retried);
    }

    #[tokio::test]
    async fn no_retry_on_acceptance_rejection_other_fault_legacy_or_exhausted_time() {
        for (first, capable) in [
            (complete(0), true),
            (complete(1), true),
            (complete(2), true),
            (oom(3000), false),
            (oom(10000), true),
            (
                Outcome {
                    timed_out: true,
                    ..oom(3000)
                },
                true,
            ),
        ] {
            let (run, commands) = execute(vec![first.clone()], capable).await;
            assert_eq!(commands.len(), 1);
            assert!(!run.retried);
            assert_eq!(run.outcome.unwrap(), first);
        }
    }

    #[tokio::test]
    async fn retry_must_fit_the_executors_actual_minimum_deadline() {
        let (run, commands) =
            execute_with_minimum(vec![oom(3000)], true, Duration::from_secs(8)).await;
        assert_eq!(commands.len(), 1);
        assert!(!run.retried);
        assert_eq!(run.outcome.unwrap(), oom(3000));
        let evidence = run.evidence.unwrap();
        assert_eq!(evidence["timeout_remaining_secs"], 7);
        assert_eq!(evidence["minimum_timeout_secs"], 8);
    }

    #[tokio::test]
    async fn a_refused_second_attempt_is_not_replaced_by_the_first_outcome() {
        let (run, commands) = execute(vec![oom(3000)], true).await;
        assert_eq!(commands.len(), 2);
        assert!(run.outcome.is_err());
        assert!(run.retried);
        assert_eq!(run.prior_usage.wall_ms, 3000);
        assert_eq!(run.prior_usage.cpu_ms, 1200);
        assert_eq!(run.prior_usage.peak_memory_bytes, 10 << 30);
        assert_eq!(run.evidence.unwrap()["second"], Value::Null);
    }
}
