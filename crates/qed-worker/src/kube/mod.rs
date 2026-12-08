//! Running steps as Kubernetes Jobs in `qed-verify` (`docs/verification.md`, "Kubernetes").
//!
//! The worker keeps each run's work directory and runs the pipeline as it does locally. Every step
//! is a Job of its own on the run's volume: the run's directory and the volume hold the same paths.
//! Before a step, a `collect` Job copies onto the volume what the worker changed under the paths
//! the step mounts; after it, another copies back what the step may have written. Both move one
//! archive through the staging bucket by pre-signed URLs that the worker makes for exactly those
//! objects, valid for minutes. No Job holds a credential, and the step's exit code comes from the
//! API server, never from the step.

pub mod cluster;
pub mod spec;
pub mod staging;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use object_store::signer::Method;
use qed_verify::collect::{Index, Plan, PlanLimits};
use qed_verify::local::{Command, LOG_QUEUE_CHUNKS, Outcome};
use qed_verify::pipeline::Executor;
use qed_verify::transfer::{self, Item, Limits};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{Sender, channel};

pub use cluster::{Cluster, KubeCluster, Labelled, Quota, Ran, RunPod};
pub use spec::JobSettings;
pub use staging::{S3Staging, Staging};

use crate::config::{Blobs, Config};

/// The PriorityClass of verification pods unless `QED_VERIFY_PRIORITY_CLASS` names another. It
/// must be at or above the cluster autoscaler's expendable cutoff (-10 by default): a pod below it
/// never makes the autoscaler start a node, and the QED Lean pool starts at zero.
pub(crate) const DEFAULT_PRIORITY_CLASS: &str = "qed-verify";

/// What the executor knows of one run's volume.
struct RunVolume {
    /// The run's id, as `qed.so/run` labels it.
    run: String,
    claim: String,
    /// What each path on the volume holds, as the worker last copied it there or back.
    on_volume: BTreeMap<String, Item>,
    seq: u32,
    /// The node of the run's last Job whose node is known: where the volume is attached, and
    /// where the run's next Job should go.
    node: Option<String>,
}

pub struct KubeExecutor {
    cluster: Arc<dyn Cluster>,
    staging: Arc<dyn Staging>,
    pub settings: JobSettings,
    runs: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<RunVolume>>>>,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl KubeExecutor {
    pub async fn new(config: &Config) -> anyhow::Result<KubeExecutor> {
        anyhow::ensure!(
            !config.verify_image.is_empty(),
            "QED_VERIFY_IMAGE must name the verify image by digest"
        );
        let Blobs::S3 {
            staging_bucket,
            region,
            endpoint,
            ..
        } = &config.blobs
        else {
            anyhow::bail!("the kube executor requires S3 storage; set QED_ARTIFACTS_BUCKET");
        };
        let staging = Arc::new(S3Staging::new(staging_bucket, region, endpoint.as_deref())?);
        let pool = var("QED_VERIFY_POOL").unwrap_or_else(|| "sciencehub.sh/pool=qed-lean".into());
        let (k, v) = pool
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("QED_VERIFY_POOL is <label>=<value>"))?;
        let settings = JobSettings {
            namespace: config.namespace.clone(),
            image: config.verify_image.clone(),
            environment_images: config.environment_images.clone(),
            runtime_class: config.runtime_class.clone(),
            pool: (k.into(), v.into()),
            priority_class: Some(
                var("QED_VERIFY_PRIORITY_CLASS").unwrap_or_else(|| DEFAULT_PRIORITY_CLASS.into()),
            ),
            work_root: config.work_root.clone(),
            volume_size: var("QED_VERIFY_VOLUME_SIZE").unwrap_or_else(|| "20Gi".into()),
            storage_class: var("QED_VERIFY_STORAGE_CLASS"),
            step_memory: var("QED_STEP_MEMORY").unwrap_or_else(|| "14Gi".into()),
            step_cpu: var("QED_STEP_CPU").unwrap_or_else(|| "1".into()),
            ttl_after_finished: Duration::from_secs(600),
            collect_timeout: Duration::from_secs(900),
            max_output_bytes: var("QED_VERIFY_MAX_OUTPUT_BYTES")
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(4 << 30),
            chunk_bytes: 64 << 20,
            pull_secret: var("QED_VERIFY_PULL_SECRET"),
        };
        let client = kube::Client::try_default().await?;
        let cluster = Arc::new(KubeCluster::new(client, &settings.namespace));
        KubeExecutor::with(cluster, staging, settings)
    }

    pub fn with(
        cluster: Arc<dyn Cluster>,
        staging: Arc<dyn Staging>,
        settings: JobSettings,
    ) -> anyhow::Result<KubeExecutor> {
        // A step's scratch emptyDir is at /tmp; the run's mounts must not be inside it.
        anyhow::ensure!(
            !settings.work_root.starts_with("/tmp"),
            "QED_WORK_ROOT must not be under /tmp with the kube executor; use a volume of its own"
        );
        anyhow::ensure!(
            settings.work_root.is_absolute(),
            "QED_WORK_ROOT must be absolute"
        );
        // A plan holds one pre-signed URL per chunk and is at most 1 MiB.
        anyhow::ensure!(
            settings.chunk_bytes > 0
                && settings.max_output_bytes.div_ceil(settings.chunk_bytes) < 1024,
            "QED_VERIFY_MAX_OUTPUT_BYTES needs fewer than 1,024 chunks of {} bytes",
            settings.chunk_bytes
        );
        // What a run needs is measured against the quotas every few seconds.
        spec::run_need(&settings)?;
        // Refused at start-up, where the error names the setting; later a bad name would show only
        // as faulted steps.
        if let Some(name) = &settings.pull_secret {
            anyhow::ensure!(
                spec::is_secret_name(name),
                "QED_VERIFY_PULL_SECRET is {name:?}, which is not a Kubernetes Secret name. Use \
                 at most 253 lowercase letters, digits, '-' and '.', with a letter or digit at \
                 each end and on each side of every '.', or leave it unset when the verifier \
                 image is public"
            );
        }
        Ok(KubeExecutor {
            cluster,
            staging,
            settings,
            runs: Mutex::new(HashMap::new()),
        })
    }

    fn staging_dir(&self) -> PathBuf {
        self.settings.work_root.join(".qed-staging")
    }

    async fn volume_of(&self, dir: &Path) -> anyhow::Result<Arc<tokio::sync::Mutex<RunVolume>>> {
        if let Some(v) = self.runs.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
            return Ok(v.clone());
        }
        let claim = dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.starts_with("qed-run-") && n.len() <= 63)
            .ok_or_else(|| anyhow::anyhow!("{} is not a run directory", dir.display()))?
            .to_ascii_lowercase();
        let run = claim.trim_start_matches("qed-run-").to_string();
        self.cluster
            .create_volume(&spec::volume(&self.settings, &claim, &run)?)
            .await?;
        let v = Arc::new(tokio::sync::Mutex::new(RunVolume {
            run,
            claim,
            on_volume: BTreeMap::new(),
            seq: 0,
            node: None,
        }));
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(dir.to_path_buf())
            .or_insert(v.clone());
        Ok(v)
    }

    /// Run `job` for the run of `vol`, preferring the node of the run's last Job whose node is
    /// known, and remember where it ran.
    async fn run_on_volume(
        &self,
        vol: &mut RunVolume,
        mut job: k8s_openapi::api::batch::v1::Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
    ) -> anyhow::Result<qed_verify::local::Outcome> {
        if let Some(node) = &vol.node {
            spec::prefer_node(&mut job, node);
        }
        let ran = self.cluster.run_job(&job, wait, log).await?;
        if ran.node.is_some() {
            vol.node = ran.node;
        }
        Ok(ran.outcome)
    }

    /// Run a `collect` Job with `plan`. Returns its log when it did not succeed.
    async fn collect(
        &self,
        vol: &mut RunVolume,
        name: &str,
        plan: &Plan,
    ) -> anyhow::Result<Result<(), String>> {
        let bytes = serde_json::to_vec(plan)?;
        let sha = hex::encode(Sha256::digest(&bytes));
        let key = format!("{}/{name}.plan", vol.run);
        self.staging.put_bytes(&key, bytes).await?;
        let url = self
            .staging
            .url(Method::GET, &key, self.settings.collect_url_ttl())
            .await?;
        let job = spec::collect_job(&self.settings, name, &vol.run, &vol.claim, &url, &sha)?;
        let (tx, mut rx) = channel(LOG_QUEUE_CHUNKS);
        let wait = spec::job_deadline(self.settings.collect_timeout);
        let run = async move { self.run_on_volume(vol, job, wait, &tx).await };
        const COLLECT_LOG_CAP: usize = 64 << 10;
        let mut tail = VecDeque::new();
        let mut clipped = false;
        let drain = async {
            while let Some(chunk) = rx.recv().await {
                let keep = chunk.len().min(COLLECT_LOG_CAP);
                let remove = (tail.len() + keep).saturating_sub(COLLECT_LOG_CAP);
                clipped |= keep < chunk.len() || remove > 0;
                tail.drain(..remove);
                tail.extend(&chunk[chunk.len() - keep..]);
            }
        };
        let (outcome, ()) = tokio::join!(run, drain);
        let o = outcome?;
        if o.exit_code == Some(0) && !o.timed_out {
            return Ok(Ok(()));
        }
        let bytes = tail.make_contiguous();
        // An incomplete leading line could start inside a signed URL. Redact only full lines.
        let bytes = if clipped {
            bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(&[][..], |newline| &bytes[newline + 1..])
        } else {
            &*bytes
        };
        let tail: String = String::from_utf8_lossy(bytes)
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" / ");
        Ok(Err(match (o.timed_out, &o.sandbox_error, o.exit_code) {
            (true, ..) => "it did not finish in time".to_string(),
            (_, Some(e), _) => without_query_strings(e),
            (_, _, c) => format!("exit {c:?}: {}", without_query_strings(&tail)),
        }))
    }

    fn limits(&self, max_file_bytes: u64) -> PlanLimits {
        PlanLimits {
            max_file_bytes: if max_file_bytes == 0 {
                self.settings.max_output_bytes
            } else {
                max_file_bytes.min(self.settings.max_output_bytes)
            },
            max_total_bytes: self.settings.max_output_bytes,
            max_entries: Limits::default().max_entries,
        }
    }

    /// Copy onto the volume what differs under `paths` between the run's directory and the volume.
    async fn stage_in(
        &self,
        dir: &Path,
        vol: &mut RunVolume,
        seq: u32,
        paths: &[String],
    ) -> anyhow::Result<Result<(), String>> {
        let now = transfer::scan(dir, paths)?;
        let (send, removed) = transfer::diff(&now, &vol.on_volume, paths);
        if send.is_empty() && removed.is_empty() {
            return Ok(Ok(()));
        }
        let name = format!("qed-{}-{seq:04}-in", short(&vol.run));
        std::fs::create_dir_all(self.staging_dir())?;
        let local = self.staging_dir().join(&name);
        let limits = Limits {
            max_file_bytes: u64::MAX,
            max_total_bytes: u64::MAX,
            max_entries: Limits::default().max_entries,
        };
        let size = {
            let mut f = std::io::BufWriter::new(std::fs::File::create(&local)?);
            transfer::write_archive(dir, &send, &removed, &limits, &mut f)?;
            std::io::Write::flush(&mut f)?;
            drop(f);
            std::fs::metadata(&local)?.len()
        };
        let sha = file_sha256(&local)?;
        let key = format!("{}/{name}.archive", vol.run);
        let put = self.staging.put_file(&key, &local).await;
        let _ = std::fs::remove_file(&local);
        put?;
        let plan = Plan::In {
            archive_url: self
                .staging
                .url(Method::GET, &key, self.settings.collect_url_ttl())
                .await?,
            archive_sha256: sha,
            archive_size: size,
            limits: PlanLimits {
                max_file_bytes: size,
                max_total_bytes: size,
                max_entries: limits.max_entries,
            },
        };
        let r = self.collect(vol, &name, &plan).await?;
        if r.is_ok() {
            vol.on_volume.retain(|k, _| {
                !removed
                    .iter()
                    .any(|r| k == r || k.starts_with(&format!("{r}/")))
            });
            vol.on_volume.extend(send);
        }
        Ok(r)
    }

    /// Copy back into the run's directory what the step left under `paths`, after moving its
    /// standard output to `place`.
    async fn stage_out(
        &self,
        dir: &Path,
        vol: &mut RunVolume,
        seq: u32,
        paths: &[String],
        place: Vec<(String, String)>,
        max_file_bytes: u64,
    ) -> anyhow::Result<Result<(), String>> {
        let name = format!("qed-{}-{seq:04}-out", short(&vol.run));
        let chunks = self
            .settings
            .max_output_bytes
            .div_ceil(self.settings.chunk_bytes)
            + 1;
        let mut chunk_urls = Vec::new();
        for i in 0..chunks {
            chunk_urls.push(
                self.staging
                    .url(
                        Method::PUT,
                        &format!("{}/{name}/{i:06}", vol.run),
                        self.settings.collect_url_ttl(),
                    )
                    .await?,
            );
        }
        let index_key = format!("{}/{name}/index", vol.run);
        let plan = Plan::Out {
            place,
            paths: paths.to_vec(),
            limits: self.limits(max_file_bytes),
            chunk_bytes: self.settings.chunk_bytes,
            chunk_urls,
            index_url: self
                .staging
                .url(Method::PUT, &index_key, self.settings.collect_url_ttl())
                .await?,
        };
        // Until the copy back succeeds, the worker does not know what the volume holds there.
        vol.on_volume.retain(|k, _| {
            !paths
                .iter()
                .any(|p| k == p || k.starts_with(&format!("{p}/")))
        });
        if let Err(e) = self.collect(vol, &name, &plan).await? {
            return Ok(Err(e));
        }
        let index: Index =
            serde_json::from_slice(&self.staging.get_bytes(&index_key, 4096).await?)?;
        anyhow::ensure!(
            index.format == transfer::FORMAT
                && index.size <= self.settings.max_output_bytes
                && index.chunks <= chunks,
            "the outputs' index is not one this worker reads"
        );
        std::fs::create_dir_all(self.staging_dir())?;
        let local = self.staging_dir().join(&name);
        let got = self.fetch_chunks(vol, &name, &index, &local).await;
        let result = got.and_then(|()| {
            anyhow::ensure!(
                file_sha256(&local)? == index.sha256,
                "the outputs do not have the SHA-256 their index gives"
            );
            for p in paths {
                let target = dir.join(p);
                if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_dir()) {
                    std::fs::remove_dir_all(&target)?;
                } else if std::fs::symlink_metadata(&target).is_ok() {
                    std::fs::remove_file(&target)?;
                }
            }
            let mut r = BufReader::new(std::fs::File::open(&local)?);
            let limits = Limits::from(self.limits(max_file_bytes));
            Ok(transfer::read_archive(&mut r, dir, Some(paths), &limits)?)
        });
        let _ = std::fs::remove_file(&local);
        vol.on_volume.extend(result?);
        Ok(Ok(()))
    }

    async fn fetch_chunks(
        &self,
        vol: &RunVolume,
        name: &str,
        index: &Index,
        local: &Path,
    ) -> anyhow::Result<()> {
        let mut out = std::fs::File::create(local)?;
        let part = local.with_extension("part");
        for i in 0..index.chunks {
            let n = self
                .staging
                .get_to_file(
                    &format!("{}/{name}/{i:06}", vol.run),
                    &part,
                    self.settings.chunk_bytes,
                )
                .await?;
            anyhow::ensure!(n > 0, "chunk {i} of the outputs is empty");
            std::io::copy(&mut std::fs::File::open(&part)?, &mut out)?;
        }
        let _ = std::fs::remove_file(&part);
        anyhow::ensure!(
            out.metadata()?.len() == index.size,
            "the outputs are not as long as their index says"
        );
        Ok(())
    }

    /// Delete the Jobs and volumes of runs that are not running, however new. `running` is read
    /// after the listing: a run is recorded before its volume and Jobs are made, so a listed object
    /// whose run is not running then belongs to a run that ended.
    pub async fn reap<F, R>(&self, running: F) -> anyhow::Result<usize>
    where
        F: FnOnce() -> R,
        R: std::future::Future<Output = anyhow::Result<HashSet<String>>>,
    {
        let listed = self.cluster.labelled().await?;
        let running = running().await?;
        let mut n = 0;
        for l in listed {
            if running.contains(&l.run) {
                continue;
            }
            if l.job {
                self.cluster.delete_job(&l.name).await?;
            } else {
                self.cluster.delete_volume(&l.name).await?;
                self.staging.delete_prefix(&format!("{}/", l.run)).await?;
            }
            n += 1;
        }
        Ok(n)
    }

    /// What the quotas leave for runs, with `running` read after the listings as in
    /// [`KubeExecutor::reap`]. `None` when no quota limits anything a run needs.
    pub async fn room<F, R>(&self, running: F) -> anyhow::Result<Option<crate::room::Room>>
    where
        F: FnOnce() -> R,
        R: std::future::Future<Output = anyhow::Result<HashSet<String>>>,
    {
        let listed = self.cluster.labelled().await?;
        let pods = self.cluster.run_pods().await?;
        let quotas = self.cluster.quotas().await?;
        let running = running().await?;
        let need = spec::run_need(&self.settings)?;
        Ok(crate::room::room(&quotas, &need, &listed, &pods, &running))
    }
}

fn short(run: &str) -> String {
    run.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn file_sha256(p: &Path) -> anyhow::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

fn fault(why: String) -> Outcome {
    Outcome {
        sandbox_error: Some(why),
        ..Default::default()
    }
}

#[async_trait]
impl Executor for KubeExecutor {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        let dir = spec::run_dir(&self.settings.work_root, &cmd).ok_or_else(|| {
            anyhow::anyhow!(
                "the step names no path under {}",
                self.settings.work_root.display()
            )
        })?;
        let mounts = spec::mounts(&dir, &cmd)?;
        let vol = self.volume_of(&dir).await?;
        let mut vol = vol.lock().await;
        vol.seq += 1;
        let seq = vol.seq;
        let rels: Vec<String> = mounts
            .iter()
            .map(|m| m.sub.clone())
            .filter(|s| !s.is_empty())
            .collect();
        anyhow::ensure!(
            rels.len() == mounts.len(),
            "a step may not mount the whole run directory; name the paths it reads and writes"
        );
        if let Err(why) = self.stage_in(&dir, &mut vol, seq, &rels).await? {
            return Ok(fault(format!(
                "the step's inputs could not be copied to its volume: {why}"
            )));
        }
        let name = format!("qed-{}-{seq:04}-step", short(&vol.run));
        let job = spec::step_job(&self.settings, &name, &vol.run, &vol.claim, &dir, seq, &cmd)?;
        let outcome = self
            .run_on_volume(&mut vol, job, cmd.timeout + Duration::from_secs(900), &log)
            .await?;
        let mut writes: Vec<String> = mounts
            .iter()
            .filter(|m| m.writable)
            .map(|m| m.sub.clone())
            .collect();
        let mut place = Vec::new();
        if let Some(out) = &cmd.stdout_to {
            let to = transfer::rel_under(&dir, out).ok_or_else(|| {
                anyhow::anyhow!("standard output goes to {}, outside the run", out.display())
            })?;
            place.push((format!("{}/stdout", spec::step_dir(seq)), to.clone()));
            writes.push(to);
        }
        if writes.is_empty() || outcome.timed_out || outcome.sandbox_error.is_some() {
            return Ok(outcome);
        }
        match self
            .stage_out(&dir, &mut vol, seq, &writes, place, cmd.max_file_bytes)
            .await
        {
            Ok(Ok(())) => Ok(outcome),
            // A step that failed is judged by its exit code; its outputs are not read.
            Ok(Err(_)) | Err(_) if outcome.exit_code != Some(0) => Ok(outcome),
            Err(e) if crate::room::no_room(&e).is_some() => Err(e),
            Ok(Err(why)) => Ok(Outcome {
                sandbox_error: Some(format!("the step's outputs could not be collected: {why}")),
                ..outcome
            }),
            Err(e) => Ok(Outcome {
                sandbox_error: Some(format!("the step's outputs could not be collected: {e}")),
                ..outcome
            }),
        }
    }

    async fn finish(&self, work: &Path) {
        let vol = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(work);
        let Some(vol) = vol else { return };
        let vol = vol.lock().await;
        if let Err(e) = self.cluster.delete_volume(&vol.claim).await {
            tracing::warn!(claim = %vol.claim, error = %e, "the run's volume stays until the reaper removes it");
        }
        if let Err(e) = self.staging.delete_prefix(&format!("{}/", vol.run)).await {
            tracing::warn!(run = %vol.run, error = %e, "staged files stay until the bucket expires them");
        }
    }

    fn sandbox(&self) -> String {
        format!("job:{}", self.settings.runtime_class)
    }

    fn image(&self) -> String {
        self.settings.image.clone()
    }

    fn host(&self) -> String {
        "kubernetes".into()
    }
}

/// `text` with the query string of every http(s) URL in it replaced by `?…`: the collect step's
/// URLs are pre-signed, and their query strings are credentials.
fn without_query_strings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest
        .find("http://")
        .into_iter()
        .chain(rest.find("https://"))
        .min()
    {
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']'))
            .unwrap_or(url.len());
        match url[..end].find('?') {
            Some(q) => {
                out.push_str(&url[..=q]);
                out.push('…');
            }
            None => out.push_str(&url[..end]),
        }
        rest = &url[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
