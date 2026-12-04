//! Prices, cost estimates and the calendar months the budget counts in.
//!
//! Amounts are whole micro-dollars (1 USD = 1,000,000), so that sums are exact.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};

use crate::error::ReviewError;

pub const MICRO_PER_USD: u64 = 1_000_000;

/// A provider's list price, in micro-dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Price {
    pub input_per_mtok: u64,
    pub output_per_mtok: u64,
}

impl Price {
    /// `4:20` is 4 USD per million input tokens and 20 USD per million output tokens.
    pub fn parse(value: &str) -> Result<Price, ReviewError> {
        let (i, o) = value.split_once(':').ok_or_else(|| {
            ReviewError::Config(format!(
                "{value:?} is not a price such as 4:20 (USD per million input and output tokens)."
            ))
        })?;
        Ok(Price {
            input_per_mtok: parse_usd(i)?,
            output_per_mtok: parse_usd(o)?,
        })
    }

    /// The cost of a call, rounded up to the next micro-dollar.
    pub fn cost(&self, input_tokens: u64, output_tokens: u64) -> u64 {
        let total = u128::from(input_tokens) * u128::from(self.input_per_mtok)
            + u128::from(output_tokens) * u128::from(self.output_per_mtok);
        u64::try_from(total.div_ceil(1_000_000)).unwrap_or(u64::MAX)
    }
}

/// Prices by `provider/model`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PriceTable(BTreeMap<String, Price>);

impl PriceTable {
    pub fn insert(&mut self, provider: &str, model: &str, price: Price) {
        self.0.insert(format!("{provider}/{model}"), price);
    }

    pub fn get(&self, provider: &str, model: &str) -> Result<Price, ReviewError> {
        self.0
            .get(&format!("{provider}/{model}"))
            .copied()
            .ok_or_else(|| ReviewError::PriceUnknown {
                provider: provider.into(),
                model: model.into(),
            })
    }
}

/// `12.5` USD as micro-dollars, with at most six decimal places.
pub fn parse_usd(value: &str) -> Result<u64, ReviewError> {
    let bad = || ReviewError::Config(format!("{value:?} is not an amount in USD such as 12.50."));
    let v = value.trim();
    let (whole, fraction) = v.split_once('.').unwrap_or((v, ""));
    if whole.is_empty()
        || fraction.len() > 6
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let whole: u64 = whole.parse().map_err(|_| bad())?;
    let fraction: u64 = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<6}").parse().map_err(|_| bad())?
    };
    whole
        .checked_mul(MICRO_PER_USD)
        .and_then(|w| w.checked_add(fraction))
        .ok_or_else(bad)
}

/// `$12.345678` from micro-dollars, for messages.
pub fn usd(micro: u64) -> String {
    format!("${}.{:06}", micro / MICRO_PER_USD, micro % MICRO_PER_USD)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// A token count no byte-level tokenizer goes above for this text: one token per byte, plus room
/// for the message framing. Lean source is full of three-byte symbols, so a tighter guess could
/// fall short; the reservation is settled at the real count afterwards.
pub fn input_tokens_upper_bound(texts: &[&str]) -> u64 {
    let bytes: usize = texts.iter().map(|t| t.len()).sum();
    u64::try_from(bytes).unwrap_or(u64::MAX).saturating_add(256)
}

/// The first day of `now`'s month, UTC.
pub fn month_of(now: DateTime<Utc>) -> NaiveDate {
    now.date_naive().with_day(1).unwrap_or(now.date_naive())
}

/// Midnight UTC on the first day of the next month: when a waiting review is tried again.
pub fn next_month_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let (y, m) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0)
        .single()
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_and_costs_are_exact() {
        let p = Price::parse("4:20").unwrap();
        assert_eq!(
            p,
            Price {
                input_per_mtok: 4_000_000,
                output_per_mtok: 20_000_000
            }
        );
        // 10,000 input tokens at $4/MTok and 2,000 output tokens at $20/MTok: $0.04 + $0.04.
        assert_eq!(p.cost(10_000, 2_000), 80_000);
        assert_eq!(usd(80_000), "$0.08");
        let cheap = Price::parse("0.10:0.5").unwrap();
        assert_eq!(cheap.cost(1, 0), 1, "rounded up");
        assert_eq!(cheap.cost(0, 0), 0);
        assert!(Price::parse("4").is_err());
        assert!(Price::parse("4:x").is_err());
        assert!(Price::parse("-1:2").is_err());
    }

    #[test]
    fn amounts_in_usd() {
        assert_eq!(parse_usd("150").unwrap(), 150_000_000);
        assert_eq!(parse_usd("0.000001").unwrap(), 1);
        assert_eq!(parse_usd("12.5").unwrap(), 12_500_000);
        assert!(parse_usd("0.0000001").is_err());
        assert!(parse_usd("").is_err());
        assert!(parse_usd("1e3").is_err());
        assert_eq!(usd(150_000_000), "$150");
        assert_eq!(usd(1), "$0.000001");
    }

    #[test]
    fn months() {
        let dec = Utc.with_ymd_and_hms(2026, 12, 31, 23, 59, 59).unwrap();
        assert_eq!(month_of(dec), NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert_eq!(
            next_month_start(dec),
            Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
        );
        let feb = Utc.with_ymd_and_hms(2027, 2, 1, 0, 0, 0).unwrap();
        assert_eq!(
            next_month_start(feb),
            Utc.with_ymd_and_hms(2027, 3, 1, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn the_input_bound_counts_bytes() {
        assert_eq!(input_tokens_upper_bound(&["ab", "∃"]), 2 + 3 + 256);
    }
}
