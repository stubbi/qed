//! `qed-verify collect`: what a `collect` Job runs, and nothing else does.
//!
//! The worker writes a [`Plan`], stores it in object storage and gives the Job one pre-signed URL
//! for it and the plan's SHA-256. The plan holds further pre-signed URLs, each for one object and
//! valid for minutes. The Job holds no other credential. It either unpacks an archive the worker
//! made into the run's volume (`in`), or packs the paths a step may have written and uploads them
//! in chunks, with an index the worker reads (`out`). See `docs/verification.md`, "Kubernetes".

use std::io::{BufReader, Read, Seek, Write};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::transfer::{self, Limits};

/// Largest plan the Job reads.
pub const MAX_PLAN_BYTES: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Plan {
    /// Unpack the archive at `archive_url` into the volume.
    In {
        archive_url: String,
        archive_sha256: String,
        archive_size: u64,
        limits: PlanLimits,
    },
    /// Move each `place` pair, pack `paths`, upload the archive in chunks of `chunk_bytes`, then
    /// the index.
    Out {
        place: Vec<(String, String)>,
        paths: Vec<String>,
        limits: PlanLimits,
        chunk_bytes: u64,
        chunk_urls: Vec<String>,
        index_url: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_entries: u64,
}

impl From<PlanLimits> for Limits {
    fn from(l: PlanLimits) -> Limits {
        Limits {
            max_file_bytes: l.max_file_bytes,
            max_total_bytes: l.max_total_bytes,
            max_entries: l.max_entries,
        }
    }
}

/// What `out` uploads last, at `index_url`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub format: String,
    pub chunks: u64,
    pub size: u64,
    pub sha256: String,
}

/// The requests a collect Job makes.
#[async_trait]
pub trait Http: Send + Sync {
    /// The body at `url`, written to `to`; at most `max` bytes.
    async fn get(&self, url: &str, to: &mut std::fs::File, max: u64) -> anyhow::Result<u64>;
    async fn put(&self, url: &str, body: Vec<u8>) -> anyhow::Result<()>;
}

/// HTTPS with a time limit on every request and three tries for errors that may pass.
pub struct ReqwestHttp {
    client: reqwest::Client,
}

impl ReqwestHttp {
    pub fn new() -> anyhow::Result<ReqwestHttp> {
        Ok(ReqwestHttp {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .timeout(Duration::from_secs(900))
                .https_only(true)
                .build()?,
        })
    }
}

fn retryable(s: reqwest::StatusCode) -> bool {
    s.is_server_error() || s == reqwest::StatusCode::TOO_MANY_REQUESTS
}

#[async_trait]
impl Http for ReqwestHttp {
    async fn get(&self, url: &str, to: &mut std::fs::File, max: u64) -> anyhow::Result<u64> {
        let mut last = None;
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
            }
            to.set_len(0)?;
            to.rewind()?;
            let mut resp = match self.client.get(url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) if retryable(r.status()) => {
                    last = Some(anyhow::anyhow!("GET answered {}", r.status()));
                    continue;
                }
                Ok(r) => anyhow::bail!("GET answered {}", r.status()),
                Err(e) => {
                    last = Some(e.without_url().into());
                    continue;
                }
            };
            let mut n = 0u64;
            let mut failed = None;
            loop {
                match resp.chunk().await {
                    Ok(Some(c)) => {
                        n += c.len() as u64;
                        anyhow::ensure!(n <= max, "the object is larger than {max} bytes");
                        to.write_all(&c)?;
                    }
                    Ok(None) => break,
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            match failed {
                None => return Ok(n),
                Some(e) => last = Some(e.without_url().into()),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("GET failed")))
    }

    async fn put(&self, url: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let mut last = None;
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2 << attempt)).await;
            }
            match self.client.put(url).body(body.clone()).send().await {
                Ok(r) if r.status().is_success() => return Ok(()),
                Ok(r) if retryable(r.status()) => {
                    last = Some(anyhow::anyhow!("PUT answered {}", r.status()))
                }
                Ok(r) => anyhow::bail!("PUT answered {}", r.status()),
                Err(e) => last = Some(e.without_url().into()),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("PUT failed")))
    }
}

fn sha256_file(f: &mut std::fs::File) -> anyhow::Result<String> {
    f.rewind()?;
    let mut h = Sha256::new();
    std::io::copy(f, &mut h)?;
    f.rewind()?;
    Ok(hex::encode(h.finalize()))
}

/// Fetch the plan at `plan_url`, check it against `plan_sha256`, and carry it out on `root`.
/// Temporary files go to `scratch`.
pub async fn run(
    http: &dyn Http,
    plan_url: &str,
    plan_sha256: &str,
    root: &Path,
    scratch: &Path,
) -> anyhow::Result<String> {
    let mut f = tempfile::tempfile_in(scratch)?;
    http.get(plan_url, &mut f, MAX_PLAN_BYTES).await?;
    anyhow::ensure!(
        sha256_file(&mut f)? == plan_sha256,
        "the plan does not have the SHA-256 the Job was given"
    );
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let plan: Plan = serde_json::from_slice(&bytes)?;
    carry_out(http, &plan, root, scratch).await
}

/// Carry out a plan whose integrity was checked.
pub async fn carry_out(
    http: &dyn Http,
    plan: &Plan,
    root: &Path,
    scratch: &Path,
) -> anyhow::Result<String> {
    match plan {
        Plan::In {
            archive_url,
            archive_sha256,
            archive_size,
            limits,
        } => {
            let mut f = tempfile::tempfile_in(scratch)?;
            let n = http.get(archive_url, &mut f, *archive_size).await?;
            anyhow::ensure!(
                n == *archive_size && sha256_file(&mut f)? == *archive_sha256,
                "the archive is not the one the plan names"
            );
            let items =
                transfer::read_archive(&mut BufReader::new(f), root, None, &Limits::from(*limits))?;
            Ok(format!("unpacked {} entries ({n} bytes)", items.len()))
        }
        Plan::Out {
            place,
            paths,
            limits,
            chunk_bytes,
            chunk_urls,
            index_url,
        } => {
            anyhow::ensure!(*chunk_bytes > 0, "a chunk has at least one byte");
            for (from, to) in place {
                transfer::place(root, from, to)?;
            }
            let items = transfer::scan(root, paths)?;
            let mut f = tempfile::tempfile_in(scratch)?;
            {
                let mut w = std::io::BufWriter::new(&mut f);
                transfer::write_archive(root, &items, &[], &Limits::from(*limits), &mut w)?;
                w.flush()?;
            }
            let size = f.metadata()?.len();
            let sha256 = sha256_file(&mut f)?;
            let chunks = size.div_ceil(*chunk_bytes);
            anyhow::ensure!(
                chunks <= chunk_urls.len() as u64,
                "the outputs need {chunks} chunks; the plan has {}",
                chunk_urls.len()
            );
            for url in chunk_urls.iter().take(chunks as usize) {
                let mut buf = Vec::new();
                (&mut f).take(*chunk_bytes).read_to_end(&mut buf)?;
                http.put(url, buf).await?;
            }
            let index = Index {
                format: transfer::FORMAT.into(),
                chunks,
                size,
                sha256,
            };
            http.put(index_url, serde_json::to_vec(&index)?).await?;
            Ok(format!(
                "packed {} entries ({size} bytes, {chunks} chunks)",
                items.len()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Objects in memory, by URL.
    #[derive(Default)]
    struct Memory(Mutex<BTreeMap<String, Vec<u8>>>);

    #[async_trait]
    impl Http for Memory {
        async fn get(&self, url: &str, to: &mut std::fs::File, max: u64) -> anyhow::Result<u64> {
            let b = self
                .0
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("404"))?;
            anyhow::ensure!(b.len() as u64 <= max, "too large");
            to.write_all(&b)?;
            to.rewind()?;
            Ok(b.len() as u64)
        }
        async fn put(&self, url: &str, body: Vec<u8>) -> anyhow::Result<()> {
            self.0.lock().unwrap().insert(url.into(), body);
            Ok(())
        }
    }

    /// A pre-signed URL carries its credential and signature in the query string; a failed request
    /// must not write it into an error, which becomes a step's public reason.
    #[tokio::test]
    async fn a_failed_request_does_not_show_its_signed_url() {
        let http = ReqwestHttp::new().unwrap();
        let url = "https://127.0.0.1:9/qed/obj?X-Amz-Credential=KEY&X-Amz-Signature=SECRET";
        let mut f = tempfile::tempfile().unwrap();
        let (got, put) = tokio::join!(http.get(url, &mut f, 1 << 20), http.put(url, b"x".to_vec()));
        for e in [got.unwrap_err(), put.unwrap_err()] {
            let text = format!("{e:#}");
            assert!(!text.contains("SECRET") && !text.contains("KEY"), "{text}");
        }
    }

    fn limits() -> PlanLimits {
        PlanLimits {
            max_file_bytes: 1 << 20,
            max_total_bytes: 1 << 20,
            max_entries: 1000,
        }
    }

    #[tokio::test]
    async fn out_then_in_moves_a_steps_outputs() {
        let vol = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let v = vol.path();
        std::fs::create_dir_all(v.join("build/x")).unwrap();
        std::fs::write(v.join("build/x/out.olean"), vec![7u8; 3000]).unwrap();
        std::fs::create_dir_all(v.join(".qed/steps/3")).unwrap();
        std::fs::write(v.join(".qed/steps/3/stdout"), b"{\"export\":1}\n").unwrap();
        std::fs::create_dir_all(v.join("exports")).unwrap();
        let http = Memory::default();
        let plan = Plan::Out {
            place: vec![(".qed/steps/3/stdout".into(), "exports/c.ndjson".into())],
            paths: vec!["build/x".into(), "exports/c.ndjson".into()],
            limits: limits(),
            chunk_bytes: 1000,
            chunk_urls: (0..8).map(|i| format!("mem://out/{i}")).collect(),
            index_url: "mem://out/index".into(),
        };
        let bytes = serde_json::to_vec(&plan).unwrap();
        let sha = hex::encode(Sha256::digest(&bytes));
        http.put("mem://plan", bytes).await.unwrap();
        run(&http, "mem://plan", &sha, v, scratch.path())
            .await
            .unwrap();
        assert!(v.join("exports/c.ndjson").exists(), "placed on the volume");
        let objects = http.0.lock().unwrap().clone();
        let index: Index = serde_json::from_slice(&objects["mem://out/index"]).unwrap();
        assert_eq!(index.chunks, 4);
        let mut archive = Vec::new();
        for i in 0..index.chunks {
            archive.extend(&objects[&format!("mem://out/{i}")]);
        }
        assert_eq!(hex::encode(Sha256::digest(&archive)), index.sha256);

        // And back in, onto another volume.
        let other = tempfile::tempdir().unwrap();
        http.put("mem://in", archive.clone()).await.unwrap();
        let plan = Plan::In {
            archive_url: "mem://in".into(),
            archive_sha256: index.sha256.clone(),
            archive_size: archive.len() as u64,
            limits: limits(),
        };
        carry_out(&http, &plan, other.path(), scratch.path())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(other.path().join("build/x/out.olean")).unwrap(),
            vec![7u8; 3000]
        );
        assert_eq!(
            std::fs::read(other.path().join("exports/c.ndjson")).unwrap(),
            b"{\"export\":1}\n"
        );
    }

    #[tokio::test]
    async fn a_plan_or_archive_that_is_not_the_named_one_is_refused() {
        let vol = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let http = Memory::default();
        http.put("mem://plan", b"{}".to_vec()).await.unwrap();
        assert!(
            run(
                &http,
                "mem://plan",
                &"0".repeat(64),
                vol.path(),
                scratch.path()
            )
            .await
            .is_err()
        );
        http.put("mem://a", b"x".to_vec()).await.unwrap();
        let plan = Plan::In {
            archive_url: "mem://a".into(),
            archive_sha256: "0".repeat(64),
            archive_size: 1,
            limits: limits(),
        };
        assert!(
            carry_out(&http, &plan, vol.path(), scratch.path())
                .await
                .is_err()
        );
        // Outputs that need more chunks than the plan has.
        std::fs::write(vol.path().join("big"), vec![1u8; 5000]).unwrap();
        let plan = Plan::Out {
            place: vec![],
            paths: vec!["big".into()],
            limits: limits(),
            chunk_bytes: 1000,
            chunk_urls: vec!["mem://c0".into()],
            index_url: "mem://i".into(),
        };
        let e = carry_out(&http, &plan, vol.path(), scratch.path())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("chunks"), "{e}");
    }
}
