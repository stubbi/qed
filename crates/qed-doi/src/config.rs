//! Configuration from the environment. DOIs are off until `QED_DOI_ENABLED=true`.

use std::time::Duration;

use crate::datacite::{DATACITE_ENDPOINT, DATACITE_TEST_ENDPOINT, DataCiteConfig, Secret};
use crate::error::DoiError;
use crate::service::ServiceConfig;

#[derive(Debug, Clone)]
pub struct DoiSettings {
    pub datacite: DataCiteConfig,
    pub service: ServiceConfig,
}

impl DoiSettings {
    /// `None` while DOIs are disabled, which is the default. `lookup` is `std::env::var` in
    /// production and a map in tests.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<DoiSettings>, DoiError> {
        let var = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        if !parse_bool("QED_DOI_ENABLED", var("QED_DOI_ENABLED"))? {
            return Ok(None);
        }
        let required = |name: &str| {
            var(name).ok_or_else(|| {
                DoiError::Config(format!("QED_DOI_ENABLED is true and {name} is not set."))
            })
        };
        let endpoint =
            var("QED_DATACITE_ENDPOINT").unwrap_or_else(|| DATACITE_TEST_ENDPOINT.into());
        if endpoint != DATACITE_ENDPOINT
            && endpoint != DATACITE_TEST_ENDPOINT
            && !endpoint.starts_with("http://127.0.0.1")
        {
            return Err(DoiError::Config(format!(
                "QED_DATACITE_ENDPOINT is {endpoint}; use {DATACITE_ENDPOINT} or {DATACITE_TEST_ENDPOINT}."
            )));
        }
        let defaults = ServiceConfig::default();
        let datacite = DataCiteConfig {
            endpoint,
            repository_id: required("QED_DATACITE_REPOSITORY_ID")?,
            password: Secret::new(required("QED_DATACITE_PASSWORD")?),
            prefix: required("QED_DOI_PREFIX")?,
            timeout: Duration::from_secs(number(
                "QED_DOI_TIMEOUT_SECS",
                var("QED_DOI_TIMEOUT_SECS"),
                30,
            )?),
            connect_timeout: Duration::from_secs(10),
        };
        let service = ServiceConfig {
            origin: var("QED_BASE_URL").unwrap_or(defaults.origin),
            batch_size: u32::try_from(number(
                "QED_DOI_BATCH_SIZE",
                var("QED_DOI_BATCH_SIZE"),
                u64::from(defaults.batch_size),
            )?)
            .map_err(|_| DoiError::Config("QED_DOI_BATCH_SIZE is too large.".into()))?,
            max_attempts: i32::try_from(number(
                "QED_DOI_MAX_ATTEMPTS",
                var("QED_DOI_MAX_ATTEMPTS"),
                u64::try_from(defaults.max_attempts).unwrap_or(8),
            )?)
            .map_err(|_| DoiError::Config("QED_DOI_MAX_ATTEMPTS is too large.".into()))?,
            ..defaults
        };
        if service.batch_size == 0 || service.max_attempts == 0 {
            return Err(DoiError::Config(
                "QED_DOI_BATCH_SIZE and QED_DOI_MAX_ATTEMPTS must be at least 1.".into(),
            ));
        }
        if !service.origin.starts_with("https://")
            && !service.origin.starts_with("http://127.0.0.1")
        {
            return Err(DoiError::Config(format!(
                "QED_BASE_URL is {}; DOIs need the https origin they resolve to.",
                service.origin
            )));
        }
        Ok(Some(DoiSettings { datacite, service }))
    }
}

fn parse_bool(name: &str, value: Option<String>) -> Result<bool, DoiError> {
    match value.as_deref().map(str::trim) {
        None | Some("false") | Some("0") => Ok(false),
        Some("true") | Some("1") => Ok(true),
        Some(other) => Err(DoiError::Config(format!(
            "{name} is {other:?}; use true or false."
        ))),
    }
}

fn number(name: &str, value: Option<String>, default: u64) -> Result<u64, DoiError> {
    match value {
        None => Ok(default),
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| DoiError::Config(format!("{name} is {v:?}; use a whole number."))),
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

    #[test]
    fn disabled_by_default() {
        assert!(DoiSettings::from_lookup(lookup(&[])).unwrap().is_none());
        assert!(
            DoiSettings::from_lookup(lookup(&[("QED_DOI_ENABLED", "false")]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn enabled_needs_the_repository_and_defaults_to_the_test_system() {
        let err = DoiSettings::from_lookup(lookup(&[("QED_DOI_ENABLED", "true")])).unwrap_err();
        assert!(
            err.to_string().contains("QED_DATACITE_REPOSITORY_ID"),
            "{err}"
        );
        let settings = DoiSettings::from_lookup(lookup(&[
            ("QED_DOI_ENABLED", "true"),
            ("QED_DATACITE_REPOSITORY_ID", "QAPM.QED"),
            ("QED_DATACITE_PASSWORD", "pw"),
            ("QED_DOI_PREFIX", "10.82995"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(settings.datacite.endpoint, DATACITE_TEST_ENDPOINT);
        assert_eq!(settings.service.origin, "https://qedsquare.com");
        assert_eq!(settings.service.batch_size, 100);
        assert!(!format!("{settings:?}").contains("\"pw\""));
    }

    #[test]
    fn refuses_unknown_endpoints_and_values() {
        let base = [
            ("QED_DOI_ENABLED", "true"),
            ("QED_DATACITE_REPOSITORY_ID", "QAPM.QED"),
            ("QED_DATACITE_PASSWORD", "pw"),
            ("QED_DOI_PREFIX", "10.82995"),
        ];
        let mut with_endpoint = base.to_vec();
        with_endpoint.push(("QED_DATACITE_ENDPOINT", "https://example.org"));
        assert_eq!(
            DoiSettings::from_lookup(lookup(&with_endpoint))
                .unwrap_err()
                .code(),
            "config_invalid"
        );
        let mut with_batch = base.to_vec();
        with_batch.push(("QED_DOI_BATCH_SIZE", "lots"));
        assert!(DoiSettings::from_lookup(lookup(&with_batch)).is_err());
        assert!(DoiSettings::from_lookup(lookup(&[("QED_DOI_ENABLED", "yes please")])).is_err());
    }
}
