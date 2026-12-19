//! Policy for one selected counted replay's reduced-memory attempt.

use qed_verify::local::Outcome;
use qed_verify::telemetry::CanaryFailure as Failure;
use std::time::Duration;

pub(super) fn failure(o: &Outcome) -> Option<Failure> {
    if o.out_of_memory.is_some() {
        Some(Failure::OutOfMemory)
    } else if o.timed_out {
        Some(Failure::Timeout)
    } else if o.sandbox_error.is_some() {
        Some(Failure::Fault)
    } else if o.signal.is_some() {
        Some(Failure::Signal)
    } else {
        match o.exit_code {
            Some(0) => None,
            Some(_) => Some(Failure::ExitCode),
            None => Some(Failure::MissingExitCode),
        }
    }
}

pub(super) fn remaining(timeout: Duration, elapsed: Duration, wall_ms: u64) -> Duration {
    Duration::from_secs(
        timeout
            .saturating_sub(elapsed.max(Duration::from_millis(wall_ms)))
            .as_secs(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_verify::local::Outcome;

    #[test]
    fn only_a_successful_process_can_end_at_the_reduced_limit() {
        assert_eq!(
            failure(&Outcome {
                exit_code: Some(0),
                ..Default::default()
            }),
            None
        );
        for (outcome, why) in [
            (
                Outcome {
                    exit_code: Some(1),
                    ..Default::default()
                },
                Failure::ExitCode,
            ),
            (
                Outcome {
                    exit_code: Some(2),
                    ..Default::default()
                },
                Failure::ExitCode,
            ),
            (
                Outcome {
                    signal: Some(9),
                    out_of_memory: Some(0),
                    ..Default::default()
                },
                Failure::OutOfMemory,
            ),
            (
                Outcome {
                    signal: Some(9),
                    ..Default::default()
                },
                Failure::Signal,
            ),
            (
                Outcome {
                    timed_out: true,
                    ..Default::default()
                },
                Failure::Timeout,
            ),
            (
                Outcome {
                    sandbox_error: Some("the step could not start".into()),
                    ..Default::default()
                },
                Failure::Fault,
            ),
            (Outcome::default(), Failure::MissingExitCode),
        ] {
            assert_eq!(failure(&outcome), Some(why));
        }
    }

    #[tokio::test]
    async fn final_retry_prefix_is_separate_from_the_complete_log() {
        let (log, mut rx) = tokio::sync::mpsc::channel(8);
        log.send(b"first attempt\n".to_vec()).await.unwrap();
        let outcome = qed_verify::local::capture_retry_log(&log, |retry_log| async move {
            retry_log.send(b"final attempt\n".to_vec()).await.unwrap();
            Ok(Outcome {
                exit_code: Some(1),
                ..Default::default()
            })
        })
        .await
        .unwrap();
        assert_eq!(
            outcome.retry_log_head.as_deref(),
            Some(b"final attempt\n".as_slice())
        );
        assert_eq!(rx.try_recv().unwrap(), b"first attempt\n");
        assert_eq!(rx.try_recv().unwrap(), b"final attempt\n");
    }

    #[test]
    fn budget_never_rounds_up_or_ignores_elapsed_work() {
        assert_eq!(
            remaining(Duration::from_secs(120), Duration::from_millis(60_001), 10),
            Duration::from_secs(59)
        );
        assert_eq!(
            remaining(Duration::from_secs(120), Duration::from_secs(20), 70_001),
            Duration::from_secs(49)
        );
        assert_eq!(
            remaining(Duration::from_secs(60), Duration::from_secs(70), 0),
            Duration::ZERO
        );
    }
}
