//! Reading a source over HTTPS, behind a port: [`HttpFetch`] asks the host, paced and with retries;
//! [`RecordedFetch`] answers from responses recorded once into a directory, for tests and for dry
//! runs that must not touch the network.
//!
//! What a source sends is untrusted data: bodies are capped, parsed as JSON or text, and never run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;

/// A status other than 200, 404 or 410, after the retries ran out.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{url} answered HTTP {status}")]
pub struct HttpStatus {
    pub url: String,
    pub status: u16,
}

#[async_trait]
pub trait Fetch: Send + Sync {
    /// The body of `url`, at most `max` bytes; `Ok(None)` when the host says there is no such
    /// file (404 or 410).
    async fn get(&self, url: &str, max: usize) -> anyhow::Result<Option<Vec<u8>>>;
}

/// Asks the host. Requests go one at a time, at least `min_interval` apart, so that a long ingest
/// stays within what a public API expects. A timeout, a 429 or a 5xx is retried after
/// `Retry-After` (at most five minutes) or an exponential backoff from one second, up to
/// `attempts` times.
pub struct HttpFetch {
    client: reqwest::Client,
    min_interval: Duration,
    attempts: u32,
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl HttpFetch {
    pub fn new(min_interval: Duration) -> anyhow::Result<HttpFetch> {
        Ok(HttpFetch {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .https_only(true)
                .connect_timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::limited(3))
                .user_agent(concat!("qed-ingest/", env!("CARGO_PKG_VERSION")))
                .build()?,
            min_interval,
            attempts: 5,
            last: tokio::sync::Mutex::new(None),
        })
    }

    async fn once(&self, url: &str, max: usize) -> Result<Option<Vec<u8>>, Retry> {
        let mut last = self.last.lock().await;
        if let Some(t) = *last {
            let wait = self.min_interval.saturating_sub(t.elapsed());
            tokio::time::sleep(wait).await;
        }
        *last = Some(Instant::now());
        drop(last);
        let resp = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => return Err(Retry::After(None, e.without_url().to_string())),
        };
        let status = resp.status().as_u16();
        match status {
            200 => {}
            404 | 410 => return Ok(None),
            429 | 500 | 502 | 503 | 504 => {
                let after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|s| Duration::from_secs(s.min(300)));
                return Err(Retry::After(after, format!("HTTP {status}")));
            }
            _ => {
                return Err(Retry::Never(
                    HttpStatus {
                        url: url.to_string(),
                        status,
                    }
                    .into(),
                ));
            }
        }
        let mut body = Vec::new();
        let mut resp = resp;
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    if c.len() > max.saturating_sub(body.len()) {
                        return Err(Retry::Never(anyhow::anyhow!(
                            "{url} sent more than {max} bytes"
                        )));
                    }
                    body.extend_from_slice(&c);
                }
                Ok(None) => return Ok(Some(body)),
                Err(e) => return Err(Retry::After(None, e.without_url().to_string())),
            }
        }
    }
}

enum Retry {
    After(Option<Duration>, String),
    Never(anyhow::Error),
}

#[async_trait]
impl Fetch for HttpFetch {
    async fn get(&self, url: &str, max: usize) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::ensure!(url.starts_with("https://"), "QED fetches https only: {url}");
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.once(url, max).await {
                Ok(b) => return Ok(b),
                Err(Retry::Never(e)) => return Err(e),
                Err(Retry::After(after, why)) if attempt < self.attempts => {
                    let wait = after.unwrap_or(Duration::from_secs(1 << (attempt - 1)));
                    tracing::warn!(%url, attempt, error = %why, wait_secs = wait.as_secs(), "retrying");
                    tokio::time::sleep(wait).await;
                }
                Err(Retry::After(_, why)) => {
                    anyhow::bail!("{url} failed {attempt} times; the last: {why}")
                }
            }
        }
    }
}

/// One recorded response, as `index.json` in the directory lists it.
#[derive(Debug, Clone, serde::Deserialize)]
struct Recorded {
    /// The file holding the body, in the directory; absent for a 404 or 410.
    file: Option<String>,
    status: u16,
}

/// Answers from a directory of recorded responses: `index.json` maps each URL to its status and
/// the file holding its body (`{"responses": {"<url>": {"status": 200, "file": "…"}}}`). A URL
/// that was not recorded is an error, and is noted in [`RecordedFetch::missing`].
pub struct RecordedFetch {
    dir: PathBuf,
    index: BTreeMap<String, Recorded>,
    missing: Mutex<Vec<String>>,
}

impl RecordedFetch {
    pub fn open(dir: &Path) -> anyhow::Result<RecordedFetch> {
        let text = super::catalogue::read_file_max(&dir.join("index.json"), 16 << 20)?;
        let v: serde_json::Value = serde_json::from_str(&text)?;
        let index: BTreeMap<String, Recorded> = serde_json::from_value(v["responses"].clone())?;
        Ok(RecordedFetch {
            dir: dir.to_path_buf(),
            index,
            missing: Mutex::new(Vec::new()),
        })
    }

    /// The URLs asked for that the directory does not hold, in the order they were asked.
    pub fn missing(&self) -> Vec<String> {
        self.missing.lock().map(|m| m.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl Fetch for RecordedFetch {
    async fn get(&self, url: &str, max: usize) -> anyhow::Result<Option<Vec<u8>>> {
        let Some(r) = self.index.get(url) else {
            if let Ok(mut m) = self.missing.lock()
                && !m.iter().any(|u| u == url)
            {
                m.push(url.to_string());
            }
            anyhow::bail!("{url} is not among the recorded responses");
        };
        match (r.status, &r.file) {
            (404 | 410, _) => Ok(None),
            (200, Some(f)) => {
                anyhow::ensure!(
                    !f.contains('/') && !f.starts_with('.'),
                    "the recorded file {f:?} is not a plain name"
                );
                let text = super::catalogue::read_file_max(&self.dir.join(f), max as u64)?;
                Ok(Some(text.into_bytes()))
            }
            (status, _) => Err(HttpStatus {
                url: url.to_string(),
                status,
            }
            .into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recorded_responses_answer_and_note_what_is_missing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.json"), r#"{"x":1}"#).unwrap();
        std::fs::write(
            d.path().join("index.json"),
            r#"{"responses":{"https://h/a":{"status":200,"file":"a.json"},
                "https://h/gone":{"status":404},"https://h/busy":{"status":409},
                "https://h/up":{"status":200,"file":"../etc/passwd"}}}"#,
        )
        .unwrap();
        let f = RecordedFetch::open(d.path()).unwrap();
        assert_eq!(
            f.get("https://h/a", 100).await.unwrap().unwrap(),
            br#"{"x":1}"#
        );
        assert!(f.get("https://h/a", 3).await.is_err(), "the cap holds");
        assert_eq!(f.get("https://h/gone", 100).await.unwrap(), None);
        let e = f.get("https://h/busy", 100).await.unwrap_err();
        assert_eq!(e.downcast_ref::<HttpStatus>().map(|s| s.status), Some(409));
        assert!(f.get("https://h/up", 100).await.is_err());
        assert!(f.get("https://h/new", 100).await.is_err());
        assert_eq!(f.missing(), vec!["https://h/new".to_string()]);
    }
}
