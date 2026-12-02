//! The PISA server inside the cluster: declaration search for `/search`, and single-file checks
//! for the MCP tool `check_lean` and `POST /api/v1/check`. Behind a trait, with a fake for local
//! runs and tests. The HTTP client follows PISA's `docs/api.md` and `docs/search.md`.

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

/// A fake PISA for local runs and tests. Search ranks a fixed list of names by shared words;
/// a check passes unless the code contains `sorry`, `admit` or `axiom`. Every answer says it
/// is fake.
pub struct FakePisa {
    names: Vec<(String, String)>,
}

impl FakePisa {
    /// A fake that searches these `(name, signature)` pairs.
    pub fn new(names: Vec<(String, String)>) -> Self {
        FakePisa { names }
    }
}

#[async_trait]
impl Pisa for FakePisa {
    async fn check(&self, req: CheckRequest) -> Result<serde_json::Value, PisaError> {
        let code = req.code;
        let mut reasons = Vec::new();
        let mut sorries = Vec::new();
        for (i, line) in code.lines().enumerate() {
            let words: Vec<&str> = line
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .collect();
            if words.contains(&"sorry") || words.contains(&"admit") {
                sorries.push(serde_json::json!({"goal": "⊢ (fake goal)", "pos": {"line": i + 1, "column": 0}}));
            }
            if line.trim_start().starts_with("axiom ") {
                reasons.push(format!("axiom: line {} declares an axiom", i + 1));
            }
        }
        if !sorries.is_empty() {
            reasons.push("axiom: the code uses sorryAx".into());
        }
        let ok = reasons.is_empty();
        let declarations: Vec<serde_json::Value> = code
            .lines()
            .filter_map(|l| {
                let t = l.trim_start();
                let rest = t.strip_prefix("theorem ").or_else(|| t.strip_prefix("lemma "))?;
                let name = rest.split_whitespace().next()?;
                Some(serde_json::json!({"name": name, "kind": "theorem", "status": if ok {"proved"} else {"sorry"}, "axioms": []}))
            })
            .collect();
        Ok(serde_json::json!({
            "ok": ok,
            "time": 0.01,
            "timing": {"queue": 0.0, "load": 0.0, "execution": 0.01, "tracing": 0.0, "verification": 0.0, "total": 0.01},
            "version": "fake-pisa",
            "messages": [],
            "sorries": sorries,
            "reasons": reasons,
            "declarations": declarations,
            "fake": "This answer comes from the fake PISA that qed-web uses when QED_PISA_URL is unset. Lean did not run."
        }))
    }

    async fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>, PisaError> {
        let words: Vec<String> = qed_core::read::search::words(text)
            .to_lowercase()
            .split_whitespace()
            .map(|w| w.to_string())
            .collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        let mut scored: Vec<(f64, &(String, String))> = self
            .names
            .iter()
            .filter_map(|e| {
                let hay = format!("{} {}", qed_core::read::search::words(&e.0), e.1).to_lowercase();
                let hits = words.iter().filter(|w| hay.contains(w.as_str())).count();
                (hits > 0).then_some((hits as f64 / words.len() as f64, e))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        Ok(scored
            .into_iter()
            .take(limit as usize)
            .map(|(score, (name, sig))| SearchHit {
                name: name.clone(),
                kind: Some("theorem".into()),
                library: Some("Mathlib".into()),
                module: None,
                signature: Some(sig.clone()),
                score: Some(score),
            })
            .collect())
    }

    async fn health(&self) -> PisaHealth {
        PisaHealth {
            reachable: true,
            status: Some("fake".into()),
            workers: Some(0),
            queued: Some(0),
            search_ready: Some(true),
            fake: true,
        }
    }

    fn is_fake(&self) -> bool {
        true
    }
}

/// Build the PISA client the configuration asks for.
pub fn from_config(url: Option<&str>, names: Vec<(String, String)>) -> Arc<dyn Pisa> {
    match url {
        Some(u) => Arc::new(HttpPisa::new(u)),
        None => Arc::new(FakePisa::new(names)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_check_flags_sorry() {
        let p = FakePisa::new(vec![]);
        let bad = p
            .check(CheckRequest {
                code: "theorem t : 1 = 1 := by sorry".into(),
                version: None,
                timeout: None,
            })
            .await
            .unwrap();
        assert_eq!(bad["ok"], false);
        let good = p
            .check(CheckRequest {
                code: "theorem t : 1 = 1 := rfl".into(),
                version: None,
                timeout: None,
            })
            .await
            .unwrap();
        assert_eq!(good["ok"], true);
        assert_eq!(good["declarations"][0]["name"], "t");
    }

    #[tokio::test]
    async fn fake_search_ranks_by_words() {
        let p = FakePisa::new(vec![
            ("Nat.Prime.two_le".into(), "2 ≤ p".into()),
            ("Real.exp_pos".into(), "0 < Real.exp x".into()),
        ]);
        let hits = p.search("prime two", 5).await.unwrap();
        assert_eq!(hits[0].name, "Nat.Prime.two_le");
    }
}
