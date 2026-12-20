//! An account's monthly kernel-CPU budget (ADR 0056, decision 4; owner question 6).
//!
//! Only a request with `kernel_time: "batch"` takes kernel time past 30 s, and only from its
//! account's budget, 0 hours by default. When such an attempt starts it reserves
//! [`RESERVATION_SECS`]: both counted kernels to the step limit past their first 30 s. It starts
//! only when the budget has that much left. When it ends, the budget is charged with every
//! kernel-second past the first 30 s of each counted kernel ([`charge_secs`]) and the rest of the
//! reservation returns. Attempts that run at once therefore never overdraw the budget. Advisory
//! kernels are never charged: the opt-in buys counted kernel time only.
//!
//! Budgets run by the calendar month in UTC and renew at its end ([`renews_at`]).

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};

use super::{KERNEL_CPU_SECS, STEP_LIMIT_SECS};

/// The counted kernels of a profile this path serves. Both v4.33.1 profiles count two:
/// `qed-leanchecker` and `qed-lean4lean` (decision 5).
pub const COUNTED_KERNELS: i64 = 2;

/// What an attempt with the opt-in reserves when it starts: each counted kernel to the step limit,
/// past its first 30 s. 2 × 1,770 s.
pub const RESERVATION_SECS: i64 = COUNTED_KERNELS * (STEP_LIMIT_SECS - KERNEL_CPU_SECS) as i64;

/// The first day of the UTC month that holds `at`: the month a reservation and a charge count in.
pub fn month_of(at: DateTime<Utc>) -> NaiveDate {
    NaiveDate::from_ymd_opt(at.year(), at.month(), 1).unwrap_or(NaiveDate::MIN)
}

/// When the budget of the month that holds `at` renews: the start of the next UTC month.
pub fn renews_at(at: DateTime<Utc>) -> DateTime<Utc> {
    let (y, m) = if at.month() == 12 {
        (at.year() + 1, 1)
    } else {
        (at.year(), at.month() + 1)
    };
    Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0)
        .single()
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// The seconds to charge for an attempt whose counted kernels used `used_ms` each, as
/// `rules::Ended::used_ms` measures it (the larger of CPU and wall time, the whole limit for a
/// kernel ended at its deadline): every kernel-second past the first 30 s of each, rounded up, and
/// never more than the reservation.
pub fn charge_secs(used_ms: &[u64]) -> i64 {
    let free_ms = KERNEL_CPU_SECS * 1000;
    let past: u64 = used_ms
        .iter()
        .map(|ms| ms.saturating_sub(free_ms).div_ceil(1000))
        .sum();
    i64::try_from(past)
        .unwrap_or(i64::MAX)
        .min(RESERVATION_SECS)
}

/// What is left of a budget of `budget_secs` with `reserved_secs` held and `charged_secs` spent.
pub fn left(budget_secs: i64, reserved_secs: i64, charged_secs: i64) -> i64 {
    budget_secs
        .saturating_sub(reserved_secs)
        .saturating_sub(charged_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reservation_is_both_kernels_to_the_step_limit_past_30_s() {
        assert_eq!(RESERVATION_SECS, 3540);
    }

    #[test]
    fn a_charge_counts_only_seconds_past_30_s_of_each_kernel() {
        assert_eq!(charge_secs(&[]), 0);
        assert_eq!(charge_secs(&[29_000, 30_000]), 0);
        assert_eq!(charge_secs(&[30_001, 0]), 1);
        assert_eq!(charge_secs(&[31_000, 95_500]), 1 + 66);
        // Never more than was reserved, whatever a kernel reports.
        assert_eq!(charge_secs(&[u64::MAX, u64::MAX]), RESERVATION_SECS);
        assert_eq!(charge_secs(&[1_800_000, 1_800_000]), RESERVATION_SECS);
    }

    #[test]
    fn budgets_run_by_the_utc_month() {
        let at = Utc.with_ymd_and_hms(2026, 12, 19, 22, 30, 0).unwrap();
        assert_eq!(month_of(at), NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(
            renews_at(at),
            Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
        );
        let at = Utc.with_ymd_and_hms(2027, 2, 28, 23, 59, 59).unwrap();
        assert_eq!(
            renews_at(at),
            Utc.with_ymd_and_hms(2027, 3, 1, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn what_is_left_never_counts_a_reservation_twice() {
        assert_eq!(left(3600, 0, 0), 3600);
        assert_eq!(left(3600, RESERVATION_SECS, 0), 60);
        assert_eq!(left(3600, 0, 4000), -400);
    }
}
