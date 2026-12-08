//! Bounded polling after the retained log stream ends.

use std::time::Duration;

/// Keep the existing first observation and bound the subsequent accelerated reads by both
/// the number of sleeps and the monotonic time spent in the terminal-status loop.
pub(super) fn delay(fast: bool, rapid_sleeps: &mut u8, elapsed: Duration) -> Duration {
    const NORMAL: Duration = Duration::from_secs(2);
    const FAST: Duration = Duration::from_millis(250);
    if fast && *rapid_sleeps < 8 && elapsed < NORMAL {
        *rapid_sleeps += 1;
        FAST.min(NORMAL.saturating_sub(elapsed))
    } else {
        NORMAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rapid_window_adds_at_most_eight_sleeps() {
        let mut reads = 0;
        let mut elapsed = Duration::ZERO;
        for _ in 0..8 {
            let interval = delay(true, &mut reads, elapsed);
            assert_eq!(interval, Duration::from_millis(250));
            elapsed += interval;
        }
        assert_eq!(elapsed, Duration::from_secs(2));
        assert_eq!(delay(true, &mut reads, elapsed), Duration::from_secs(2));
        // No extra sleeps even if the clock argument is still inside the window.
        assert_eq!(
            delay(true, &mut reads, Duration::ZERO),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn a_slow_api_uses_only_the_remaining_rapid_window() {
        let mut reads = 0;
        assert_eq!(
            delay(true, &mut reads, Duration::from_millis(1900)),
            Duration::from_millis(100)
        );
        assert_eq!(
            delay(true, &mut reads, Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn default_polling_never_uses_the_rapid_window() {
        let mut reads = 0;
        for elapsed in [
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(2),
        ] {
            assert_eq!(delay(false, &mut reads, elapsed), Duration::from_secs(2));
        }
        assert_eq!(reads, 0);
    }
}
