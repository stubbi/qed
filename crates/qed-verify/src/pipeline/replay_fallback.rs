//! A resource fault in a shared module replay may reflect the size of the union of otherwise
//! admissible import closures. Retry the complete list once as single-module processes, without
//! changing the input, the memory limit, the binary, or what counts as acceptance.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use super::{Command, Executor, Outcome};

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

fn attempt(outcome: &Outcome) -> Value {
    json!({
        "exit_code": outcome.exit_code,
        "signal": outcome.signal,
        "out_of_memory_limit_bytes": outcome.out_of_memory,
        "timed_out": outcome.timed_out,
        "wall_ms": outcome.wall_ms,
        "cpu_ms": outcome.cpu_ms,
        "peak_memory_bytes": outcome.peak_memory_bytes,
        "log_incomplete": outcome.log_incomplete,
    })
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
    if first.out_of_memory.is_none() || first.timed_out || first.sandbox_error.is_some() {
        return plain(Ok(first));
    }

    // The second attempt shares the first attempt's budget. Round down to whole seconds, as a
    // Kubernetes Job's deadline is specified in seconds. Some executors raise short deadlines;
    // do not retry when the remaining budget is below the executor's enforceable minimum.
    let elapsed = start.elapsed().max(Duration::from_millis(first.wall_ms));
    let remaining = cmd.timeout.saturating_sub(elapsed).as_secs();
    let mut evidence = json!({
        "first": attempt(&first),
        "fallback_command": fallback.recorded_argv,
        "timeout_remaining_secs": remaining,
        "second": null,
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

    let _ = log
        .send(
            format!(
                "\n[qed: shared import exceeded the memory limit; replaying every module separately]\n$ {}\n",
                fallback.recorded_argv.join(" ")
            )
            .into_bytes(),
        )
        .await;
    // Only argv and the remaining time differ. The same read-only sealed inputs, isolation,
    // environment, stage, binary and memory limit apply to the complete second attempt.
    let result = executor
        .run(
            Command {
                argv: fallback.argv,
                timeout: Duration::from_secs(remaining),
                ..cmd
            },
            log,
        )
        .await;
    let outcome = match result {
        Ok(second) => {
            evidence["second"] = attempt(&second);
            Ok(Outcome {
                wall_ms: first.wall_ms.saturating_add(second.wall_ms),
                cpu_ms: first.cpu_ms.saturating_add(second.cpu_ms),
                peak_memory_bytes: first.peak_memory_bytes.max(second.peak_memory_bytes),
                log_incomplete: first.log_incomplete || second.log_incomplete,
                log_transport_interrupted: first.log_transport_interrupted
                    || second.log_transport_interrupted,
                ..second
            })
        }
        // In particular preserve NoRoom, so the worker defers the entire run rather than
        // persisting a verdict based on the first, incomplete attempt.
        Err(err) => Err(err),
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
        outcomes: Mutex<VecDeque<Outcome>>,
        commands: Mutex<Vec<Command>>,
        minimum: Duration,
    }

    #[async_trait]
    impl Executor for Fake {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            self.commands.lock().unwrap().push(cmd);
            self.outcomes
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected attempt"))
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
        let fake = Fake {
            outcomes: Mutex::new(outcomes.into()),
            commands: Mutex::new(vec![]),
            minimum,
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
