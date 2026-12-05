//! DataCite's REST API as a `DoiRegistrar`.
//!
//! A repository account authenticates with basic auth and may mint only under its own prefix.
//! `PUT /dois/{doi}` with `event: publish` creates a findable DOI when the name is free and
//! replaces the metadata when it exists, so a registration whose answer was lost is retried with
//! the same request. See https://support.datacite.org/docs/updating-metadata-with-the-rest-api.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use serde::{Deserialize, Serialize};

use crate::error::DoiError;
use crate::record::Attributes;
use crate::registrar::{DoiRegistrar, Registration, ensure_under_prefix};

pub const DATACITE_ENDPOINT: &str = "https://api.datacite.org";
pub const DATACITE_TEST_ENDPOINT: &str = "https://api.test.datacite.org";

const JSON_API: &str = "application/vnd.api+json";

/// A password that never appears in logs or `Debug` output.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

#[derive(Debug, Clone)]
pub struct DataCiteConfig {
    /// `DATACITE_ENDPOINT`, or `DATACITE_TEST_ENDPOINT` for development.
    pub endpoint: String,
    /// The repository account, such as `QAPM.QED`.
    pub repository_id: String,
    pub password: Secret,
    /// The repository's prefix, such as `10.82995`.
    pub prefix: String,
    /// The whole request, from connecting to the last byte of the answer.
    pub timeout: Duration,
    pub connect_timeout: Duration,
}

pub struct DataCite {
    client: reqwest::Client,
    endpoint: String,
    repository_id: String,
    password: Secret,
    prefix: String,
}

impl fmt::Debug for DataCite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataCite")
            .field("endpoint", &self.endpoint)
            .field("repository_id", &self.repository_id)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct Body<'a> {
    data: Data<'a>,
}

#[derive(Serialize)]
struct Data<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    attributes: &'a Attributes,
}

#[derive(Deserialize)]
struct ErrorsBody {
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

#[derive(Deserialize)]
struct ErrorItem {
    source: Option<String>,
    title: Option<String>,
}

impl DataCite {
    pub fn new(config: DataCiteConfig) -> Result<DataCite, DoiError> {
        if config.repository_id.trim().is_empty() || config.password.expose().is_empty() {
            return Err(DoiError::Config(
                "The DataCite repository id and password must both be set.".into(),
            ));
        }
        if !crate::suffix::is_prefix(&config.prefix) {
            return Err(DoiError::Config(format!(
                "{:?} is not a DOI prefix such as 10.82995.",
                config.prefix
            )));
        }
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.connect_timeout)
            .user_agent(concat!(
                "qed-doi/",
                env!("CARGO_PKG_VERSION"),
                " (https://qedsquare.com)"
            ))
            .build()
            .map_err(|e| DoiError::Config(format!("The HTTP client could not start: {e}")))?;
        Ok(DataCite {
            client,
            endpoint: config.endpoint.trim_end_matches('/').to_string(),
            repository_id: config.repository_id,
            password: config.password,
            prefix: config.prefix,
        })
    }

    fn url(&self, doi: &str) -> String {
        format!("{}/dois/{}", self.endpoint, percent_encode(doi))
    }
}

#[async_trait]
impl DoiRegistrar for DataCite {
    fn prefix(&self) -> &str {
        &self.prefix
    }

    async fn register(&self, attributes: &Attributes) -> Result<Registration, DoiError> {
        let doi = attributes.doi.as_str();
        ensure_under_prefix(doi, &self.prefix)?;
        let body = Body {
            data: Data {
                kind: "dois",
                attributes,
            },
        };
        let response = self
            .client
            .put(self.url(doi))
            .basic_auth(&self.repository_id, Some(self.password.expose()))
            .header(CONTENT_TYPE, JSON_API)
            .header(ACCEPT, JSON_API)
            .json(&body)
            .send()
            .await
            .map_err(|e| DoiError::Unavailable {
                doi: doi.to_string(),
                reason: describe_transport_error(&e),
            })?;
        let status = response.status();
        match status {
            StatusCode::CREATED => Ok(Registration::Created),
            StatusCode::OK => Ok(Registration::Updated),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(DoiError::Unauthorized {
                status: status.as_u16(),
            }),
            StatusCode::TOO_MANY_REQUESTS => Err(DoiError::RateLimited {
                retry_after: response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(Duration::from_secs),
            }),
            s if s.is_server_error() => Err(DoiError::Unavailable {
                doi: doi.to_string(),
                reason: format!("HTTP {}", s.as_u16()),
            }),
            s if s.is_client_error() => {
                let details = response
                    .json::<ErrorsBody>()
                    .await
                    .map(|b| {
                        b.errors
                            .into_iter()
                            .map(|e| {
                                [e.source, e.title]
                                    .into_iter()
                                    .flatten()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .filter(|d| !d.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                Err(DoiError::Rejected {
                    doi: doi.to_string(),
                    status: s.as_u16(),
                    details,
                })
            }
            s => Err(DoiError::Unavailable {
                doi: doi.to_string(),
                reason: format!("unexpected HTTP {}", s.as_u16()),
            }),
        }
    }
}

fn describe_transport_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        "the connection failed before an answer arrived".into()
    }
}

/// RFC 3986 percent-encoding of everything outside the unreserved characters, so that the DOI's
/// slash travels as `%2F` inside one path segment.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 4);
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slash_is_encoded() {
        assert_eq!(
            percent_encode("10.82995/qed.2612.k7q2m"),
            "10.82995%2Fqed.2612.k7q2m"
        );
    }

    #[test]
    fn debug_hides_the_password() {
        let config = DataCiteConfig {
            endpoint: DATACITE_TEST_ENDPOINT.into(),
            repository_id: "QAPM.QED".into(),
            password: Secret::new("hunter2"),
            prefix: "10.82995".into(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(5),
        };
        assert!(!format!("{config:?}").contains("hunter2"));
        let client = DataCite::new(config).unwrap();
        assert!(!format!("{client:?}").contains("hunter2"));
    }

    #[test]
    fn refuses_a_missing_password_or_bad_prefix() {
        let mut config = DataCiteConfig {
            endpoint: DATACITE_TEST_ENDPOINT.into(),
            repository_id: "QAPM.QED".into(),
            password: Secret::new(""),
            prefix: "10.82995".into(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(5),
        };
        assert_eq!(
            DataCite::new(config.clone()).unwrap_err().code(),
            "config_invalid"
        );
        config.password = Secret::new("x");
        config.prefix = "82995".into();
        assert_eq!(DataCite::new(config).unwrap_err().code(), "config_invalid");
    }
}
