//! Configuration from the environment. Reviews are off until `QED_REVIEWS_ENABLED=true`, and
//! then need a monthly budget and both providers with their prices.

use std::sync::Arc;
use std::time::Duration;

use crate::anthropic::{ANTHROPIC_ENDPOINT, Anthropic};
use crate::budget::{Price, PriceTable, parse_usd};
use crate::error::ReviewError;
use crate::openai::{OPENAI_ENDPOINT, OpenAi};
use crate::provider::{HttpConfig, ReviewProvider, Secret};
use crate::service::ServiceConfig;

#[derive(Debug, Clone)]
pub struct ReviewSettings {
    pub anthropic: HttpConfig,
    pub openai: HttpConfig,
    pub prices: PriceTable,
    pub service: ServiceConfig,
}

impl ReviewSettings {
    /// `None` while reviews are disabled, which is the default.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<ReviewSettings>, ReviewError> {
        let var = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        match var("QED_REVIEWS_ENABLED").as_deref().map(str::trim) {
            None | Some("false") | Some("0") => return Ok(None),
            Some("true") | Some("1") => {}
            Some(other) => {
                return Err(ReviewError::Config(format!(
                    "QED_REVIEWS_ENABLED is {other:?}; use true or false."
                )));
            }
        }
        let required = |name: &str| {
            var(name).ok_or_else(|| {
                ReviewError::Config(format!(
                    "QED_REVIEWS_ENABLED is true and {name} is not set."
                ))
            })
        };
        let number = |name: &str, default: u64| -> Result<u64, ReviewError> {
            match var(name) {
                None => Ok(default),
                Some(v) => v.trim().parse().map_err(|_| {
                    ReviewError::Config(format!("{name} is {v:?}; use a whole number."))
                }),
            }
        };
        let timeout = Duration::from_secs(number("QED_REVIEW_TIMEOUT_SECS", 300)?);
        // A call, its two retries and their waits must end within the lease of a running review.
        if timeout.is_zero() || timeout > Duration::from_secs(1_500) {
            return Err(ReviewError::Config(
                "QED_REVIEW_TIMEOUT_SECS must be between 1 and 1500.".into(),
            ));
        }
        let http = |prefix: &str, default_endpoint: &str| -> Result<HttpConfig, ReviewError> {
            let endpoint =
                var(&format!("{prefix}_ENDPOINT")).unwrap_or_else(|| default_endpoint.into());
            if endpoint != default_endpoint && !endpoint.starts_with("http://127.0.0.1") {
                return Err(ReviewError::Config(format!(
                    "{prefix}_ENDPOINT is {endpoint}; use {default_endpoint}."
                )));
            }
            Ok(HttpConfig {
                endpoint,
                api_key: Secret::new(required(&format!("{prefix}_API_KEY"))?),
                model: required(&format!("{prefix}_MODEL"))?,
                timeout,
                connect_timeout: Duration::from_secs(10),
                retries: 2,
                max_retry_wait: Duration::from_secs(60),
            })
        };
        let anthropic = http("QED_ANTHROPIC", ANTHROPIC_ENDPOINT)?;
        let openai = http("QED_OPENAI", OPENAI_ENDPOINT)?;
        let mut prices = PriceTable::default();
        prices.insert(
            "anthropic",
            &anthropic.model,
            Price::parse(&required("QED_ANTHROPIC_PRICE")?)?,
        );
        prices.insert(
            "openai",
            &openai.model,
            Price::parse(&required("QED_OPENAI_PRICE")?)?,
        );
        let defaults = ServiceConfig::default();
        let service = ServiceConfig {
            monthly_budget_micro_usd: parse_usd(&required("QED_REVIEW_MONTHLY_BUDGET_USD")?)?,
            max_output_tokens: u32::try_from(number(
                "QED_REVIEW_MAX_OUTPUT_TOKENS",
                u64::from(defaults.max_output_tokens),
            )?)
            .map_err(|_| {
                ReviewError::Config("QED_REVIEW_MAX_OUTPUT_TOKENS is too large.".into())
            })?,
            batch_size: u32::try_from(number(
                "QED_REVIEW_BATCH_SIZE",
                u64::from(defaults.batch_size),
            )?)
            .map_err(|_| ReviewError::Config("QED_REVIEW_BATCH_SIZE is too large.".into()))?,
            max_attempts: i32::try_from(number("QED_REVIEW_MAX_ATTEMPTS", 3)?)
                .map_err(|_| ReviewError::Config("QED_REVIEW_MAX_ATTEMPTS is too large.".into()))?,
            ..defaults
        };
        if service.max_output_tokens == 0 || service.batch_size == 0 || service.max_attempts == 0 {
            return Err(ReviewError::Config(
                "QED_REVIEW_MAX_OUTPUT_TOKENS, QED_REVIEW_BATCH_SIZE and QED_REVIEW_MAX_ATTEMPTS must be at least 1."
                    .into(),
            ));
        }
        Ok(Some(ReviewSettings {
            anthropic,
            openai,
            prices,
            service,
        }))
    }

    /// The two HTTP providers, Anthropic first.
    pub fn providers(&self) -> Result<Vec<Arc<dyn ReviewProvider>>, ReviewError> {
        Ok(vec![
            Arc::new(Anthropic::new(self.anthropic.clone())?),
            Arc::new(OpenAi::new(self.openai.clone())?),
        ])
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    const FULL: &[(&str, &str)] = &[
        ("QED_REVIEWS_ENABLED", "true"),
        ("QED_REVIEW_MONTHLY_BUDGET_USD", "150"),
        ("QED_ANTHROPIC_API_KEY", "sk-ant-test"),
        ("QED_ANTHROPIC_MODEL", "claude-opus-5-5"),
        ("QED_ANTHROPIC_PRICE", "4:20"),
        ("QED_OPENAI_API_KEY", "sk-test"),
        ("QED_OPENAI_MODEL", "gpt-test"),
        ("QED_OPENAI_PRICE", "1.25:10"),
    ];

    #[test]
    fn disabled_by_default() {
        assert!(ReviewSettings::from_lookup(lookup(&[])).unwrap().is_none());
        // Keys alone do not turn reviews on.
        let mut keys = FULL.to_vec();
        keys.remove(0);
        assert!(
            ReviewSettings::from_lookup(lookup(&keys))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn enabled_needs_a_budget_both_providers_and_their_prices() {
        let settings = ReviewSettings::from_lookup(lookup(FULL)).unwrap().unwrap();
        assert_eq!(settings.service.monthly_budget_micro_usd, 150_000_000);
        assert_eq!(settings.anthropic.endpoint, ANTHROPIC_ENDPOINT);
        assert_eq!(settings.anthropic.timeout, Duration::from_secs(300));
        assert!(settings.prices.get("openai", "gpt-test").is_ok());
        assert_eq!(settings.providers().unwrap().len(), 2);
        assert!(!format!("{settings:?}").contains("sk-ant-test"));
        for missing in [
            "QED_REVIEW_MONTHLY_BUDGET_USD",
            "QED_OPENAI_API_KEY",
            "QED_ANTHROPIC_PRICE",
            "QED_OPENAI_MODEL",
        ] {
            let pairs: Vec<_> = FULL
                .iter()
                .copied()
                .filter(|(k, _)| *k != missing)
                .collect();
            let err = ReviewSettings::from_lookup(lookup(&pairs)).unwrap_err();
            assert!(err.to_string().contains(missing), "{err}");
        }
        let mut other = FULL.to_vec();
        other.push(("QED_OPENAI_ENDPOINT", "https://example.org"));
        assert_eq!(
            ReviewSettings::from_lookup(lookup(&other))
                .unwrap_err()
                .code(),
            "config_invalid"
        );
    }
}
