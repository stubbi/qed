//! The PISA server inside the cluster: declaration search for `/search`, and single-file checks
//! for the MCP tool `check_lean` and `POST /api/v1/check`. Behind a trait. Without
//! `QED_PISA_URL` there is no checker: checks answer `not_available`. The fake in `fake_pisa.rs` is
//! compiled into tests only. The HTTP client follows PISA's `docs/api.md` and `docs/search.md`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// What went wrong talking to PISA, with PISA's error kind when it sent one.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind}: {message}")]
pub struct PisaError {
    pub kind: String,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl PisaError {
    fn unavailable(message: impl Into<String>) -> Self {
        PisaError {
            kind: "unavailable".into(),
            message: message.into(),
            retry_after: Some(30),
        }
    }
}

/// A request to check one Lean file.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    /// A Lean file, at most 256 kB.
    #[schemars(length(max = 262144))]
    pub code: String,
    /// A PISA version label, such as v4.36.0-54500a67. Leave it out for the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Lean's limit in seconds, 60 by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 300))]
    pub timeout: Option<u32>,
}

/// One search hit, as PISA returns it (the fields QED uses).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub library: Option<String>,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
}

/// PISA's health, for `/status`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct PisaHealth {
    pub reachable: bool,
    pub status: Option<String>,
    pub workers: Option<i64>,
    pub queued: Option<i64>,
    pub search_ready: Option<bool>,
    pub fake: bool,
}

#[async_trait]
pub trait Pisa: Send + Sync {
    /// `POST /check`: the check result as PISA returns it.
    async fn check(&self, req: CheckRequest) -> Result<serde_json::Value, PisaError>;
    /// `POST /search` with one query of free text; at most `limit` hits.
    async fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>, PisaError>;
    /// `GET /health`.
    async fn health(&self) -> PisaHealth;
    /// True for the built-in fake.
    fn is_fake(&self) -> bool {
        false
    }
    /// False when no checker is configured: the site, `/api.md`, `/llms.txt` and MCP then offer
    /// neither `check_lean` nor search by meaning.
    fn configured(&self) -> bool {
        true
    }
}

/// The HTTP client for a real PISA server.
pub struct HttpPisa {
    base: String,
    client: reqwest::Client,
}

impl HttpPisa {
    pub fn new(base: &str) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(5))
            .user_agent("qed-web")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        HttpPisa {
            base: base.trim_end_matches('/').to_string(),
            client,
        }
    }

    async fn post(
        &self,
        path: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, PisaError> {
        let resp = self
            .client
            .post(format!("{}{}", self.base, path))
            .json(&body)
            .send()
            .await
            .map_err(|e| PisaError::unavailable(format!("PISA did not answer: {e}")))?;
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let v: serde_json::Value = resp.json().await.map_err(|e| {
            PisaError::unavailable(format!("PISA sent an answer QED cannot read: {e}"))
        })?;
        if status.is_success() {
            Ok(v)
        } else {
            let kind = v["error"]["kind"]
                .as_str()
                .unwrap_or("unavailable")
                .to_string();
            let message = v["error"]["message"]
                .as_str()
                .unwrap_or("PISA refused the request")
                .to_string();
            Err(PisaError {
                kind,
                message,
                retry_after,
            })
        }
    }
}

#[async_trait]
impl Pisa for HttpPisa {
    async fn check(&self, req: CheckRequest) -> Result<serde_json::Value, PisaError> {
        self.post("/check", serde_json::to_value(req).unwrap_or_default())
            .await
    }

    async fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>, PisaError> {
        let v = self
            .post(
                "/search",
                serde_json::json!({"queries": [{"text": text, "kinds": ["theorem"], "limit": limit.min(50)}]}),
            )
            .await?;
        let hits = v["results"][0]["hits"].clone();
        serde_json::from_value(hits).map_err(|e| {
            PisaError::unavailable(format!("PISA search answer had an unexpected shape: {e}"))
        })
    }

    async fn health(&self) -> PisaHealth {
        let r = self
            .client
            .get(format!("{}/health", self.base))
            .timeout(Duration::from_secs(3))
            .send()
            .await;
        match r {
            Ok(resp) => {
                let v: serde_json::Value = resp.json().await.unwrap_or_default();
                PisaHealth {
                    reachable: true,
                    status: v["status"].as_str().map(|s| s.to_string()),
                    workers: v["workers"].as_i64(),
                    queued: v["queued"].as_i64(),
                    search_ready: v["search"]["ready"].as_bool(),
                    fake: false,
                }
            }
            Err(_) => PisaHealth {
                reachable: false,
                status: None,
                workers: None,
                queued: None,
                search_ready: None,
                fake: false,
            },
        }
    }
}

/// What qed-web uses when no checker is configured: every check answers `not_available`, and
/// search by meaning finds nothing. Nothing is claimed about a file that no checker read.
pub struct NoPisa;

#[async_trait]
impl Pisa for NoPisa {
    async fn check(&self, _req: CheckRequest) -> Result<serde_json::Value, PisaError> {
        Err(PisaError {
            kind: "not_available".into(),
            message: "This server has no Lean checker configured, so it cannot check a file."
                .into(),
            retry_after: None,
        })
    }

    async fn search(&self, _text: &str, _limit: u32) -> Result<Vec<SearchHit>, PisaError> {
        Ok(vec![])
    }

    fn configured(&self) -> bool {
        false
    }

    async fn health(&self) -> PisaHealth {
        PisaHealth {
            reachable: false,
            status: Some("not configured".into()),
            workers: None,
            queued: None,
            search_ready: Some(false),
            fake: false,
        }
    }
}

/// Build the PISA client the configuration asks for: the server at `url`, or none.
pub fn from_config(url: Option<&str>) -> Arc<dyn Pisa> {
    match url {
        Some(u) => Arc::new(HttpPisa::new(u)),
        None => Arc::new(NoPisa),
    }
}

// The fake answers checks without running Lean, so it is compiled into tests only. The
// integration tests include the same file (`tests/common`).
#[cfg(test)]
#[path = "fake_pisa.rs"]
pub mod fake;
