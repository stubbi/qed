//! PISA, called over HTTP: a fast elaboration check of submitted code, and `lake comparator`
//! acceptance of a pair kept as PISA snapshots. QED records what PISA answers as a cross-check
//! labelled as QED-operated; it never decides a verdict (docs/decisions/0003-verification.md says
//! why). Every call has a timeout; the fake serves the tests.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub ok: bool,
    pub version: Option<String>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acceptance {
    pub accepted: bool,
    /// Each kernel's verdict as PISA reported it.
    pub kernels: Vec<(String, String)>,
    pub raw: Value,
}

#[async_trait]
pub trait Pisa: Send + Sync {
    /// `POST /check`: elaborate `code` in `version` and judge it by PISA's policy.
    async fn check(
        &self,
        code: &str,
        version: Option<&str>,
        timeout_secs: u64,
    ) -> anyhow::Result<CheckResult>;
    /// Create a spec snapshot from the challenge and a head from the solution, then
    /// `POST /snapshots/accept` (paranoid, as an async job) and wait for its answer.
    async fn accept_pair(
        &self,
        challenge: &str,
        solution: &str,
        version: &str,
    ) -> anyhow::Result<Acceptance>;
}

pub struct HttpPisa {
    url: String,
    client: reqwest::Client,
}

impl HttpPisa {
    pub fn new(url: &str) -> anyhow::Result<HttpPisa> {
        Ok(HttpPisa {
            url: url.trim_end_matches('/').to_string(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(900))
                .build()?,
        })
    }

    async fn post(
        &self,
        path: &str,
        body: &Value,
        prefer_async: bool,
    ) -> anyhow::Result<(u16, Value)> {
        let mut req = self.client.post(format!("{}{path}", self.url)).json(body);
        if prefer_async {
            req = req.header("Prefer", "respond-async");
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        Ok((status, resp.json().await.unwrap_or(Value::Null)))
    }

    async fn wait_job(&self, id: &str, max: Duration) -> anyhow::Result<Value> {
        let start = std::time::Instant::now();
        loop {
            let resp = self
                .client
                .get(format!("{}/jobs/{id}", self.url))
                .send()
                .await?;
            let status = resp.status().as_u16();
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if status == 200 {
                return Ok(body);
            }
            anyhow::ensure!(status == 202, "PISA job {id}: HTTP {status}: {body}");
            anyhow::ensure!(
                start.elapsed() < max,
                "PISA job {id} did not finish within {}s",
                max.as_secs()
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

#[async_trait]
impl Pisa for HttpPisa {
    async fn check(
        &self,
        code: &str,
        version: Option<&str>,
        timeout_secs: u64,
    ) -> anyhow::Result<CheckResult> {
        let mut body = json!({"code": code, "timeout": timeout_secs});
        if let Some(v) = version {
            body["version"] = json!(v);
        }
        let (status, v) = self.post("/check", &body, false).await?;
        anyhow::ensure!(status == 200, "PISA /check answered {status}: {v}");
        Ok(CheckResult {
            ok: v["ok"].as_bool().unwrap_or(false),
            version: v["version"].as_str().map(String::from),
            reasons: v["reasons"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|r| r.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    async fn accept_pair(
        &self,
        challenge: &str,
        solution: &str,
        version: &str,
    ) -> anyhow::Result<Acceptance> {
        let (s1, spec) = self
            .post(
                "/snapshots",
                &json!({"code": challenge, "version": version, "verify": true}),
                false,
            )
            .await?;
        anyhow::ensure!(
            s1 == 200 && spec["snapshot"]["id"].is_string(),
            "PISA kept no spec snapshot: {spec}"
        );
        let spec_id = spec["snapshot"]["id"].clone();
        let (s2, head) = self
            .post(
                "/snapshots",
                &json!({"code": solution, "replaces": {"snapshot_id": spec_id}, "verify": true}),
                false,
            )
            .await?;
        anyhow::ensure!(
            s2 == 200 && head["snapshot"]["id"].is_string(),
            "PISA kept no head snapshot: {head}"
        );
        let (s3, job) = self
            .post(
                "/snapshots/accept",
                &json!({"against": [spec_id], "paranoid": true}),
                true,
            )
            .await?;
        anyhow::ensure!(s3 == 202, "PISA did not queue the acceptance: {job}");
        let id = job["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("PISA answered no job id"))?;
        let v = self.wait_job(id, Duration::from_secs(3600)).await?;
        let kernels = v["pairs"][0]["kernels"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|k| {
                        (
                            k["name"].as_str().unwrap_or("").to_string(),
                            k["verdict"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Acceptance {
            accepted: v["accepted"].as_bool().unwrap_or(false),
            kernels,
            raw: v,
        })
    }
}

/// A PISA that answers from a table, for tests and local runs.
#[derive(Default)]
pub struct FakePisa {
    pub accept: bool,
}

#[async_trait]
impl Pisa for FakePisa {
    async fn check(
        &self,
        code: &str,
        _version: Option<&str>,
        _timeout_secs: u64,
    ) -> anyhow::Result<CheckResult> {
        let ok = !code.contains("sorry");
        Ok(CheckResult {
            ok,
            version: Some("fake".into()),
            reasons: if ok {
                vec![]
            } else {
                vec!["axiom: uses sorryAx".into()]
            },
        })
    }

    async fn accept_pair(&self, _c: &str, _s: &str, _v: &str) -> anyhow::Result<Acceptance> {
        Ok(Acceptance {
            accepted: self.accept,
            kernels: vec![(
                "Lean default".into(),
                if self.accept { "accepted" } else { "rejected" }.into(),
            )],
            raw: Value::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_fake_answers_like_pisa() {
        let p = FakePisa { accept: true };
        assert!(
            p.check("theorem t : 1 = 1 := rfl", None, 60)
                .await
                .unwrap()
                .ok
        );
        assert!(
            !p.check("theorem t : 1 = 2 := sorry", None, 60)
                .await
                .unwrap()
                .ok
        );
        assert!(p.accept_pair("", "", "v").await.unwrap().accepted);
    }
}
