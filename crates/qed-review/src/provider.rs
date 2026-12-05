//! The port to a model provider, and what the HTTP adapters share.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use serde_json::Value;

use crate::error::ReviewError;

pub struct ProviderRequest<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub schema: &'a Value,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    Complete,
    /// Stopped early: the token limit, the context window, or another stop reason.
    Truncated(String),
    Refused(String),
}

/// A provider's answer. The provider bills it whether or not it is a valid review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAnswer {
    pub text: String,
    /// The model as the response names it, such as a dated snapshot of the requested id.
    pub model_version: String,
    pub response_id: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub finish: Finish,
}

#[async_trait]
pub trait ReviewProvider: Send + Sync {
    /// `anthropic`, `openai`, or a fake's name.
    fn provider(&self) -> &str;
    /// The model id QED asks for.
    fn model(&self) -> &str;
    async fn complete(&self, request: &ProviderRequest<'_>) -> Result<ProviderAnswer, ReviewError>;
}

/// An API key that never appears in logs or `Debug` output.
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
pub struct HttpConfig {
    /// `https://api.anthropic.com` or `https://api.openai.com`.
    pub endpoint: String,
    pub api_key: Secret,
    pub model: String,
    /// The whole request. Reviews with long inputs take minutes.
    pub timeout: Duration,
    pub connect_timeout: Duration,
    /// Extra attempts after an answer that says the request was not processed (429, 500, 502,
    /// 503, 529). A timeout is never retried here, because the provider may have billed it.
    pub retries: u32,
    /// The longest wait between attempts, whatever `Retry-After` asks for.
    pub max_retry_wait: Duration,
}

pub(crate) fn client(config: &HttpConfig) -> Result<reqwest::Client, ReviewError> {
    if config.api_key.expose().is_empty() || config.model.trim().is_empty() {
        return Err(ReviewError::Config(
            "A provider needs an API key and a model id.".into(),
        ));
    }
    reqwest::Client::builder()
        .timeout(config.timeout)
        .connect_timeout(config.connect_timeout)
        .user_agent(concat!(
            "qed-review/",
            env!("CARGO_PKG_VERSION"),
            " (https://qedsquare.com)"
        ))
        .build()
        .map_err(|e| ReviewError::Config(format!("The HTTP client could not start: {e}")))
}

/// Send the request built by `build`, again after answers that mean "not processed", and return
/// the first other answer's status and JSON body.
pub(crate) async fn send(
    provider: &str,
    config: &HttpConfig,
    build: impl Fn() -> reqwest::RequestBuilder,
) -> Result<Value, ReviewError> {
    let mut attempt = 0;
    loop {
        let response = build().send().await.map_err(|e| ReviewError::Unavailable {
            provider: provider.to_string(),
            reason: if e.is_timeout() {
                "the request timed out".into()
            } else if e.is_connect() {
                "could not connect".into()
            } else {
                "the connection failed before an answer arrived".into()
            },
            // A connection that never opened sent nothing to bill.
            billed: !e.is_connect(),
        })?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let not_processed = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 529);
        if not_processed && attempt < config.retries {
            attempt += 1;
            let wait = retry_after
                .unwrap_or(Duration::from_secs(1 << attempt.min(6)))
                .min(config.max_retry_wait);
            tokio::time::sleep(wait).await;
            continue;
        }
        let body = response.json::<Value>().await;
        if status.is_success() {
            return body.map_err(|e| ReviewError::Unavailable {
                provider: provider.to_string(),
                reason: format!("the answer could not be read: {e}"),
                billed: true,
            });
        }
        let body = body.unwrap_or(Value::Null);
        let message = body["error"]["message"]
            .as_str()
            .unwrap_or("no message")
            .chars()
            .take(500)
            .collect::<String>();
        let provider = provider.to_string();
        return Err(match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ReviewError::Unauthorized {
                provider,
                status: status.as_u16(),
            },
            StatusCode::TOO_MANY_REQUESTS => ReviewError::RateLimited {
                provider,
                status: 429,
                retry_after,
            },
            s if s.as_u16() == 529 => ReviewError::RateLimited {
                provider,
                status: 529,
                retry_after,
            },
            s if s.is_server_error() => ReviewError::Unavailable {
                provider,
                reason: format!("HTTP {}: {message}", s.as_u16()),
                billed: false,
            },
            s => ReviewError::BadRequest {
                provider,
                status: s.as_u16(),
                message,
            },
        });
    }
}

pub(crate) fn tokens(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}
