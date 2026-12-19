//! The executor against a fake cluster that runs each Job the way its pod spec says: a step in
//! bubblewrap with the volume's sub-paths bound where the spec mounts them, read-only where it
//! says so, and a `collect` Job by `qed-verify collect`'s own code. Staging is memory; each
//! pre-signed URL allows one method on one key.
//!
//! `QED_FAKE_CLUSTER_RUNSC` and `QED_FAKE_CLUSTER_ROOTFS` select a gVisor sandbox per step
//! using the verifier image's filesystem (ADR 0006).

mod adopt;
mod batch;
mod course;
mod library_root;
mod project_export_prestage;
mod runsc;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use qed_verify::collect::Http;
use qed_verify::local::{Command, Outcome, Sandbox, Stage};
use qed_verify::pipeline::Executor;
use serde_json::Value;
use tokio::sync::mpsc::Sender;

use super::*;

/// Objects in memory, the pre-signed URLs handed out, and the keys whose requests fail: each entry
/// is a method and a key suffix, answered as the object store answered on 13 Dec 2026.
#[derive(Default)]
struct MemoryStaging(
    Mutex<BTreeMap<String, Vec<u8>>>,
    Mutex<Vec<String>>,
    Mutex<Vec<(Method, &'static str)>>,
);

impl MemoryStaging {
    fn fail(&self, method: Method, key_suffix: &'static str) {
        self.2.lock().unwrap().push((method, key_suffix));
    }

    fn unavailable(&self, method: Method, key: &str) -> anyhow::Result<()> {
        if self
            .2
            .lock()
            .unwrap()
            .iter()
            .any(|(m, suffix)| *m == method && key.ends_with(suffix))
        {
            return Err(object_store::Error::Generic {
                store: "S3",
                source: format!(
                    "Error performing {method} {key}, after 10 retries - Server returned non-2xx \
                     status code: 503 Service Unavailable"
                )
                .into(),
            }
            .into());
        }
        Ok(())
    }
}

#[async_trait]
impl Staging for MemoryStaging {
    async fn put_file(&self, key: &str, file: &Path) -> anyhow::Result<()> {
        self.put_bytes(key, std::fs::read(file)?).await
    }
    async fn put_bytes(&self, key: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.unavailable(Method::PUT, key)?;
        self.0.lock().unwrap().insert(key.into(), bytes);
        Ok(())
    }
    async fn get_to_file(&self, key: &str, to: &Path, max: u64) -> anyhow::Result<u64> {
        let b = self.get_bytes(key, max).await?;
        std::fs::write(to, &b)?;
        Ok(b.len() as u64)
    }
    async fn get_bytes(&self, key: &str, max: u64) -> anyhow::Result<Vec<u8>> {
        self.unavailable(Method::GET, key)?;
        let b = self
            .0
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no {key}"))?;
        anyhow::ensure!(b.len() as u64 <= max, "{key} is too large");
        Ok(b)
    }
    async fn url(&self, method: Method, key: &str, _ttl: Duration) -> anyhow::Result<String> {
        self.1.lock().unwrap().push(key.to_string());
        Ok(format!("mem://{method}/{key}"))
    }
    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        self.0.lock().unwrap().retain(|k, _| !k.starts_with(prefix));
        Ok(())
    }
}

/// What a `collect` Job reaches with its URLs: one method on one key each.
struct UrlHttp(Arc<MemoryStaging>);

#[async_trait]
impl Http for UrlHttp {
    async fn get(&self, url: &str, to: &mut std::fs::File, max: u64) -> anyhow::Result<u64> {
        let key = url
            .strip_prefix("mem://GET/")
            .ok_or_else(|| anyhow::anyhow!("403: {url} is not a GET URL"))?;
        let b = self.0.get_bytes(key, max).await?;
        std::io::Write::write_all(to, &b)?;
        Ok(b.len() as u64)
    }
    async fn put(&self, url: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let key = url
            .strip_prefix("mem://PUT/")
            .ok_or_else(|| anyhow::anyhow!("403: {url} is not a PUT URL"))?;
        self.0.put_bytes(key, body).await
    }
}

type StepFixture = fn(&Path, &Value) -> (i32, String);

struct FakeCluster {
    volumes: PathBuf,
    staging: Arc<MemoryStaging>,
    jobs: Mutex<Vec<Job>>,
    /// Host paths the steps may read (toolchains), besides the system's own directories.
    read_only: Vec<PathBuf>,
    runsc: Option<runsc::Runtime>,
    /// When set, a step's Job runs this instead of a sandbox, as [`Self::simulate`] does, but it
    /// also sees the pod: a fixture that checks the step's mounts or writes its standard output.
    step_fixture: Option<StepFixture>,
    deleted: Mutex<Vec<String>>,
    /// When set, a step's Job runs no process and no sandbox: this writes on the volume what the
    /// step would and returns its exit code. `collect` Jobs still run `qed-verify collect`.
    simulate: Option<fn(&Path) -> i32>,
    /// Run after a batch pod's supervisor with the batch's directory on the volume; a code it
    /// gives is the pod's exit code instead.
    after_batch: Option<fn(&Path) -> Option<i32>>,
    /// Programs, each with a count of the step Jobs naming it in their command that end with
    /// [`ended_with_128`] and no reason after they ran.
    ends_128: Mutex<Vec<(String, usize)>>,
    /// Step Jobs kept after they end ([`Cluster::run_kept_job`]), until they are deleted. With
    /// [`FakeCluster::simulate`] each runs in a task of its own, which outlives the executor that
    /// made it, as a pod outlives its worker.
    kept: Mutex<BTreeMap<String, KeptRun>>,
    /// Programs, by the end of their path, whose kept step Jobs wait to run while they are listed.
    held: tokio::sync::watch::Sender<Vec<String>>,
    /// The most memory a step Job may have: one whose limit is above it is refused for room, as
    /// when no node had that much free (`true`) or a quota had no room (`false`).
    no_room_above: Mutex<Option<(u64, bool)>>,
    /// How long deleting a Job and waiting until it is gone takes.
    remove_takes: Mutex<Duration>,
}

/// A kept step Job: its spec and, once it ended, its exit code and log.
/// The UID the fake API server gives the Job `name`.
fn uid_of(name: &str) -> String {
    format!("uid-{name}")
}

/// A Job's spec as the API server stores it: with the selector and the labels it generates from
/// the Job's name and UID.
fn stored_spec(job: &Job, uid: &str) -> Value {
    let name = job.metadata.name.clone().unwrap();
    let mut spec = serde_json::to_value(job.spec.as_ref().unwrap()).unwrap();
    spec["selector"] =
        serde_json::json!({"matchLabels": {"batch.kubernetes.io/controller-uid": uid}});
    let labels = spec["template"]["metadata"]["labels"]
        .as_object_mut()
        .unwrap();
    for (k, v) in [
        ("batch.kubernetes.io/job-name", &name),
        ("job-name", &name),
        ("batch.kubernetes.io/controller-uid", &uid.to_string()),
        ("controller-uid", &uid.to_string()),
    ] {
        labels.insert(k.into(), Value::String(v.clone()));
    }
    spec
}

struct KeptRun {
    job: Job,
    ended: tokio::sync::watch::Receiver<Option<(i32, String)>>,
    task: tokio::task::AbortHandle,
}

impl FakeCluster {
    fn job_value(job: &Job) -> Value {
        serde_json::to_value(job).unwrap()
    }

    /// Refuse a step Job whose memory is above [`FakeCluster::no_room_above`].
    fn room_for(&self, j: &Value) -> anyhow::Result<()> {
        let free = *self.no_room_above.lock().unwrap();
        if let Some((free, node)) = free
            && j["spec"]["template"]["metadata"]["labels"]["qed.so/step"] != "collect"
            && spec::bytes(
                j["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"]
                    .as_str()
                    .unwrap_or("0"),
            )? > free
        {
            let waited = Duration::from_secs(600);
            return Err(if node {
                crate::room::NoRoom::for_no_node(
                    "no node had room for the step's pod for 10 minutes",
                    waited,
                )
            } else {
                crate::room::NoRoom::new(
                    "the cluster refused the step's pod for 10 minutes: exceeded quota",
                    waited,
                )
            }
            .into());
        }
        Ok(())
    }

    fn names(&self) -> Vec<String> {
        self.jobs
            .lock()
            .unwrap()
            .iter()
            .map(|j| j.metadata.name.clone().unwrap())
            .collect()
    }

    async fn run_collect(&self, vol: &Path, c: &Value) -> (i32, String) {
        let args: Vec<String> = c["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .collect();
        let arg = |k: &str| args[args.iter().position(|a| a == k).unwrap() + 1].clone();
        let scratch = tempfile::tempdir().unwrap();
        let http = UrlHttp(self.staging.clone());
        match qed_verify::collect::run(
            &http,
            &arg("--plan"),
            &arg("--plan-sha256"),
            vol,
            scratch.path(),
        )
        .await
        {
            Ok(m) => (0, m),
            Err(e) => (
                qed_verify::collect::exit_code(&e),
                format!("qed-verify collect: {e:#}"),
            ),
        }
    }

    fn run_step(&self, vol: &Path, pod: &Value) -> (i32, String) {
        if let Some(fixture) = self.step_fixture {
            return fixture(vol, pod);
        }
        if let Some(runsc) = &self.runsc {
            return runsc.run(vol, pod);
        }
        let c = &pod["containers"][0];
        let mut a: Vec<String> = [
            "--unshare-net",
            "--unshare-pid",
            "--die-with-parent",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut ro: Vec<PathBuf> = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"]
            .iter()
            .map(PathBuf::from)
            .collect();
        ro.extend(self.read_only.iter().cloned());
        for p in ro.iter().filter(|p| p.exists()) {
            a.extend([
                "--ro-bind".into(),
                p.display().to_string(),
                p.display().to_string(),
            ]);
        }
        for m in c["volumeMounts"].as_array().unwrap() {
            let dest = m["mountPath"].as_str().unwrap();
            if m["name"] == "tmp" {
                continue;
            }
            let src = vol.join(m["subPath"].as_str().unwrap_or(""));
            // The kubelet makes a sub-path that is missing.
            std::fs::create_dir_all(&src).unwrap();
            let flag = if m["readOnly"] == true {
                "--ro-bind"
            } else {
                "--bind"
            };
            a.extend([flag.into(), src.display().to_string(), dest.into()]);
        }
        a.extend([
            "--chdir".into(),
            c["workingDir"].as_str().unwrap().into(),
            "--clearenv".into(),
        ]);
        for e in c["env"].as_array().unwrap() {
            a.extend([
                "--setenv".into(),
                e["name"].as_str().unwrap().into(),
                e["value"].as_str().unwrap().into(),
            ]);
        }
        a.push("--".into());
        a.extend(
            c["command"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string()),
        );
        let out = std::process::Command::new("bwrap")
            .args(&a)
            .output()
            .unwrap();
        let mut log = String::from_utf8_lossy(&out.stdout).to_string();
        log.push_str(&String::from_utf8_lossy(&out.stderr));
        (out.status.code().unwrap_or(-1), log)
    }
}

#[async_trait]
impl Cluster for FakeCluster {
    async fn create_volume(&self, pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        std::fs::create_dir_all(self.volumes.join(pvc.metadata.name.as_ref().unwrap()))?;
        Ok(())
    }
    async fn delete_volume(&self, name: &str) -> anyhow::Result<()> {
        let _ = std::fs::remove_dir_all(self.volumes.join(name));
        self.deleted.lock().unwrap().push(name.into());
        Ok(())
    }
    async fn run_job(
        &self,
        job: &Job,
        _wait: Duration,
        log: &Sender<Vec<u8>>,
        _fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        self.jobs.lock().unwrap().push(job.clone());
        let j = Self::job_value(job);
        let pod = &j["spec"]["template"]["spec"];
        self.room_for(&j)?;
        let claim = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|v| v["persistentVolumeClaim"]["claimName"].as_str())
            .unwrap();
        let vol = self.volumes.join(claim);
        anyhow::ensure!(vol.is_dir(), "no volume {claim}");
        let (code, text) =
            if j["spec"]["template"]["metadata"]["labels"]["qed.so/step"] == "collect" {
                self.run_collect(&vol, &pod["containers"][0]).await
            } else if pod["containers"][0]["command"][1] == "batch" {
                let (mut code, text) = match &self.runsc {
                    Some(runsc) => runsc.run(&vol, pod),
                    None => batch::supervise_without_sandbox(&vol, pod),
                };
                if let Some(after) = self.after_batch {
                    code = after(&batch::batch_dir_on(&vol, pod)).unwrap_or(code);
                }
                (code, text)
            } else if let Some(step) = self.simulate {
                (step(&vol), String::from("the step ran\n"))
            } else {
                self.run_step(&vol, pod)
            };
        if std::env::var_os("QED_FAKE_CLUSTER_LOG").is_some() {
            eprintln!(
                "[{}] exit {code}: {}",
                job.metadata.name.as_deref().unwrap_or(""),
                text.trim_end()
            );
        }
        let _ = log.send(text.into_bytes()).await;
        let ends_128 = self
            .ends_128
            .lock()
            .unwrap()
            .iter_mut()
            .any(|(program, left)| {
                let named = pod["containers"][0]["command"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a == program.as_str());
                let ends = named && *left > 0;
                *left -= usize::from(ends);
                ends
            });
        Ok(ran(
            if ends_128 {
                ended_with_128(None)
            } else {
                Outcome {
                    exit_code: Some(code),
                    ..Default::default()
                }
            },
            None,
        ))
    }
    async fn delete_job(&self, name: &str) -> anyhow::Result<()> {
        // A Job deleted while its pod runs stops it.
        if let Some(k) = self.kept.lock().unwrap().remove(name) {
            k.task.abort();
        }
        self.deleted.lock().unwrap().push(name.into());
        Ok(())
    }
    async fn run_kept_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let Some(step) = self.simulate else {
            return self.run_job(job, wait, log, fast_terminal_poll).await;
        };
        self.jobs.lock().unwrap().push(job.clone());
        let name = job.metadata.name.clone().unwrap();
        let j = Self::job_value(job);
        self.room_for(&j)?;
        let pod = &j["spec"]["template"]["spec"];
        let claim = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|v| v["persistentVolumeClaim"]["claimName"].as_str())
            .unwrap();
        let vol = self.volumes.join(claim);
        anyhow::ensure!(vol.is_dir(), "no volume {claim}");
        let command: Vec<String> = pod["containers"][0]["command"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_string())
            .collect();
        let (tx, rx) = tokio::sync::watch::channel(None);
        let mut held = self.held.subscribe();
        let text = String::from("the step ran\n");
        let task = tokio::spawn(async move {
            let _ = held
                .wait_for(|h| {
                    !command
                        .iter()
                        .any(|a| h.iter().any(|p| a.ends_with(p.as_str())))
                })
                .await;
            let code = tokio::task::spawn_blocking(move || step(&vol))
                .await
                .unwrap();
            let _ = tx.send(Some((code, text)));
            // The Job stays until it is deleted.
            std::future::pending::<()>().await;
        });
        self.kept.lock().unwrap().insert(
            name.clone(),
            KeptRun {
                job: job.clone(),
                ended: rx,
                task: task.abort_handle(),
            },
        );
        self.follow_job(&name, &uid_of(&name), wait, log, fast_terminal_poll)
            .await
    }
    async fn follow_job(
        &self,
        name: &str,
        uid: &str,
        _wait: Duration,
        log: &Sender<Vec<u8>>,
        _fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        anyhow::ensure!(uid == uid_of(name), "the Job {name} is another Job");
        let mut ended = self
            .kept
            .lock()
            .unwrap()
            .get(name)
            .map(|k| k.ended.clone())
            .ok_or_else(|| anyhow::anyhow!("no Job {name}"))?;
        let (code, text) = ended
            .wait_for(Option::is_some)
            .await
            .map_err(|_| anyhow::anyhow!("the Job {name} was deleted"))?
            .clone()
            .unwrap();
        let _ = log.send(text.into_bytes()).await;
        // As the API server reports a kept Job's end: a log it never says is whole.
        let ended = pod_status_of(&Outcome {
            exit_code: Some(code),
            ..Default::default()
        });
        let pod = k8s_openapi::api::core::v1::Pod {
            status: ended.clone(),
            ..Default::default()
        };
        Ok(Ran {
            outcome: cluster::outcome_of(&pod, 0, true),
            node: None,
            ended,
        })
    }
    async fn jobs_of_run(&self, run: &str) -> anyhow::Result<Vec<KeptJob>> {
        Ok(self
            .kept
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, k)| k.job.metadata.labels.as_ref().unwrap()["qed.so/run"] == run)
            .map(|(name, k)| KeptJob {
                name: name.clone(),
                uid: uid_of(name),
                spec: stored_spec(&k.job, &uid_of(name)),
                annotations: k.job.metadata.annotations.clone().unwrap_or_default(),
                node: Some("node-a".into()),
                ended: k.ended.borrow().is_some(),
            })
            .collect())
    }
    async fn remove_job(&self, name: &str, uid: &str) -> anyhow::Result<()> {
        // Another Job of that name is not this one's to delete.
        if uid != uid_of(name) {
            return Ok(());
        }
        let takes = *self.remove_takes.lock().unwrap();
        tokio::time::sleep(takes).await;
        self.delete_job(name).await
    }
    async fn job_ended(&self, name: &str, uid: &str) -> anyhow::Result<bool> {
        Ok(uid != uid_of(name)
            || self
                .kept
                .lock()
                .unwrap()
                .get(name)
                .is_none_or(|k| k.ended.borrow().is_some()))
    }
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        Ok(vec![])
    }
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(vec![])
    }
    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
        Ok(vec![])
    }
}

struct Setup {
    _root: tempfile::TempDir,
    exec: KubeExecutor,
    cluster: Arc<FakeCluster>,
    staging: Arc<MemoryStaging>,
    dir: PathBuf,
}

fn setup(max_output_bytes: u64, read_only: Vec<PathBuf>) -> Option<Setup> {
    setup_with(max_output_bytes, read_only, |_| {})
}

fn setup_with(
    max_output_bytes: u64,
    read_only: Vec<PathBuf>,
    adjust: impl FnOnce(&mut JobSettings),
) -> Option<Setup> {
    let runsc = runsc::Runtime::from_env();
    if runsc.is_none() && !Sandbox::available() {
        eprintln!("bubblewrap does not work here; skipped");
        return None;
    }
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(&dir).unwrap();
    let staging = Arc::new(MemoryStaging::default());
    let cluster = Arc::new(FakeCluster {
        volumes: root.path().join("volumes"),
        staging: staging.clone(),
        jobs: Mutex::new(vec![]),
        read_only,
        runsc,
        step_fixture: None,
        deleted: Mutex::new(vec![]),
        simulate: None,
        after_batch: None,
        ends_128: Mutex::default(),
        kept: Mutex::default(),
        held: tokio::sync::watch::channel(vec![]).0,
        no_room_above: Mutex::default(),
        remove_takes: Mutex::default(),
    });
    let mut settings = spec::test_settings(&work);
    settings.max_output_bytes = max_output_bytes;
    settings.chunk_bytes = (max_output_bytes / 64).max(1 << 16);
    adjust(&mut settings);
    let exec = KubeExecutor::with(cluster.clone(), staging.clone(), settings).unwrap();
    Some(Setup {
        _root: root,
        exec,
        cluster,
        staging,
        dir,
    })
}

/// A cluster whose steps run no process ([`FakeCluster::simulate`]), so it needs no sandbox, and a
/// run directory with empty `in` and `out`.
fn setup_simulated(step: fn(&Path) -> i32) -> Setup {
    setup_simulated_with(step, |_| {})
}

fn setup_simulated_with(step: fn(&Path) -> i32, adjust: impl FnOnce(&mut JobSettings)) -> Setup {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-da472352-af50-4719-a0fb-50cd092f0b58");
    for sub in ["in", "out"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::write(
        dir.join("in/QedSubmission.lean"),
        b"theorem x : True := trivial\n",
    )
    .unwrap();
    let staging = Arc::new(MemoryStaging::default());
    let cluster = Arc::new(FakeCluster {
        volumes: root.path().join("volumes"),
        staging: staging.clone(),
        jobs: Mutex::new(vec![]),
        read_only: vec![],
        runsc: None,
        step_fixture: None,
        deleted: Mutex::new(vec![]),
        simulate: Some(step),
        after_batch: None,
        ends_128: Mutex::default(),
        kept: Mutex::default(),
        held: tokio::sync::watch::channel(vec![]).0,
        no_room_above: Mutex::default(),
        remove_takes: Mutex::default(),
    });
    let mut settings = spec::test_settings(&work);
    settings.max_output_bytes = 1 << 20;
    settings.chunk_bytes = 1 << 16;
    adjust(&mut settings);
    let exec = KubeExecutor::with(cluster.clone(), staging.clone(), settings).unwrap();
    Setup {
        _root: root,
        exec,
        cluster,
        staging,
        dir,
    }
}

/// A container that ended with exit code 128 and `reason`, as the executor reads the pod. On
/// 15 Dec 2026 the cluster's runsc, release 20261012.0 under the systemd cgroup driver, reported
/// memory kills so (google/gvisor#14905): containerd gives such an end the reason `Error`.
/// A Job's result in the fake: with the status the API server would give its pod for `outcome`.
fn ran(outcome: Outcome, node: Option<String>) -> Ran {
    Ran {
        ended: pod_status_of(&outcome),
        outcome: Outcome {
            log_incomplete: true,
            ..outcome
        },
        node,
    }
}

/// The status of a pod that ended as `o`, as [`cluster::outcome_of`] reads it: it gives `o`'s
/// exit code, signal, memory kill, runtime error and deadline again.
fn pod_status_of(o: &Outcome) -> Option<k8s_openapi::api::core::v1::PodStatus> {
    let mut status = serde_json::json!({"phase": "Failed"});
    if o.timed_out {
        status["reason"] = "DeadlineExceeded".into();
    }
    if o.exit_code.is_some() || o.signal.is_some() {
        let mut terminated = serde_json::json!({
            "exitCode": o.exit_code.unwrap_or(128 + o.signal.unwrap_or(0))
        });
        if o.out_of_memory.is_some() {
            terminated["reason"] = "OOMKilled".into();
        } else if let Some(signal) = o.signal {
            terminated["signal"] = signal.into();
        } else if o.exit_code == Some(128) && !o.runtime_error_exit {
            terminated["reason"] = "StartError".into();
        }
        status["containerStatuses"] = serde_json::json!([{"name": "step", "ready": false,
            "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": terminated}}]);
    }
    let status: k8s_openapi::api::core::v1::PodStatus = serde_json::from_value(status).unwrap();
    let pod = k8s_openapi::api::core::v1::Pod {
        status: Some(status.clone()),
        ..Default::default()
    };
    let again = cluster::outcome_of(&pod, 0, true);
    let verdict = |o: &Outcome| {
        (
            o.exit_code,
            o.signal,
            o.out_of_memory.is_some(),
            o.runtime_error_exit,
            o.timed_out,
        )
    };
    assert_eq!(
        verdict(&again),
        verdict(o),
        "the fake's pod status for {o:?}"
    );
    Some(status)
}

fn ended_with_128(reason: Option<&str>) -> Outcome {
    let mut terminated = serde_json::json!({"exitCode": 128});
    if let Some(reason) = reason {
        terminated["reason"] = reason.into();
    }
    let pod: k8s_openapi::api::core::v1::Pod = serde_json::from_value(serde_json::json!(
        {"status": {"phase": "Failed", "containerStatuses": [{"name": "step", "ready": false,
         "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": terminated}}]}}
    ))
    .unwrap();
    cluster::outcome_of(&pod, 0, true)
}

/// Take up the run in `dir` as the `generation`th worker to run it, under the fence of a lease
/// claimed just now.
/// The test is the run's only task on `exec`: the registration lasts as long as the executor.
async fn take_up(exec: &KubeExecutor, dir: &Path, generation: u32) -> anyhow::Result<Adopted> {
    let registered = exec.fence(dir, Fence::new(120))?;
    let adopted = exec.adopt(&registered, generation).await?;
    std::mem::forget(registered);
    Ok(adopted)
}

fn sh(dir: &Path, script: &str) -> Command {
    Command {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: dir.join("out"),
        ro: vec![dir.join("in")],
        rw: vec![dir.join("out")],
        timeout: Duration::from_secs(60),
        max_file_bytes: 8 << 30,
        stage: Stage::Build,
        ..Default::default()
    }
}

async fn run(exec: &dyn Executor, cmd: Command) -> (Outcome, String) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let mut log = Vec::new();
    let drain = async {
        while let Some(chunk) = rx.recv().await {
            log.extend(chunk);
        }
    };
    let (outcome, ()) = tokio::join!(exec.run(cmd, tx), drain);
    (outcome.unwrap(), String::from_utf8_lossy(&log).to_string())
}

/// Compare the same ordinary step in raw and gzip mode through both collectors.
#[tokio::test]
async fn staging_codec_preserves_files_and_reports_completed_payload_sizes() {
    let data = b"ordinary proof export\n".repeat(3000);
    let mut sizes = Vec::new();
    for codec in [Codec::Raw, Codec::Gzip1] {
        let Some(setup) = setup_with(1 << 20, vec![], |s| s.stage_codec = codec) else {
            return;
        };
        std::fs::create_dir_all(setup.dir.join("in")).unwrap();
        std::fs::create_dir_all(setup.dir.join("out")).unwrap();
        std::fs::write(setup.dir.join("in/proof.txt"), &data).unwrap();
        let cmd = sh(&setup.dir, "cat ../in/proof.txt > proof.txt");
        let (out, _) = run(&setup.exec, cmd).await;
        assert_eq!(out.exit_code, Some(0));
        assert!(out.sandbox_error.is_none(), "{:?}", out.sandbox_error);
        assert_eq!(
            std::fs::read(setup.dir.join("out/proof.txt")).unwrap(),
            data
        );
        let timing = out.kubernetes_timing.unwrap();
        let attempt = &timing.attempts[0];
        let input = attempt.stage_in_archive.unwrap();
        let output = attempt.stage_out_archive.unwrap();
        for archive in [input, output] {
            assert_eq!(archive.codec, codec);
            assert!(archive.raw_bytes >= data.len() as u64);
            if codec == Codec::Raw {
                assert_eq!(archive.raw_bytes, archive.wire_bytes);
            } else {
                assert!(archive.wire_bytes < archive.raw_bytes);
            }
        }
        sizes.push([input.raw_bytes, output.raw_bytes]);
    }
    assert_eq!(sizes[0], sizes[1]);
}

/// Distinct runs on one worker use the selected codec for both collectors. The old global/raw
/// path remains the default, including a raw run after a selected gzip run.
#[tokio::test]
async fn staging_canary_is_per_run_for_both_collectors() {
    let Some(setup) = setup_with(1 << 20, vec![], |s| s.stage_codec_canary = true) else {
        return;
    };
    let data = b"ordinary proof export\n".repeat(3000);
    let mut sizes = Vec::new();
    for (i, selected) in [false, true, false].into_iter().enumerate() {
        let dir = setup.dir.with_file_name(format!("qed-run-fixture-{i}"));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("in/proof.txt"), &data).unwrap();
        let mut cmd = sh(&dir, "cat ../in/proof.txt > proof.txt");
        cmd.stage_codec_canary = selected;
        let (out, _) = run(&setup.exec, cmd).await;
        assert!(out.ok() && out.sandbox_error.is_none(), "{out:?}");
        assert_eq!(std::fs::read(dir.join("out/proof.txt")).unwrap(), data);
        let timing = out.kubernetes_timing.unwrap();
        let input = timing.attempts[0].stage_in_archive.unwrap();
        let output = timing.attempts[0].stage_out_archive.unwrap();
        let codec = if selected { Codec::Gzip1 } else { Codec::Raw };
        for sample in [input, output] {
            assert_eq!(sample.codec, codec);
            if selected {
                assert!(sample.wire_bytes < sample.raw_bytes);
            } else {
                assert_eq!(sample.wire_bytes, sample.raw_bytes);
            }
        }
        sizes.push([input.raw_bytes, output.raw_bytes]);
        // A different choice for the same run is a typed executor fault before any Job or copy.
        let jobs = setup.cluster.jobs.lock().unwrap().len();
        let mut changed = sh(&dir, "/bin/true");
        changed.stage_codec_canary = !selected;
        let (log, _rx) = tokio::sync::mpsc::channel(8);
        let error = setup.exec.run(changed, log).await.unwrap_err();
        assert!(format!("{error:#}").contains("staging codec cannot change"));
        assert_eq!(setup.cluster.jobs.lock().unwrap().len(), jobs);
    }
    assert_eq!(sizes[0], sizes[1]);
    assert_eq!(sizes[0], sizes[2]);
}

/// Runs nothing: each Job succeeds, on the next node of `nodes` (`None`: the node is not known).
struct PlacingCluster {
    jobs: Mutex<Vec<Job>>,
    nodes: Mutex<Vec<Option<&'static str>>>,
}

#[async_trait]
impl Cluster for PlacingCluster {
    async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        Ok(())
    }
    async fn delete_volume(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn run_job(
        &self,
        job: &Job,
        _wait: Duration,
        _log: &Sender<Vec<u8>>,
        _fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        self.jobs.lock().unwrap().push(job.clone());
        let node = self.nodes.lock().unwrap().remove(0);
        Ok(ran(
            Outcome {
                exit_code: Some(0),
                ..Default::default()
            },
            node.map(String::from),
        ))
    }
    async fn delete_job(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        Ok(vec![])
    }
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(vec![])
    }
    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
        Ok(vec![])
    }
}

/// The node a Job prefers, if any.
fn preferred_node(job: &Job) -> Option<String> {
    let v = serde_json::to_value(job).unwrap();
    let a = &v["spec"]["template"]["spec"]["affinity"]["nodeAffinity"];
    let terms = a["preferredDuringSchedulingIgnoredDuringExecution"].as_array()?;
    assert_eq!(terms.len(), 1);
    assert!(a["requiredDuringSchedulingIgnoredDuringExecution"].is_null());
    let field = &terms[0]["preference"]["matchFields"][0];
    assert_eq!(
        (&field["key"], &field["operator"]),
        (&"metadata.name".into(), &"In".into())
    );
    Some(field["values"][0].as_str()?.to_string())
}

/// A volume moves between nodes slowly, so each Job of a run prefers the node of the one before
/// it, and follows the volume when a Job ran elsewhere.
#[tokio::test]
async fn a_run_prefers_the_node_its_volume_is_on() {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    // The run moves to node-b on its third Job, and one Job's node is not known.
    let placed = [
        Some("node-a"),
        None,
        Some("node-b"),
        Some("node-b"),
        Some("node-b"),
    ];
    let cluster = Arc::new(PlacingCluster {
        jobs: Mutex::new(vec![]),
        nodes: Mutex::new(placed.repeat(4)),
    });
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let staging = Arc::new(MemoryStaging::default());
    let exec = KubeExecutor::with(cluster.clone(), staging, spec::test_settings(&work)).unwrap();
    // Each step has a new input and a path it writes: a Job copies it in, then the step's own Job,
    // then one that copies back. The fake runs none of them, so copying back faults the step.
    for i in 0..4 {
        std::fs::write(dir.join("in/a.txt"), format!("{i}\n")).unwrap();
        let c = Command {
            argv: vec!["/bin/true".into()],
            cwd: dir.join("out"),
            ro: vec![dir.join("in")],
            rw: vec![dir.join("out")],
            timeout: Duration::from_secs(60),
            ..Default::default()
        };
        run(&exec, c).await;
    }
    let jobs = cluster.jobs.lock().unwrap();
    let kinds: Vec<&str> = jobs
        .iter()
        .map(|j| {
            j.metadata
                .name
                .as_deref()
                .unwrap()
                .rsplit('-')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(kinds.len(), 12, "{kinds:?}");
    assert_eq!(&kinds[..3], ["in", "step", "out"], "{kinds:?}");
    let mut last_known: Option<&str> = None;
    for (i, job) in jobs.iter().enumerate() {
        assert_eq!(preferred_node(job).as_deref(), last_known, "Job {i}");
        if let Some(n) = placed[i % placed.len()] {
            last_known = Some(n);
        }
    }
    assert_eq!(preferred_node(&jobs[3]).as_deref(), Some("node-b"));
}

/// One Job a [`HoldingCluster`] ran.
#[derive(Clone)]
struct Held {
    name: String,
    start: std::time::Instant,
    end: std::time::Instant,
    job: Value,
    fast_terminal_poll: bool,
}

impl Held {
    fn is(&self, kind: &str) -> bool {
        self.name.ends_with(&format!("-{kind}"))
    }
    fn memory(&self) -> Value {
        self.job["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"]["memory"]
            .clone()
    }
    fn required_node(&self) -> Option<String> {
        let a = &self.job["spec"]["template"]["spec"]["affinity"]["nodeAffinity"];
        a["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"][0]["matchFields"]
            [0]["values"][0]
            .as_str()
            .map(String::from)
    }
}

/// Runs nothing. A step's Job takes `step`, a `collect` Job `collect`; each succeeds on node-a,
/// except that the first `out_of_memory` step Jobs are ended for their memory. A pod counts as
/// placed on node-a 100 ms after its Job is made.
struct HoldingCluster {
    step: Duration,
    collect: Duration,
    out_of_memory: Mutex<usize>,
    exit_codes: Mutex<std::collections::VecDeque<i32>>,
    volume_barrier: Option<tokio::sync::Barrier>,
    made: Mutex<BTreeMap<String, std::time::Instant>>,
    jobs: Mutex<Vec<Held>>,
    placement_fixture: Option<Vec<k8s_openapi::api::core::v1::Pod>>,
    placement_calls: std::sync::atomic::AtomicUsize,
    /// Optional fixture: keep each step alive until the executor actually reads its node.
    await_readback: bool,
    readback: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// Review of #281, round 2: the first this many batch pods are made, then the API server does
    /// not answer while their pods go on for a step's time.
    lose_batches: Mutex<usize>,
    /// The lost batch pods are lost to a refusal for room.
    lose_for_room: Mutex<bool>,
    /// The next step Jobs end with exit code 128, each with its reason ([`ended_with_128`]).
    ends_128: Mutex<std::collections::VecDeque<Option<&'static str>>>,
}

impl HoldingCluster {
    fn new(step: Duration, collect: Duration) -> HoldingCluster {
        HoldingCluster {
            step,
            collect,
            out_of_memory: Mutex::new(0),
            exit_codes: Mutex::default(),
            volume_barrier: None,
            made: Mutex::default(),
            jobs: Mutex::default(),
            placement_fixture: None,
            placement_calls: std::sync::atomic::AtomicUsize::new(0),
            await_readback: false,
            readback: Mutex::default(),
            lose_batches: Mutex::new(0),
            lose_for_room: Mutex::new(false),
            ends_128: Mutex::default(),
        }
    }

    fn jobs(&self, kind: &str) -> Vec<Held> {
        let mut jobs: Vec<Held> = self
            .jobs
            .lock()
            .unwrap()
            .iter()
            .filter(|j| j.is(kind))
            .cloned()
            .collect();
        jobs.sort_by_key(|j| j.start);
        jobs
    }

    /// Whether some two Jobs of a kind ran at the same time.
    fn overlapped(&self, kind: &str) -> bool {
        let jobs = self.jobs(kind);
        jobs.iter().enumerate().any(|(i, a)| {
            jobs[i + 1..]
                .iter()
                .any(|b| a.start < b.end && b.start < a.end)
        })
    }
}

#[async_trait]
impl Cluster for HoldingCluster {
    async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        if let Some(barrier) = &self.volume_barrier {
            barrier.wait().await;
        }
        Ok(())
    }
    async fn delete_volume(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn run_job(
        &self,
        job: &Job,
        _wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let name = job.metadata.name.clone().unwrap_or_default();
        let start = std::time::Instant::now();
        self.made.lock().unwrap().insert(name.clone(), start);
        // A batch pod takes a step's time.
        let step = name.ends_with("-step") || name.ends_with("-batch");
        let lost = name.ends_with("-batch") && {
            let mut left = self.lose_batches.lock().unwrap();
            let lost = *left > 0;
            *left = left.saturating_sub(1);
            lost
        };
        if lost {
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.jobs.lock().unwrap().push(Held {
                name,
                start,
                end: start + self.step,
                job: serde_json::to_value(job)?,
                fast_terminal_poll,
            });
            if *self.lose_for_room.lock().unwrap() {
                return Err(crate::room::NoRoom::new(
                    "no node had room for the step's pod",
                    Duration::from_secs(60),
                )
                .into());
            }
            anyhow::bail!("the API server did not answer while the pod ran");
        }
        if self.await_readback && step {
            let read = Arc::new(tokio::sync::Notify::new());
            self.readback
                .lock()
                .unwrap()
                .insert(name.clone(), read.clone());
            tokio::time::timeout(Duration::from_secs(10), read.notified()).await?;
        }
        tokio::time::sleep(if step { self.step } else { self.collect }).await;
        self.jobs.lock().unwrap().push(Held {
            name,
            start,
            end: std::time::Instant::now(),
            job: serde_json::to_value(job)?,
            fast_terminal_poll,
        });
        let oom = step && {
            let mut left = self.out_of_memory.lock().unwrap();
            let oom = *left > 0;
            *left = left.saturating_sub(1);
            oom
        };
        let code = if step {
            self.exit_codes.lock().unwrap().pop_front()
        } else {
            None
        };
        let ends_128 = if step && !oom {
            self.ends_128.lock().unwrap().pop_front()
        } else {
            None
        };
        if let Some(code) = code {
            let _ = log
                .send(format!("fixture exit {code}\n").into_bytes())
                .await;
        }
        Ok(ran(
            if oom {
                Outcome {
                    signal: Some(9),
                    out_of_memory: Some(0),
                    ..Default::default()
                }
            } else if let Some(reason) = ends_128 {
                ended_with_128(reason)
            } else {
                Outcome {
                    exit_code: Some(code.unwrap_or(0)),
                    ..Default::default()
                }
            },
            Some("node-a".into()),
        ))
    }
    async fn delete_job(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        Ok(vec![])
    }
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(vec![])
    }
    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
        Ok(vec![])
    }
    async fn placement_pods(&self) -> anyhow::Result<Option<Vec<k8s_openapi::api::core::v1::Pod>>> {
        self.placement_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.placement_fixture.clone())
    }
    async fn node_of(&self, job: &str, _uid: Option<&str>) -> anyhow::Result<Option<String>> {
        let made = self.made.lock().unwrap().get(job).copied();
        let node = made
            .filter(|t| t.elapsed() >= Duration::from_millis(100))
            .map(|_| "node-a".to_string());
        if node.is_some()
            && let Some(read) = self.readback.lock().unwrap().remove(job)
        {
            read.notify_one();
        }
        Ok(node)
    }
}

/// An executor for one run on `cluster`, and the run's directory.
fn holding(
    cluster: Arc<HoldingCluster>,
    adjust: impl FnOnce(&mut JobSettings),
) -> (tempfile::TempDir, KubeExecutor, PathBuf) {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(&dir).unwrap();
    let mut settings = spec::test_settings(&work);
    adjust(&mut settings);
    let exec = KubeExecutor::with(cluster, Arc::new(MemoryStaging::default()), settings).unwrap();
    (root, exec, dir)
}

/// A step that reads `reads`, writes `writes` and needs `memory`, in `dir`.
fn step_in(dir: &Path, reads: &[&str], writes: &[&str], memory: Option<u64>) -> Command {
    Command {
        argv: vec!["/bin/true".into()],
        cwd: PathBuf::from("/tmp"),
        ro: reads.iter().map(|p| dir.join(p)).collect(),
        rw: writes.iter().map(|p| dir.join(p)).collect(),
        timeout: Duration::from_secs(60),
        memory,
        ..Default::default()
    }
}

fn many(s: &mut JobSettings) {
    s.run_steps = 8;
    s.run_memory = "28Gi".into();
}

/// Two steps of one run at once: `a` and `b`, each as `(reads, writes, memory)`. Nothing needs
/// copying in; the writers' copy-back fails in this fake, which does not matter here.
async fn two_steps(
    adjust: impl FnOnce(&mut JobSettings),
    a: (&[&str], &[&str], Option<u64>),
    b: (&[&str], &[&str], Option<u64>),
) -> Arc<HoldingCluster> {
    // Longer than it takes to see where a pod is placed, so that the second can join the first.
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(600),
        Duration::ZERO,
    ));
    let (_root, exec, dir) = holding(cluster.clone(), adjust);
    tokio::join!(
        run(&exec, step_in(&dir, a.0, a.1, a.2)),
        run(&exec, step_in(&dir, b.0, b.1, b.2))
    );
    cluster
}

/// Steps of one run that use different paths run at once; a step that writes what another reads
/// waits for it, and so does a step for which the run has no memory left.
#[tokio::test]
async fn steps_of_one_run_wait_only_for_conflicting_paths_and_the_runs_memory() {
    let gib = Some(2 << 30);
    let c = two_steps(
        many,
        (&["sealed/challenge"], &[], gib),
        (&["sealed/challenge"], &["build/solution"], gib),
    )
    .await;
    assert!(
        c.overlapped("step"),
        "two readers of one path and a disjoint writer"
    );
    let c = two_steps(
        many,
        (&["sealed/solution"], &[], gib),
        (&[], &["sealed"], gib),
    )
    .await;
    assert!(
        !c.overlapped("step"),
        "a writer of what a running step reads"
    );
    let c = two_steps(
        many,
        (&[], &["exports/describe-challenge"], gib),
        (&[], &["exports/describe-solution"], gib),
    )
    .await;
    assert!(c.overlapped("step"), "two writers of different directories");
    // 14Gi each, unmeasured, in a run of 14Gi: one after the other.
    let c = two_steps(
        |s| s.run_steps = 8,
        (&["a"], &[], None),
        (&["b"], &[], None),
    )
    .await;
    assert!(
        !c.overlapped("step"),
        "two steps the run's memory holds only one of"
    );
    assert_eq!(c.jobs("step")[0].memory(), "14336Mi");
    let c = two_steps(|s| s.run_steps = 8, (&["a"], &[], gib), (&["b"], &[], gib)).await;
    assert!(
        c.overlapped("step"),
        "two measured steps that fit the run together"
    );
    assert_eq!(c.jobs("step")[0].memory(), "2048Mi");
}

/// Copies onto the run's volume go one at a time, and a copy that would change what a running
/// step reads waits for that step to end.
#[tokio::test]
async fn copies_onto_the_volume_take_turns_and_wait_for_running_readers() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(800),
        Duration::from_millis(150),
    ));
    let (_root, exec, dir) = holding(cluster.clone(), many);
    for d in ["in/a", "in/b"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
        std::fs::write(dir.join(d).join("f"), d).unwrap();
    }
    let gib = Some(2 << 30);
    tokio::join!(
        run(&exec, step_in(&dir, &["in/a"], &[], gib)),
        run(&exec, step_in(&dir, &["in/b"], &[], gib))
    );
    assert_eq!(cluster.jobs("in").len(), 2);
    assert!(
        !cluster.overlapped("in"),
        "two copies onto one volume at once"
    );
    assert!(cluster.overlapped("step"));

    // A reader of `exports` runs; a file then appears there for another step.
    let reader = run(&exec, step_in(&dir, &["exports"], &[], gib));
    let writer = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::create_dir_all(dir.join("exports")).unwrap();
        std::fs::write(dir.join("exports/x.ndjson"), b"x").unwrap();
        run(&exec, step_in(&dir, &["exports/x.ndjson"], &[], gib)).await
    };
    tokio::join!(reader, writer);
    let steps = cluster.jobs("step");
    let read = &steps[steps.len() - 2];
    let copy = cluster.jobs("in").pop().unwrap();
    assert!(
        read.end <= copy.start,
        "the copy changed exports while a step read it"
    );
}

/// The two initial pair steps share one input transfer regardless of which starts first. Their
/// pods still mount only their own inputs and outputs.
#[tokio::test]
async fn initial_pair_steps_share_one_input_copy_in_either_order() {
    for (codec, solution_first, batch, expected) in [
        (Codec::Raw, false, false, 2),
        (Codec::Raw, true, false, 2),
        (Codec::Raw, false, true, 1),
        (Codec::Raw, true, true, 1),
        (Codec::Gzip1, false, true, 1),
        (Codec::Gzip1, true, true, 1),
    ] {
        let cluster = Arc::new(HoldingCluster::new(
            Duration::from_millis(300),
            Duration::from_millis(20),
        ));
        let (_root, mut exec, dir) = holding(cluster.clone(), |s| {
            many(s);
            s.stage_codec_canary = codec == Codec::Gzip1;
        });
        let staging = Arc::new(MemoryStaging::default());
        exec.staging = staging.clone();
        for path in [
            "sealed/challenge",
            "in/solution",
            "exports/describe-challenge",
            "build/solution",
        ] {
            std::fs::create_dir_all(dir.join(path)).unwrap();
        }
        std::fs::write(dir.join("sealed/challenge/Statement.olean"), b"compiled").unwrap();
        std::fs::write(
            dir.join("in/solution/Solution.lean"),
            b"theorem t : True := True.intro",
        )
        .unwrap();
        let memory = Some(2 << 30);
        let mut export = step_in(
            &dir,
            &["sealed/challenge"],
            &["exports/describe-challenge"],
            memory,
        );
        let mut build = step_in(
            &dir,
            &["sealed/challenge", "in/solution"],
            &["build/solution"],
            memory,
        );
        export.stage_codec_canary = codec == Codec::Gzip1;
        build.stage_codec_canary = export.stage_codec_canary;
        if batch {
            export.prestage = Some(Prestage::PairStart);
            build.prestage = export.prestage;
        }
        let export_argv = vec!["/bin/true".into(), "export".into()];
        export.argv = export_argv;
        let (first, second) = if solution_first {
            tokio::join!(run(&exec, build), run(&exec, export))
        } else {
            tokio::join!(run(&exec, export), run(&exec, build))
        };
        let stages = [&first.0, &second.0]
            .map(|outcome| &outcome.kubernetes_timing.as_ref().unwrap().attempts[0].staging);
        for phases in stages {
            let expected_phases = if batch {
                vec![StagingPhase::Prestage, StagingPhase::In, StagingPhase::Out]
            } else {
                vec![StagingPhase::In, StagingPhase::Out]
            };
            assert_eq!(
                phases.iter().map(|p| p.phase).collect::<Vec<_>>(),
                expected_phases
            );
        }
        if batch {
            let preparations: Vec<_> = [&first.0, &second.0]
                .iter()
                .filter_map(|outcome| {
                    outcome.kubernetes_timing.as_ref().unwrap().attempts[0].staging[0]
                        .collector
                        .as_ref()
                })
                .collect();
            assert_eq!(
                preparations.len(),
                1,
                "only the actual preparation records a collector"
            );
        }
        let samples: Vec<_> = [first.0, second.0]
            .into_iter()
            .filter_map(|outcome| outcome.kubernetes_timing.unwrap().attempts[0].stage_in_archive)
            .collect();
        assert_eq!(
            samples.len(),
            expected,
            "each completed copy is counted once"
        );
        assert!(samples.iter().all(|s| s.codec == codec));
        assert_eq!(
            cluster.jobs("in").len(),
            expected,
            "solution_first={solution_first}, batch={batch}"
        );
        if batch {
            let archives = staging.0.lock().unwrap();
            let (key, bytes) = archives
                .iter()
                .find(|(k, _)| k.ends_with("-in.archive"))
                .unwrap();
            let plan: Plan =
                serde_json::from_slice(&archives[&key.replace(".archive", ".plan")]).unwrap();
            let Plan::In {
                archive_sha256,
                archive_size,
                codec: plan_codec,
                wire,
                ..
            } = plan
            else {
                panic!("expected batch input plan");
            };
            assert_eq!(plan_codec, codec);
            assert_eq!(samples[0].raw_bytes, archive_size);
            assert_eq!(samples[0].wire_bytes, bytes.len() as u64);
            let digest = wire::ArchiveDigest {
                raw: wire::Digest {
                    size: archive_size,
                    sha256: archive_sha256,
                },
                wire,
            };
            let mut archive = tempfile::tempfile().unwrap();
            std::io::Write::write_all(&mut archive, bytes).unwrap();
            let mut reader = wire::verified(&mut archive, codec, &digest, u64::MAX).unwrap();
            let destination = tempfile::tempdir().unwrap();
            let items =
                transfer::read_archive(&mut reader, destination.path(), None, &Limits::default())
                    .unwrap();
            assert_eq!(items.len(), 6, "{items:?}");
            for path in ["build/solution", "exports/describe-challenge"] {
                assert_eq!(items.get(path), Some(&Item::Dir));
            }
        }
        let steps = cluster.jobs("step");
        assert_eq!(steps.len(), 2);
        for step in &steps {
            let c = &step.job["spec"]["template"]["spec"]["containers"][0];
            let mounts: Vec<&str> = c["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["subPath"].as_str())
                .collect();
            let is_export = c["command"][1] == "export";
            assert!(mounts.contains(&"sealed/challenge"));
            assert_eq!(mounts.contains(&"in/solution"), !is_export);
            assert_eq!(mounts.contains(&"build/solution"), !is_export);
            assert_eq!(mounts.contains(&"exports/describe-challenge"), is_export);
        }
    }
}

/// Reader preparation is independent of the initial batch and polling policy. It copies the
/// prepared files and common parent metadata once, with the existing wire checks. Each reader
/// still has its isolated mount list.
#[tokio::test]
async fn pair_export_readers_share_one_config_copy_in_either_order() {
    for (codec, comparator_first, fast_poll) in [
        (Codec::Raw, false, false),
        (Codec::Raw, true, false),
        (Codec::Gzip1, false, false),
        (Codec::Gzip1, true, false),
        (Codec::Raw, false, true),
        (Codec::Raw, true, true),
        (Codec::Gzip1, false, true),
        (Codec::Gzip1, true, true),
    ] {
        let cluster = Arc::new(HoldingCluster::new(
            Duration::from_millis(30),
            Duration::from_millis(10),
        ));
        let (_root, mut exec, dir) = holding(cluster.clone(), |s| {
            many(s);
            s.stage_codec_canary = codec == Codec::Gzip1;
        });
        let staging = Arc::new(MemoryStaging::default());
        exec.staging = staging.clone();
        for path in [
            "sealed/challenge",
            "in/solution",
            "build/solution",
            "exports/describe-challenge",
        ] {
            std::fs::create_dir_all(dir.join(path)).unwrap();
        }
        let fast = exec.fast_terminal_poll();
        let executor: &dyn Executor = if fast_poll { &fast } else { &exec };
        let volume = exec
            .volume_of(
                &dir,
                codec,
                false,
                &RunPolicy {
                    fast_terminal_poll: fast_poll,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(
            exec.prestage(
                &dir,
                &volume,
                Prestage::PairStart,
                &mut None,
                &mut StageMeasurement::new(StagingPhase::Prestage)
            )
            .await
            .unwrap()
            .unwrap()
            .is_some()
        );
        // Stage-out records each export and description path, not the implicit parent directory.
        std::fs::write(dir.join("exports/solution.ndjson"), b"compiled solution").unwrap();
        std::fs::write(dir.join("exports/challenge.ndjson"), b"compiled challenge").unwrap();
        std::fs::create_dir(dir.join("exports/describe-solution")).unwrap();
        std::fs::write(
            dir.join("exports/describe-solution/statement"),
            b"description",
        )
        .unwrap();
        let mut seed = step_in(
            &dir,
            &[
                "exports/solution.ndjson",
                "exports/challenge.ndjson",
                "exports/describe-solution",
            ],
            &[],
            Some(2 << 30),
        );
        seed.stage_codec_canary = codec == Codec::Gzip1;
        assert!(run(executor, seed).await.0.ok());
        {
            let known = volume.volume.lock().await;
            assert!(!known.on_volume.contains_key("exports"));
            assert!(known.on_volume.contains_key("exports/solution.ndjson"));
            assert!(known.on_volume.contains_key("exports/challenge.ndjson"));
            assert!(
                known
                    .on_volume
                    .contains_key("exports/describe-solution/statement")
            );
        }
        let copies_before = cluster.jobs("in").len();
        std::fs::create_dir_all(dir.join("scratch")).unwrap();
        std::fs::create_dir_all(dir.join("comparator/tmp")).unwrap();
        std::fs::write(dir.join("scratch/kernel.json"), b"{}").unwrap();
        std::fs::write(dir.join("comparator/comparator.json"), b"{}").unwrap();
        let mut kernel = step_in(&dir, &["exports", "scratch"], &[], Some(2 << 30));
        kernel.argv.push("kernel".into());
        kernel.stage_codec_canary = codec == Codec::Gzip1;
        kernel.prestage = Some(Prestage::PairExportReaders);
        let mut cmp = step_in(&dir, &["exports", "comparator"], &[], Some(2 << 30));
        cmp.argv.push("comparator".into());
        cmp.stage_codec_canary = kernel.stage_codec_canary;
        cmp.prestage = kernel.prestage;
        let (a, b) = if comparator_first {
            tokio::join!(run(executor, cmp), run(executor, kernel))
        } else {
            tokio::join!(run(executor, kernel), run(executor, cmp))
        };
        assert!(a.0.ok() && b.0.ok());
        let attempts = [&a.0, &b.0].map(|o| &o.kubernetes_timing.as_ref().unwrap().attempts[0]);
        for attempt in attempts {
            let [prep, own] = attempt.staging.as_slice() else {
                panic!("reader prep and input phases")
            };
            assert_eq!(prep.phase, StagingPhase::ReaderPrestage);
            assert_eq!(own.phase, StagingPhase::In);
            assert!(own.collector.is_none());
            assert_eq!(
                attempt.stage_in_elapsed_ms,
                Some(prep.elapsed_ms + own.elapsed_ms)
            );
        }
        assert_eq!(
            attempts
                .iter()
                .filter(|a| a.staging[0].collector.is_some())
                .count(),
            1
        );
        let samples: Vec<_> = [a.0, b.0]
            .into_iter()
            .filter_map(|o| o.kubernetes_timing.unwrap().attempts[0].stage_in_archive)
            .collect();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].codec, codec);
        let copies = cluster.jobs("in");
        assert_eq!(copies.len(), copies_before + 1);
        let name = copies.last().unwrap().job["metadata"]["name"]
            .as_str()
            .unwrap();
        let archives = staging.0.lock().unwrap();
        let key = format!("{}/{name}.archive", volume.id);
        let data = &archives[&key];
        let plan: Plan =
            serde_json::from_slice(&archives[&key.replace(".archive", ".plan")]).unwrap();
        let Plan::In {
            archive_sha256,
            archive_size,
            codec: actual_codec,
            wire,
            ..
        } = plan
        else {
            panic!("expected input plan")
        };
        assert_eq!(actual_codec, codec);
        assert_eq!(samples[0].raw_bytes, archive_size);
        assert_eq!(samples[0].wire_bytes, data.len() as u64);
        let digest = wire::ArchiveDigest {
            raw: wire::Digest {
                size: archive_size,
                sha256: archive_sha256,
            },
            wire,
        };
        let mut archive = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut archive, data).unwrap();
        let mut reader = wire::verified(&mut archive, codec, &digest, u64::MAX).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let items =
            transfer::read_archive(&mut reader, dest.path(), None, &Limits::default()).unwrap();
        assert_eq!(
            items.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "comparator",
                "comparator/comparator.json",
                "comparator/tmp",
                "exports",
                "scratch",
                "scratch/kernel.json"
            ]
        );
        assert!(
            cluster
                .jobs
                .lock()
                .unwrap()
                .iter()
                .all(|job| job.fast_terminal_poll == fast_poll)
        );
        for step in cluster.jobs("step").iter().skip(1) {
            let c = &step.job["spec"]["template"]["spec"]["containers"][0];
            let is_kernel = c["command"][1] == "kernel";
            let paths: Vec<_> = c["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["subPath"].as_str())
                .collect();
            assert!(paths.contains(&"exports"));
            assert_eq!(paths.contains(&"scratch"), is_kernel);
            assert_eq!(paths.contains(&"comparator"), !is_kernel);
        }
    }
}

/// Predictions are present only on the volume. Actual matching inputs need no later collector;
/// a differing restricted config still uses the ordinary checked reader batch.
#[tokio::test]
async fn early_reader_seed_uses_existing_initial_archive_and_later_checks_actual_files() {
    for (codec, differs) in [
        (Codec::Raw, false),
        (Codec::Gzip1, false),
        (Codec::Gzip1, true),
    ] {
        let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
        let (_root, mut exec, dir) = holding(cluster.clone(), |s| {
            many(s);
            s.stage_codec_canary = codec == Codec::Gzip1;
        });
        let staging = Arc::new(MemoryStaging::default());
        exec.staging = staging.clone();
        for path in [
            "sealed/challenge",
            "in/solution",
            "exports/describe-challenge",
            "build/solution",
            "scratch",
        ] {
            std::fs::create_dir_all(dir.join(path)).unwrap();
        }
        std::fs::write(dir.join("sealed/challenge/Statement.olean"), b"compiled").unwrap();
        let env: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let pair: qed_verify::spec::PairSpec = serde_json::from_value(serde_json::json!({
            "source":"fixture", "external_id":"seed", "challenge":[{"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"}],
            "solution":{"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target":"T","target_module":"Statement","candidates":["S"]
        })).unwrap();
        let seed = early_reader_seed::Seed::for_pair(&dir, &env, &pair).unwrap();
        let policy = exec.run_policy(true, Some(seed), false);
        let volume = exec
            .volume_of(&dir, codec, false, &policy.policy)
            .await
            .unwrap();
        assert!(
            exec.prestage(
                &dir,
                &volume,
                Prestage::PairStart,
                &mut None,
                &mut StageMeasurement::new(StagingPhase::Prestage)
            )
            .await
            .unwrap()
            .unwrap()
            .is_some()
        );
        assert!(!dir.join("scratch/nanoda-4.36.json").exists() && !dir.join("comparator").exists());
        let initial = cluster.jobs("in");
        assert_eq!(initial.len(), 1);
        let name = initial[0].job["metadata"]["name"].as_str().unwrap();
        let key = format!("{}/{name}.archive", volume.id);
        let (data, plan) = {
            let archives = staging.0.lock().unwrap();
            (
                archives[&key].clone(),
                serde_json::from_slice::<Plan>(&archives[&key.replace(".archive", ".plan")])
                    .unwrap(),
            )
        };
        let Plan::In {
            archive_sha256,
            archive_size,
            codec: actual_codec,
            wire,
            ..
        } = plan
        else {
            panic!("expected input plan")
        };
        assert_eq!(actual_codec, codec);
        let digest = wire::ArchiveDigest {
            raw: wire::Digest {
                size: archive_size,
                sha256: archive_sha256,
            },
            wire,
        };
        let mut file = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut file, &data).unwrap();
        let mut reader = wire::verified(&mut file, codec, &digest, u64::MAX).unwrap();
        let decoded = tempfile::tempdir().unwrap();
        let items =
            transfer::read_archive(&mut reader, decoded.path(), None, &Limits::default()).unwrap();
        assert_eq!(items.get("exports"), Some(&Item::Dir));
        assert!(
            items.contains_key("scratch/nanoda-4.36.json")
                && items.contains_key("comparator/comparator.json")
        );
        // The verifier pipeline's actual JSON byte equivalence is covered separately; here
        // simulate its completed ordinary preparation after the exports are present.
        std::fs::write(dir.join("exports/solution.ndjson"), b"solution export").unwrap();
        std::fs::write(dir.join("exports/challenge.ndjson"), b"challenge export").unwrap();
        let mut export = step_in(
            &dir,
            &["exports/solution.ndjson", "exports/challenge.ndjson"],
            &[],
            Some(2 << 30),
        );
        export.stage_codec_canary = codec == Codec::Gzip1;
        assert!(run(&policy, export).await.0.ok());
        let before = cluster.jobs("in").len();
        std::fs::create_dir_all(dir.join("comparator/tmp")).unwrap();
        let config = std::fs::read(decoded.path().join("scratch/nanoda-4.36.json")).unwrap();
        let actual = if differs {
            let path = dir.join("scratch/restricted.ndjson");
            std::fs::write(&path, b"ordinary filtered export").unwrap();
            let mut v: Value = serde_json::from_slice(&config).unwrap();
            v["export_file_path"] = serde_json::json!(path);
            serde_json::to_vec(&v).unwrap()
        } else {
            config
        };
        std::fs::write(dir.join("scratch/nanoda-4.36.json"), &actual).unwrap();
        std::fs::copy(
            decoded.path().join("comparator/comparator.json"),
            dir.join("comparator/comparator.json"),
        )
        .unwrap();
        let mut kernel = step_in(&dir, &["exports", "scratch"], &[], Some(2 << 30));
        kernel.stage_codec_canary = codec == Codec::Gzip1;
        kernel.prestage = Some(Prestage::PairExportReaders);
        let mut cmp = step_in(&dir, &["exports", "comparator"], &[], Some(2 << 30));
        cmp.stage_codec_canary = kernel.stage_codec_canary;
        cmp.prestage = kernel.prestage;
        let (a, b) = tokio::join!(run(&policy, kernel), run(&policy, cmp));
        assert!(a.0.ok() && b.0.ok());
        assert_eq!(cluster.jobs("in").len(), before + usize::from(differs));
        for outcome in [&a.0, &b.0] {
            let attempt = &outcome.kubernetes_timing.as_ref().unwrap().attempts[0];
            assert!(
                attempt
                    .staging
                    .iter()
                    .find(|s| s.phase == StagingPhase::In)
                    .unwrap()
                    .collector
                    .is_none()
            );
        }
        let actual_item = transfer::scan(&dir, &["scratch/nanoda-4.36.json".into()]).unwrap();
        assert_eq!(
            volume
                .volume
                .lock()
                .await
                .on_volume
                .get("scratch/nanoda-4.36.json"),
            actual_item.get("scratch/nanoda-4.36.json")
        );
        assert!(
            exec.volume_of(
                &dir,
                codec,
                false,
                &RunPolicy {
                    fast_terminal_poll: true,
                    early_seed: None,
                    ..Default::default()
                }
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn reader_batch_preserves_advisory_full_limit_retry() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (_root, exec, dir) = holding(cluster.clone(), |_| {});
    for path in ["exports", "scratch", "comparator"] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    std::fs::write(dir.join("scratch/kernel.json"), b"{}").unwrap();
    std::fs::write(dir.join("comparator/comparator.json"), b"{}").unwrap();
    let mut cmd = step_in(&dir, &["exports", "scratch"], &[], Some(2 << 30));
    cmd.prestage = Some(Prestage::PairExportReaders);
    let (o, _) = run(&exec, cmd).await;
    assert!(o.ok());
    assert_eq!(o.ran_out_of_memory_at, Some(2 << 30));
    let t = o.kubernetes_timing.unwrap();
    assert_eq!(t.attempts.len(), 2);
    assert_eq!(t.attempts[0].memory_limit_bytes, 2 << 30);
    assert_eq!(t.attempts[1].memory_limit_bytes, 14 << 30);
    assert!(t.attempts[0].stage_in_archive.is_some());
    assert!(t.attempts[1].stage_in_archive.is_none());
    assert_eq!(t.attempts[0].staging[0].phase, StagingPhase::ReaderPrestage);
    assert!(t.attempts[0].staging[0].collector.is_some());
    assert_eq!(t.attempts[1].staging[0].phase, StagingPhase::ReaderPrestage);
    assert!(t.attempts[1].staging[0].collector.is_none());
}

#[tokio::test]
async fn a_run_keeps_its_codec_and_a_different_run_is_independent() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, exec, base_dir) = holding(cluster.clone(), |s| s.stage_codec_canary = true);
    for (i, selected) in [false, true, false].into_iter().enumerate() {
        let dir = base_dir.with_file_name(format!("qed-run-fixture-{i}"));
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/proof.txt"), b"ordinary fixture\n".repeat(3000)).unwrap();
        let mut command = step_in(&dir, &["in"], &[], None);
        command.stage_codec_canary = selected;
        let (out, _) = run(&exec, command.clone()).await;
        assert!(out.ok(), "{out:?}");
        let sample = out.kubernetes_timing.unwrap().attempts[0]
            .stage_in_archive
            .unwrap();
        assert_eq!(
            sample.codec,
            if selected { Codec::Gzip1 } else { Codec::Raw }
        );
        if selected {
            assert!(sample.wire_bytes < sample.raw_bytes);
        } else {
            assert_eq!(sample.wire_bytes, sample.raw_bytes);
        }
        command.stage_codec_canary = !selected;
        let jobs = cluster.jobs("step").len();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        assert!(exec.run(command, tx).await.is_err());
        assert_eq!(cluster.jobs("step").len(), jobs);
    }
    // Both callers miss the cached Run before either creates its volume: exercise the check
    // after insertion as well as the cached path above.
    let mut racing = HoldingCluster::new(Duration::ZERO, Duration::ZERO);
    racing.volume_barrier = Some(tokio::sync::Barrier::new(2));
    let (_root, racing_exec, dir) = holding(Arc::new(racing), |s| s.stage_codec_canary = true);
    let policy = RunPolicy::default();
    let (raw, gzip) = tokio::join!(
        racing_exec.volume_of(&dir, Codec::Raw, false, &policy),
        racing_exec.volume_of(&dir, Codec::Gzip1, false, &policy)
    );
    match (raw, gzip) {
        (Ok(run), Err(error)) => {
            assert_eq!(run.codec, Codec::Raw);
            assert!(error.to_string().contains("staging codec cannot change"));
        }
        (Err(error), Ok(run)) => {
            assert_eq!(run.codec, Codec::Gzip1);
            assert!(error.to_string().contains("staging codec cannot change"));
        }
        _ => panic!("exactly one initial codec must win"),
    }
}

/// The shared preparation cannot reserve or change a fresh directory another step is using.
/// If it has ceased to be fresh, preparation does nothing.
#[tokio::test]
async fn initial_pair_preparation_waits_for_claims_and_skips_nonempty_outputs() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, mut exec, dir) = holding(cluster.clone(), many);
    let staging = Arc::new(MemoryStaging::default());
    exec.staging = staging.clone();
    for path in [
        "sealed/challenge",
        "in/solution",
        "exports/describe-challenge",
        "build/solution",
    ] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    let run = exec
        .volume_of(
            &dir,
            exec.settings.stage_codec,
            false,
            &RunPolicy::default(),
        )
        .await
        .unwrap();
    let writing = run.steps.claim(vec![], vec!["build/solution".into()]).await;
    let mut warm = None;
    let mut measurement = StageMeasurement::new(StagingPhase::Prestage);
    let prep = exec.prestage(&dir, &run, Prestage::PairStart, &mut warm, &mut measurement);
    tokio::pin!(prep);
    assert!(
        futures::poll!(&mut prep).is_pending(),
        "the existing write claim must block preparation"
    );
    assert!(staging.0.lock().unwrap().is_empty());
    std::fs::write(dir.join("build/solution/out.olean"), b"compiled").unwrap();
    drop(writing);
    assert_eq!(prep.await.unwrap().unwrap(), None);
    assert!(
        staging.0.lock().unwrap().is_empty(),
        "no extra data copied on fallback"
    );
    assert!(run.volume.lock().await.on_volume.is_empty());
}

/// While a pod of the run is live, the run's next Job must go to its node, where the volume is
/// attached; it waits until that pod is placed. With no pod live, a Job may go anywhere.
#[tokio::test]
async fn a_jobs_node_is_required_while_a_pod_of_its_run_is_live() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(1500),
        Duration::ZERO,
    ));
    let (_root, exec, dir) = holding(cluster.clone(), many);
    let gib = Some(2 << 30);
    tokio::join!(
        run(&exec, step_in(&dir, &["a"], &[], gib)),
        run(&exec, step_in(&dir, &["b"], &[], gib))
    );
    let steps = cluster.jobs("step");
    assert_eq!(steps[0].required_node(), None);
    assert_eq!(steps[1].required_node().as_deref(), Some("node-a"));
    assert!(
        steps[1].start.duration_since(steps[0].start) >= Duration::from_millis(100),
        "the second Job was made before the first pod was placed"
    );
    run(&exec, step_in(&dir, &["c"], &[], gib)).await;
    assert_eq!(
        cluster.jobs("step")[2].required_node(),
        None,
        "no pod of the run was live"
    );
}

/// The collect plan and its payload URLs all get their full validity after placement.
#[tokio::test]
async fn a_copy_in_signs_its_urls_only_after_placement() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, mut exec, dir) = holding(cluster, many);
    let staging = Arc::new(MemoryStaging::default());
    exec.staging = staging.clone();
    std::fs::write(dir.join("input"), b"x").unwrap();
    let run = exec
        .volume_of(
            &dir,
            exec.settings.stage_codec,
            false,
            &RunPolicy::default(),
        )
        .await
        .unwrap();
    let (_place, _live) = run.placement.enter().await;
    let claimed = run.steps.claim(vec!["input".into()], vec![]).await;
    let paths = vec!["input".into()];
    let mut warm = None;
    let mut measurement = StageMeasurement::new(StagingPhase::In);
    let copy = exec.stage_in(
        &dir,
        &run,
        &claimed,
        1,
        &paths,
        &[],
        false,
        false,
        None,
        &mut warm,
        &mut measurement,
    );
    tokio::pin!(copy);
    assert!(futures::poll!(&mut copy).is_pending());
    assert!(
        staging.1.lock().unwrap().is_empty(),
        "URLs signed before placement"
    );
    run.placement.placed("node-a");
    assert!(copy.await.unwrap().is_ok());
    assert_eq!(staging.1.lock().unwrap().len(), 2, "archive and plan");
}

#[tokio::test]
async fn a_copy_out_signs_its_urls_only_after_placement() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, mut exec, dir) = holding(cluster, many);
    let staging = Arc::new(MemoryStaging::default());
    exec.staging = staging.clone();
    let run = exec
        .volume_of(
            &dir,
            exec.settings.stage_codec,
            false,
            &RunPolicy::default(),
        )
        .await
        .unwrap();
    let (_place, _live) = run.placement.enter().await;
    let paths = vec!["output".into()];
    let mut warm = None;
    let mut measurement = StageMeasurement::new(StagingPhase::Out);
    let copy = exec.stage_out(
        &dir,
        &run,
        1,
        &paths,
        vec![],
        1 << 20,
        &mut warm,
        &mut measurement,
    );
    tokio::pin!(copy);
    assert!(futures::poll!(&mut copy).is_pending());
    assert!(
        staging.1.lock().unwrap().is_empty(),
        "URLs signed before placement"
    );
    run.placement.placed("node-a");
    // The fake collector creates no archive, but the copy submitted its plan.
    assert!(copy.await.unwrap_err().to_string().contains("index"));
    assert!(
        staging.1.lock().unwrap().len() > 2,
        "chunks, index and plan"
    );
}

#[tokio::test]
async fn oom_evidence_reports_the_actual_pod_limit() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.out_of_memory.lock().unwrap() = 2;
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10G".into();
        s.run_memory = s.step_memory.clone();
    });
    let (o, _) = run(&exec, step_in(&dir, &["a"], &[], Some((2 << 30) + 1))).await;
    let asked = cluster.jobs("step");
    let limit = |job: &Held| spec::bytes(job.memory().as_str().unwrap()).unwrap();
    assert_eq!(o.ran_out_of_memory_at, Some(limit(&asked[0])));
    assert_eq!(o.out_of_memory, Some(limit(&asked[1])));
}

#[tokio::test]
async fn assignment_overlap_counts_distinct_runs_and_gaps_on_actual_readback() {
    let mut cluster = HoldingCluster::new(Duration::ZERO, Duration::ZERO);
    cluster.await_readback = true;
    let cluster = Arc::new(cluster);
    let (_root, exec, a) = holding(cluster.clone(), many);
    let b = a.with_file_name("qed-run-1f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(&b).unwrap();
    // Both runs' steps use a missing input, so there is no collector. Both Jobs wait until
    // the existing placement polling observes node-a. The runs stay tracked between steps.
    let ((first, _), (second, _)) = tokio::join!(
        run(&exec, step_in(&a, &["missing"], &[], None)),
        run(&exec, step_in(&b, &["missing"], &[], None))
    );
    let overlap = |o: Outcome| {
        o.kubernetes_timing.unwrap().attempts[0]
            .assignment_overlap
            .unwrap()
    };
    assert!(first.ok() && second.ok());
    let first = overlap(first);
    let second = overlap(second);
    for observation in [first, second] {
        assert_eq!(observation.early.unwrap().tracked_other_runs, 1);
        assert_eq!(observation.terminal.unwrap().tracked_other_runs, 1);
    }
    assert!(
        [first, second]
            .iter()
            .any(|o| o.terminal.unwrap().other_runs_on_node == Some(1))
    );

    let (later, _) = run(&exec, step_in(&a, &["missing"], &[], None)).await;
    assert_eq!(overlap(later).early.unwrap().other_runs_on_node, Some(1));
    exec.finish(&b).await;
    let (later, _) = run(&exec, step_in(&a, &["missing"], &[], None)).await;
    let sample = overlap(later).terminal.unwrap();
    assert_eq!(sample.tracked_other_runs, 0);
    assert_eq!(sample.other_runs_on_node, Some(0));
    assert_eq!(
        cluster
            .placement_calls
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn assignment_overlap_retains_late_collector_readback_and_unknown_step() {
    let root = tempfile::tempdir_in("/var/tmp").unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    std::fs::write(dir.join("in/data"), b"ordinary input").unwrap();
    let cluster = Arc::new(PlacingCluster {
        jobs: Mutex::new(vec![]),
        nodes: Mutex::new(vec![Some("node-a"), None]),
    });
    let mut settings = spec::test_settings(&work);
    settings.run_steps = 1;
    let exec = KubeExecutor::with(cluster, Arc::new(MemoryStaging::default()), settings).unwrap();
    let (out, _) = run(&exec, step_in(&dir, &["in"], &[], None)).await;
    assert!(out.ok());
    let timing = out.kubernetes_timing.unwrap();
    let attempt = &timing.attempts[0];
    let collector = attempt.staging[0].collector.as_ref().unwrap();
    let observation = collector.assignment_overlap.unwrap();
    assert_eq!(observation.early, None);
    assert_eq!(observation.terminal.unwrap().other_runs_on_node, Some(0));
    let observation = attempt.assignment_overlap.unwrap();
    assert_eq!(observation.early, None);
    assert_eq!(
        observation.terminal.unwrap().other_runs_on_node_lower_bound,
        None
    );
    assert_eq!(observation.terminal.unwrap().other_runs_on_node, None);
}

#[tokio::test]
async fn spread_marks_all_selected_jobs_but_constrains_only_first_collector() {
    let id = "env";
    let pin = "ghcr.io/stubbi/qed-env@sha256:abc";
    let settings = spec::test_settings(Path::new("/var/lib/qed"));
    let pods = vec![
        warm_placement::ready_fixture(
            &settings,
            "qed-verify-warm",
            "node-a",
            &settings.image,
            true,
            None,
        ),
        warm_placement::ready_fixture(
            &settings,
            "qed-library-warm",
            "node-a",
            &settings.image,
            true,
            Some((id, pin)),
        ),
    ];
    for selected in [true, false] {
        let mut cluster = HoldingCluster::new(Duration::ZERO, Duration::ZERO);
        cluster.placement_fixture = Some(pods.clone());
        let cluster = Arc::new(cluster);
        let (_root, exec, dir) = holding(cluster.clone(), |s| {
            s.environment_images.insert(id.into(), pin.into());
            s.warm_library = Some((id.into(), pin.into()));
        });
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/data"), b"first ordinary input").unwrap();
        let mut command = step_in(&dir, &["in"], &[], None);
        command.warm_placement_canary = true;
        let policy = exec.run_policy(false, None, selected);
        assert!(run(&policy, command.clone()).await.0.ok());
        std::fs::write(dir.join("in/data"), b"next ordinary input").unwrap();
        assert!(run(&policy, command).await.0.ok());
        let mut jobs = cluster.jobs("in");
        jobs.extend(cluster.jobs("step"));
        jobs.sort_by_key(|j| j.start);
        assert_eq!(jobs.len(), 4);
        assert!(jobs[0].is("in"));
        for (i, held) in jobs.iter().enumerate() {
            let pod = &held.job["spec"]["template"];
            assert_eq!(
                pod["metadata"]["labels"][first_spread::LABEL].as_str(),
                selected.then_some(first_spread::VALUE)
            );
            assert_eq!(
                held.job["metadata"]["labels"][first_spread::LABEL].as_str(),
                selected.then_some(first_spread::VALUE)
            );
            let spec = &pod["spec"];
            assert_eq!(spec["affinity"]["podAntiAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"].is_array(),
                selected && i == 0);
            assert_eq!(spec["runtimeClassName"], "gvisor-qed");
            assert_eq!(spec["nodeSelector"]["sciencehub.sh/pool"], "qed-lean");
            assert_eq!(spec["automountServiceAccountToken"], false);
        }
        let first: Job = serde_json::from_value(jobs[0].job.clone()).unwrap();
        assert_eq!(preferred_node(&first).as_deref(), Some("node-a"));
        let other = exec.run_policy(false, None, !selected);
        let (log, _rx) = channel(8);
        let error = other
            .run(step_in(&dir, &["in"], &[], None), log)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("first placement spread policy cannot change"));
    }
}

#[tokio::test]
async fn spread_is_once_even_when_first_job_returns_no_node() {
    let root = tempfile::tempdir_in("/var/tmp").unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(&dir).unwrap();
    let cluster = Arc::new(PlacingCluster {
        jobs: Mutex::new(vec![]),
        nodes: Mutex::new(vec![None, Some("node-a"), Some("node-a")]),
    });
    let exec = KubeExecutor::with(
        cluster.clone(),
        Arc::new(MemoryStaging::default()),
        spec::test_settings(&work),
    )
    .unwrap();
    let policy = exec.run_policy(false, None, true);
    for _ in 0..3 {
        assert!(
            run(&policy, step_in(&dir, &["missing"], &[], None))
                .await
                .0
                .ok()
        );
    }
    let jobs = cluster.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 3);
    for (i, j) in jobs.iter().enumerate() {
        let job = serde_json::to_value(j).unwrap();
        assert_eq!(
            job["spec"]["template"]["metadata"]["labels"][first_spread::LABEL],
            first_spread::VALUE
        );
        assert_eq!(
            job["spec"]["template"]["spec"]["affinity"]["podAntiAffinity"].is_object(),
            i == 0
        );
    }
}

/// The first collection, rather than the step that follows, owns this observation.
#[tokio::test]
async fn warm_placement_is_one_soft_hint_and_preserves_unknown_evidence() {
    let settings = spec::test_settings(Path::new("/var/lib/qed"));
    let id = "env";
    let pin = "ghcr.io/stubbi/qed-env@sha256:abc";
    let pods = vec![
        warm_placement::ready_fixture(
            &settings,
            "qed-verify-warm",
            "node-a",
            &settings.image,
            true,
            None,
        ),
        warm_placement::ready_fixture(
            &settings,
            "qed-library-warm",
            "node-a",
            &settings.image,
            true,
            Some((id, pin)),
        ),
    ];
    for (selected, available) in [(true, true), (true, false), (false, true)] {
        let mut cluster = HoldingCluster::new(Duration::ZERO, Duration::ZERO);
        cluster.placement_fixture = available.then(|| pods.clone());
        let cluster = Arc::new(cluster);
        let (_root, exec, dir) = holding(cluster.clone(), |s| {
            s.environment_images.insert(id.into(), pin.into());
            s.warm_library = Some((id.into(), pin.into()));
        });
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::write(dir.join("in/f"), b"input").unwrap();
        let mut cmd = step_in(&dir, &["in"], &[], None);
        cmd.warm_placement_canary = selected;
        let (outcome, _) = run(&exec, cmd.clone()).await;
        assert!(outcome.ok());
        let [attempt] = outcome
            .kubernetes_timing
            .as_ref()
            .unwrap()
            .attempts
            .as_slice()
        else {
            panic!("expected one attempt");
        };
        let expected = if selected && available {
            Some(WarmPlacementTiming {
                warm_candidate_nodes: Some(1),
                idle_warm_candidate_nodes: Some(1),
                selected_warm: Some(true),
                other_active_runs_on_selected: Some(0),
            })
        } else {
            selected.then(WarmPlacementTiming::default)
        };
        assert_eq!(attempt.first_warm_placement, expected);
        let first = cluster.jobs("in");
        assert_eq!(first.len(), 1);
        let job: Job = serde_json::from_value(first[0].job.clone()).unwrap();
        assert_eq!(
            preferred_node(&job).as_deref(),
            (selected && available).then_some("node-a")
        );
        let (second, _) = run(&exec, cmd).await;
        assert!(second.ok());
        assert_eq!(
            second.kubernetes_timing.as_ref().unwrap().attempts[0].first_warm_placement,
            None
        );
        assert_eq!(
            cluster
                .placement_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            usize::from(selected)
        );
    }
}

#[tokio::test]
async fn terminal_poll_policy_is_fixed_per_run_for_its_steps_collectors_and_retries() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, exec, dir) = holding(cluster.clone(), |_| {});
    let other = dir.with_file_name("qed-run-fedcba98-6c7a-4e0c-9a51-2b3c4d5e6f70");
    for root in [&dir, &other] {
        std::fs::create_dir_all(root.join("in")).unwrap();
        std::fs::write(root.join("in/proof.txt"), b"ordinary proof input").unwrap();
    }
    // The base executor remains unchanged even while a selected run uses the same cluster.
    let fast = exec.fast_terminal_poll();
    assert!(run(&exec, step_in(&other, &["in"], &[], None)).await.0.ok());
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (out, _) = run(&fast, step_in(&dir, &["in"], &[], Some(2 << 30))).await;
    assert!(out.ok());
    assert_eq!(out.ran_out_of_memory_at, Some(2 << 30));
    assert_eq!(out.kubernetes_timing.unwrap().attempts.len(), 2);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    // The fake collector writes no output index. Its Job was nevertheless observed.
    let (out, _) = run(&fast, step_in(&dir, &["in"], &["out"], None)).await;
    assert!(out.sandbox_error.is_some());
    {
        let jobs = cluster.jobs.lock().unwrap();
        assert!(jobs.iter().any(|j| j.is("out")));
        for j in jobs.iter() {
            assert_eq!(
                j.fast_terminal_poll,
                j.name.starts_with("qed-0f6b1d2e-"),
                "{}",
                j.name
            );
        }
    }

    // Changing the policy on an existing run faults before submitting another Job.
    let (log, _) = tokio::sync::mpsc::channel(8);
    let before = cluster.jobs.lock().unwrap().len();
    let err = exec
        .run(step_in(&dir, &["in"], &[], None), log)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("terminal polling policy cannot change")
    );
    assert_eq!(cluster.jobs.lock().unwrap().len(), before);
    fast.finish(&dir).await;
    let (out, _) = run(&exec, step_in(&other, &["in"], &[], None)).await;
    assert!(out.ok());
}

#[tokio::test]
async fn step_timings_separate_worker_phases_without_inventing_container_time() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(35),
        Duration::from_millis(25),
    ));
    let (_root, exec, dir) = holding(cluster, |_| {});
    std::fs::create_dir_all(dir.join("in")).unwrap();
    std::fs::write(dir.join("in/f"), b"input").unwrap();
    let (o, _) = run(&exec, step_in(&dir, &["in"], &[], None)).await;
    assert!(o.ok());
    let timing = o.kubernetes_timing.as_ref().unwrap();
    let [attempt] = timing.attempts.as_slice() else {
        panic!("expected one attempt, got {timing:?}");
    };
    assert!(attempt.volume_elapsed_ms.is_some());
    assert!(attempt.memory_wait_ms.is_some());
    assert!(attempt.path_wait_ms.is_some());
    assert!(attempt.placement_wait_ms.is_some());
    assert!(attempt.stage_in_elapsed_ms.unwrap() >= 20);
    assert!(attempt.job_elapsed_ms.unwrap() >= 30);
    assert_eq!(attempt.stage_out_elapsed_ms, None);
    assert_eq!(attempt.api_wait_elapsed_ms, Some(o.wall_ms));
    assert_eq!(attempt.container_wall_ms, None);
    assert!(attempt.total_elapsed_ms >= attempt.job_elapsed_ms.unwrap());
    let [stage] = attempt.staging.as_slice() else {
        panic!("expected the input phase, got {:?}", attempt.staging);
    };
    assert_eq!(stage.phase, qed_verify::telemetry::StagingPhase::In);
    assert_eq!(stage.elapsed_ms, attempt.stage_in_elapsed_ms.unwrap());
    assert!(stage.copy_wait_ms.is_some());
    assert!(stage.placement_wait_ms.is_some());
    let collector = stage.collector.as_ref().unwrap();
    assert!(collector.job_elapsed_ms >= 20);
    assert_eq!(collector.job_exit_code, Some(0));
    assert_eq!(collector.job_timed_out, Some(false));
    assert_eq!(collector.job_out_of_memory, Some(false));
    assert_eq!(collector.container_wall_ms, None);
    assert_eq!(collector.pod_timing, None);

    let (again, _) = run(&exec, step_in(&dir, &["in"], &[], None)).await;
    let again = &again.kubernetes_timing.unwrap().attempts[0];
    let [stage] = again.staging.as_slice() else {
        panic!("expected the no-op input phase, got {:?}", again.staging);
    };
    assert_eq!(stage.phase, qed_verify::telemetry::StagingPhase::In);
    assert!(stage.copy_wait_ms.is_some());
    assert!(
        stage.collector.is_none(),
        "no collector for unchanged input"
    );
}

#[tokio::test]
async fn step_timings_include_attempted_output_collection_even_if_it_fails() {
    let cluster = Arc::new(HoldingCluster::new(
        Duration::from_millis(35),
        Duration::from_millis(25),
    ));
    let (_root, exec, dir) = holding(cluster, |_| {});
    std::fs::create_dir_all(dir.join("out")).unwrap();
    // HoldingCluster succeeds its Jobs but writes no output index.
    let (o, _) = run(&exec, step_in(&dir, &[], &["out"], None)).await;
    assert!(o.sandbox_error.is_some());
    let attempt = &o.kubernetes_timing.as_ref().unwrap().attempts[0];
    assert_eq!(attempt.job_exit_code, Some(0));
    assert!(attempt.stage_out_elapsed_ms.unwrap() >= 20);
    let [input, output] = attempt.staging.as_slice() else {
        panic!("expected input then output phases");
    };
    assert_eq!(input.phase, qed_verify::telemetry::StagingPhase::In);
    assert_eq!(output.phase, qed_verify::telemetry::StagingPhase::Out);
    assert_eq!(output.elapsed_ms, attempt.stage_out_elapsed_ms.unwrap());
    assert_eq!(output.copy_wait_ms, None);
    assert_eq!(output.collector.as_ref().unwrap().job_exit_code, Some(0));
    assert!(
        attempt.stage_out_archive.is_none(),
        "collector succeeded, download did not"
    );
}

/// A step that asked for its measured need and ran out of it runs once more with
/// `QED_STEP_MEMORY`, and its log says so; a step that had `QED_STEP_MEMORY` is not run again.
#[tokio::test]
async fn counted_memory_canary_retries_every_unsuccessful_outcome_at_full_limit() {
    for (first, final_code, expected_limits) in [
        (0, 0, vec!["5120Mi"]),
        (1, 0, vec!["5120Mi", "10240Mi"]),
        (1, 1, vec!["5120Mi", "10240Mi"]),
        (2, 0, vec!["5120Mi", "10240Mi"]),
    ] {
        let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
        *cluster.exit_codes.lock().unwrap() = [first, final_code].into();
        let (_root, exec, dir) = holding(cluster.clone(), |s| {
            s.step_memory = "10Gi".into();
            s.run_memory = "20Gi".into();
            s.stage_codec_canary = true;
        });
        std::fs::create_dir_all(dir.join("sealed")).unwrap();
        let mut cmd = step_in(&dir, &["sealed"], &[], Some(5 << 30));
        cmd.timeout = Duration::from_secs(150);
        cmd.replay_memory_canary = true;
        cmd.stage_codec_canary = true;
        let (outcome, log) = run(&exec, cmd).await;
        assert_eq!(outcome.exit_code, Some(final_code));
        let jobs = cluster.jobs("step");
        let actual: Vec<_> = jobs
            .iter()
            .map(|j| {
                j.job["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["memory"]
                    .as_str()
                    .unwrap()
            })
            .collect();
        assert_eq!(actual, expected_limits);
        let timing = outcome.kubernetes_timing.as_ref().unwrap();
        assert_eq!(timing.attempts.len(), jobs.len());
        assert_eq!(timing.attempts[0].job_exit_code, Some(first));
        assert_eq!(
            timing.attempts[0].stage_in_archive.unwrap().codec,
            Codec::Gzip1
        );
        if first != 0 {
            assert_eq!(timing.attempts[1].job_exit_code, Some(final_code));
            let first_pod = &jobs[0].job["spec"]["template"]["spec"];
            let second_pod = &jobs[1].job["spec"]["template"]["spec"];
            for field in ["command", "env", "volumeMounts"] {
                assert_eq!(
                    first_pod["containers"][0][field],
                    second_pod["containers"][0][field]
                );
            }
            assert!(second_pod["activeDeadlineSeconds"].as_u64().unwrap() < 150);
            assert!(
                timing.attempts[1]
                    .full_retry_timeout_remaining_secs
                    .is_some()
            );
            assert!(log.contains("fixture exit 1") || log.contains("fixture exit 2"));
            assert!(
                String::from_utf8_lossy(outcome.retry_log_head.as_ref().unwrap())
                    .contains(&format!("fixture exit {final_code}"))
            );
        }
        assert_eq!(outcome.ran_out_of_memory_at, None);
    }
}

#[tokio::test]
async fn counted_memory_canary_reports_only_full_limit_oom_after_two_memory_failures() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.out_of_memory.lock().unwrap() = 2;
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    });
    std::fs::create_dir_all(dir.join("sealed")).unwrap();
    let mut cmd = step_in(&dir, &["sealed"], &[], Some(5 << 30));
    cmd.timeout = Duration::from_secs(150);
    cmd.replay_memory_canary = true;
    let (outcome, _) = run(&exec, cmd).await;
    assert_eq!(outcome.out_of_memory, Some(10 << 30));
    assert_eq!(outcome.ran_out_of_memory_at, Some(5 << 30));
    let timing = outcome.kubernetes_timing.unwrap();
    assert_eq!(timing.attempts.len(), 2);
    assert_eq!(timing.attempts[0].memory_limit_bytes, 5 << 30);
    assert_eq!(timing.attempts[1].memory_limit_bytes, 10 << 30);
    assert!(
        timing
            .attempts
            .iter()
            .all(|a| a.job_out_of_memory == Some(true))
    );
    assert_eq!(
        timing.attempts[0].replay_memory_canary.unwrap().failure,
        Some(qed_verify::telemetry::CanaryFailure::OutOfMemory)
    );
}

#[tokio::test]
async fn counted_memory_canary_without_enough_time_faults_without_a_rejection() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.exit_codes.lock().unwrap() = [1].into();
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    });
    std::fs::create_dir_all(dir.join("sealed")).unwrap();
    let mut cmd = step_in(&dir, &["sealed"], &[], Some(5 << 30));
    cmd.timeout = Duration::from_secs(60);
    cmd.replay_memory_canary = true;
    let (outcome, _) = run(&exec, cmd).await;
    assert_eq!(cluster.jobs("step").len(), 1);
    assert_eq!(outcome.exit_code, None);
    assert!(outcome.sandbox_error.is_some());
    let timing = &outcome.kubernetes_timing.unwrap().attempts[0];
    assert_eq!(timing.job_exit_code, Some(1));
    assert_eq!(
        timing.replay_memory_canary.unwrap().disposition,
        qed_verify::telemetry::CanaryDisposition::InsufficientBudget
    );
}

/// The final volume lock can consume the last enforceable seconds after placement.
#[tokio::test]
async fn the_full_retry_checks_its_budget_after_the_last_volume_lock() {
    for selected in [false, true] {
        let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
        let (_root, exec, dir) = holding(cluster.clone(), |s| {
            s.step_memory = "10Gi".into();
            s.run_memory = "20Gi".into();
        });
        std::fs::create_dir_all(dir.join("sealed")).unwrap();
        let mut cmd = step_in(&dir, &["sealed"], &[], None);
        cmd.timeout = Duration::from_secs(120);
        let run = exec
            .volume_of(
                &dir,
                exec.settings.stage_codec,
                false,
                &RunPolicy {
                    first_placement_spread: selected,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let lock = run.volume.lock().await;
        let job = spec::step_job(
            &exec.settings,
            "fixture-step",
            &run.id,
            &run.claim,
            &dir,
            1,
            &cmd,
        )
        .unwrap();
        let (log, _rx) = tokio::sync::mpsc::channel(8);
        let mut timing = KubernetesAttemptTiming::default();
        let deadline = Instant::now() + spec::MIN_POD_DEADLINE + Duration::from_millis(200);
        let outcome = {
            let result = exec.run_on_volume(
                &run,
                job,
                Duration::from_secs(1200),
                &log,
                &mut timing,
                Some(deadline),
            );
            tokio::pin!(result);
            assert!(
                futures::poll!(&mut result).is_pending(),
                "the Job is still waiting on the volume lock"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(lock);
            result.await.unwrap()
        };
        assert!(outcome.sandbox_error.is_some());
        assert!(cluster.jobs("step").is_empty());
        assert!(
            timing.full_retry_timeout_remaining_secs.unwrap() < spec::MIN_POD_DEADLINE.as_secs()
        );
        assert_eq!(timing.job_elapsed_ms, None);
        assert!(!run.first_spread_submitted.load(Ordering::Relaxed));
    }
}

#[tokio::test]
async fn a_full_retry_which_expires_during_setup_submits_no_main_job() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    });
    std::fs::create_dir_all(dir.join("sealed")).unwrap();
    let mut cmd = step_in(&dir, &["sealed"], &[], None);
    cmd.replay_retry_deadline = Some(Instant::now());
    let (log, _rx) = tokio::sync::mpsc::channel(8);
    let outcome = exec.run(cmd, log).await.unwrap();
    let timing = outcome.kubernetes_timing.as_ref().unwrap();
    assert!(cluster.jobs("step").is_empty());
    assert!(outcome.sandbox_error.is_some());
    assert_eq!(
        timing.attempts[0].full_retry_timeout_remaining_secs,
        Some(0)
    );
    assert_eq!(timing.attempts[0].job_elapsed_ms, None);
    assert_eq!(timing.attempts[0].job_exit_code, None);
}

#[tokio::test]
async fn a_measured_step_that_runs_out_of_memory_runs_again_with_the_most() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (_root, exec, dir) = holding(cluster.clone(), |_| {});
    let (o, log) = run(&exec, step_in(&dir, &["a"], &[], Some(2 << 30))).await;
    assert_eq!(o.exit_code, Some(0), "{o:?}");
    assert_eq!(
        (o.out_of_memory, o.ran_out_of_memory_at),
        (None, Some(2 << 30))
    );
    assert!(
        log.contains("[qed: the step used all of its 2048 MiB; it runs again with 14336 MiB]"),
        "{log}"
    );
    let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
    assert_eq!(asked, ["2048Mi", "14336Mi"]);

    let timing = o.kubernetes_timing.as_ref().unwrap();
    assert_eq!(timing.attempts.len(), 2);
    let (first, second) = (&timing.attempts[0], &timing.attempts[1]);
    assert_eq!(first.memory_limit_bytes, 2 << 30);
    assert_eq!(first.job_out_of_memory, Some(true));
    assert_eq!(second.memory_limit_bytes, 14 << 30);
    assert_eq!(second.job_out_of_memory, Some(false));
    assert_eq!(second.job_exit_code, Some(0));
    for attempt in &timing.attempts {
        assert!(attempt.job_elapsed_ms.is_some());
        assert_eq!(attempt.container_wall_ms, None);
    }
    let evidence = serde_json::to_value(timing).unwrap();
    assert_eq!(evidence["cpu_ms"], Value::Null);
    assert_eq!(evidence["peak_memory_bytes"], Value::Null);

    *cluster.out_of_memory.lock().unwrap() = 1;
    let (o, _) = run(&exec, step_in(&dir, &["b"], &[], None)).await;
    assert_eq!(o.out_of_memory, Some(14 << 30));
    assert_eq!(o.ran_out_of_memory_at, None);
    assert_eq!(cluster.jobs("step").len(), 3);
}

/// A library replay root's step that used all of the step memory runs once more with the memory
/// the pipeline names for it, above the step memory and up to the run's (ADR 0048). A second
/// overrun is reported at the larger limit.
#[tokio::test]
async fn a_step_runs_again_above_the_step_memory_when_its_command_asks() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    });
    let more = |name: &str| Command {
        retry_memory: Some(16 << 30),
        ..step_in(&dir, &[name], &[], None)
    };
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (o, log) = run(&exec, more("a")).await;
    assert_eq!(o.exit_code, Some(0), "{o:?}");
    assert_eq!(
        (o.out_of_memory, o.ran_out_of_memory_at),
        (None, Some(10 << 30))
    );
    assert!(
        log.contains("[qed: the step used all of its 10240 MiB; it runs again with 16384 MiB]"),
        "{log}"
    );
    let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
    assert_eq!(asked, ["10240Mi", "16384Mi"]);

    *cluster.out_of_memory.lock().unwrap() = 2;
    let (o, _) = run(&exec, more("b")).await;
    assert_eq!(
        (o.out_of_memory, o.ran_out_of_memory_at),
        (Some(16 << 30), Some(10 << 30))
    );

    // Without it, a step at the step memory runs once.
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (o, _) = run(&exec, step_in(&dir, &["c"], &[], None)).await;
    assert_eq!(o.out_of_memory, Some(10 << 30));
    assert_eq!(cluster.jobs("step").len(), 5);
}

/// The run's memory bounds the retry: its steps share one node and one budget (ADR 0024).
#[tokio::test]
async fn a_retry_above_the_step_memory_stays_within_the_runs_memory() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    *cluster.out_of_memory.lock().unwrap() = 1;
    let (_root, exec, dir) = holding(cluster.clone(), |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "12Gi".into();
    });
    let cmd = Command {
        retry_memory: Some(16 << 30),
        ..step_in(&dir, &["a"], &[], None)
    };
    let (o, _) = run(&exec, cmd).await;
    assert_eq!(o.exit_code, Some(0), "{o:?}");
    let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
    assert_eq!(asked, ["10240Mi", "12288Mi"]);
}

/// The executor of a library replay root's steps, at production's step memory and run memory.
fn root_memory(cluster: Arc<HoldingCluster>) -> (tempfile::TempDir, KubeExecutor, PathBuf) {
    holding(cluster, |s| {
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
    })
}

/// A step with a memory retry whose container ended with exit code 128 and no reason, or
/// containerd's generic `Error`, runs again with the most it may use, as after a memory kill: runsc
/// 20261012.0 reports a memory kill so under the systemd cgroup driver. Nothing records that the
/// step ran out of memory.
#[tokio::test]
async fn a_step_with_a_memory_retry_that_ended_with_128_runs_again_with_the_most() {
    for reason in [None, Some("Error")] {
        let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
        cluster.ends_128.lock().unwrap().push_back(reason);
        let (_root, exec, dir) = root_memory(cluster.clone());
        let cmd = Command {
            retry_memory: Some(16 << 30),
            ..step_in(&dir, &["a"], &[], None)
        };
        let (o, log) = run(&exec, cmd).await;
        assert_eq!(o.exit_code, Some(0), "{reason:?}: {o:?}");
        assert_eq!((o.out_of_memory, o.ran_out_of_memory_at), (None, None));
        assert_eq!(o.ran_again_after_runtime_error_at, Some(10 << 30));
        assert!(!o.runtime_error_exit);
        assert!(!log.contains("used all of its"), "{log}");
        assert!(
            log.contains(
                "[qed: the step ended with exit code 128 at 10240 MiB. 128 is the container \
                 runtime's internal error code, which runsc 20261012.0 also gives a memory kill \
                 under the systemd cgroup driver. It runs again with 16384 MiB]"
            ),
            "{log}"
        );
        let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
        assert_eq!(asked, ["10240Mi", "16384Mi"], "{reason:?}");
        let timing = o.kubernetes_timing.as_ref().unwrap();
        assert_eq!(timing.attempts[0].job_exit_code, Some(128));
        assert_eq!(timing.attempts[0].job_out_of_memory, Some(false));
        assert_eq!(timing.attempts[1].job_exit_code, Some(0));
    }

    // A measured step, below the step memory, runs again with the step memory.
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    cluster.ends_128.lock().unwrap().push_back(None);
    let (_root, exec, dir) = holding(cluster.clone(), |_| {});
    let (o, _) = run(&exec, step_in(&dir, &["a"], &[], Some(2 << 30))).await;
    assert_eq!(o.exit_code, Some(0), "{o:?}");
    assert_eq!(o.ran_again_after_runtime_error_at, Some(2 << 30));
    let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
    assert_eq!(asked, ["2048Mi", "14336Mi"]);
}

/// A retry that ends with 128 again is the step's end: exit code 128, which is no verdict, and
/// never out of memory.
#[tokio::test]
async fn a_memory_retry_that_ends_with_128_again_ends_with_128() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    cluster.ends_128.lock().unwrap().extend([None, None]);
    let (_root, exec, dir) = root_memory(cluster.clone());
    let cmd = Command {
        retry_memory: Some(16 << 30),
        ..step_in(&dir, &["a"], &[], None)
    };
    let (o, _) = run(&exec, cmd).await;
    assert_eq!((o.exit_code, o.signal), (Some(128), None), "{o:?}");
    assert_eq!((o.out_of_memory, o.ran_out_of_memory_at), (None, None));
    assert!(o.runtime_error_exit && !o.ok());
    assert_eq!(o.ran_again_after_runtime_error_at, Some(10 << 30));
    let asked: Vec<Value> = cluster.jobs("step").iter().map(Held::memory).collect();
    assert_eq!(asked, ["10240Mi", "16384Mi"]);
}

/// Exit 128 of a step without a memory retry stays what it was: one Job, and exit code 128. So
/// does a container that never started, which containerd reports as 128 with `StartError`: no
/// process of the step used memory.
#[tokio::test]
async fn exit_128_without_a_memory_retry_or_from_a_start_error_runs_once() {
    let cluster = Arc::new(HoldingCluster::new(Duration::ZERO, Duration::ZERO));
    cluster.ends_128.lock().unwrap().push_back(None);
    let (_root, exec, dir) = root_memory(cluster.clone());
    let (o, _) = run(&exec, step_in(&dir, &["a"], &[], None)).await;
    assert_eq!((o.exit_code, o.signal), (Some(128), None), "{o:?}");
    assert_eq!((o.out_of_memory, o.ran_out_of_memory_at), (None, None));
    assert_eq!(o.ran_again_after_runtime_error_at, None);
    assert_eq!(cluster.jobs("step").len(), 1);

    cluster
        .ends_128
        .lock()
        .unwrap()
        .push_back(Some("StartError"));
    let cmd = Command {
        retry_memory: Some(16 << 30),
        ..step_in(&dir, &["b"], &[], None)
    };
    let (o, _) = run(&exec, cmd).await;
    assert_eq!((o.exit_code, o.signal), (Some(128), None), "{o:?}");
    assert!(!o.runtime_error_exit);
    assert_eq!(cluster.jobs("step").len(), 2);
}

/// What a step writes only to its scratch directories is not copied back: no Job but its own.
#[tokio::test]
async fn a_step_with_only_scratch_to_write_copies_nothing_back() {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(dir.join("comparator/tmp")).unwrap();
    let cluster = Arc::new(PlacingCluster {
        jobs: Mutex::new(vec![]),
        nodes: Mutex::new(vec![None; 4]),
    });
    let exec = KubeExecutor::with(
        cluster.clone(),
        Arc::new(MemoryStaging::default()),
        spec::test_settings(&work),
    )
    .unwrap();
    let cmd = Command {
        argv: vec!["/bin/true".into()],
        cwd: dir.join("comparator"),
        ro: vec![dir.join("comparator")],
        scratch: vec![dir.join("comparator/tmp")],
        timeout: Duration::from_secs(60),
        ..Default::default()
    };
    let (o, _) = run(&exec, cmd).await;
    assert_eq!(o.exit_code, Some(0), "{o:?}");
    let names: Vec<String> = cluster
        .jobs
        .lock()
        .unwrap()
        .iter()
        .map(|j| j.metadata.name.clone().unwrap())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names[0].ends_with("-in") && names[1].ends_with("-step"),
        "{names:?}"
    );
}

#[tokio::test]
async fn a_step_reads_its_inputs_and_its_outputs_come_back() {
    let Some(s) = setup(1 << 20, vec![]) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("in")).unwrap();
    std::fs::create_dir_all(d.join("out")).unwrap();
    std::fs::write(d.join("in/a.txt"), b"statement\n").unwrap();
    let script = "cat ../in/a.txt > b.txt; mkdir -p sub; echo built > sub/c.olean; \
                  (echo tamper > ../in/a.txt) 2>/dev/null || echo read-only; echo done";
    let (o, log) = run(&s.exec, sh(d, script)).await;
    assert_eq!(o.exit_code, Some(0), "{log}");
    assert!(log.contains("read-only") && log.contains("done"), "{log}");
    assert_eq!(std::fs::read(d.join("out/b.txt")).unwrap(), b"statement\n");
    assert_eq!(
        std::fs::read(d.join("out/sub/c.olean")).unwrap(),
        b"built\n"
    );
    assert_eq!(std::fs::read(d.join("in/a.txt")).unwrap(), b"statement\n");
    let names = s.cluster.names();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(
        names[0].ends_with("-0001-in")
            && names[1].ends_with("-0001-step")
            && names[2].ends_with("-0001-out")
    );

    // A step that reads what is on the volume already needs nothing copied in, and writes nothing.
    let mut c = sh(d, "cat b.txt");
    c.ro = vec![d.join("out")];
    c.rw = vec![];
    let (o, log) = run(&s.exec, c).await;
    assert_eq!((o.exit_code, log.trim()), (Some(0), "statement"));
    assert_eq!(s.cluster.names().len(), 4, "only the step ran");

    // A change in the worker's copy reaches the volume, and a removed file leaves it.
    std::fs::write(d.join("in/a.txt"), b"changed\n").unwrap();
    std::fs::write(d.join("in/new.txt"), b"new\n").unwrap();
    std::fs::remove_file(d.join("out/sub/c.olean")).unwrap();
    let mut c = sh(d, "cat ../in/a.txt ../in/new.txt; ls sub");
    c.rw = vec![];
    c.ro = vec![d.join("in"), d.join("out")];
    let (o, log) = run(&s.exec, c).await;
    assert_eq!(o.exit_code, Some(0), "{log}");
    assert_eq!(log, "changed\nnew\n", "the volume follows the worker");
}

#[tokio::test]
async fn standard_output_lands_at_its_path_and_nowhere_else_is_writable() {
    let Some(s) = setup(1 << 20, vec![]) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("exports")).unwrap();
    std::fs::write(d.join("exports/other.ndjson"), b"kept\n").unwrap();
    std::fs::create_dir_all(d.join("in")).unwrap();
    let cmd = Command {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo '{\"export\":1}'; (echo x > /qed-step/../x) 2>/dev/null; exit 0".into(),
        ],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        cwd: d.join("in"),
        ro: vec![d.join("in")],
        stdout_to: Some(d.join("exports/solution.ndjson")),
        timeout: Duration::from_secs(60),
        max_file_bytes: 8 << 30,
        ..Default::default()
    };
    let (o, log) = run(&s.exec, cmd).await;
    assert_eq!(o.exit_code, Some(0), "{log}");
    assert_eq!(
        std::fs::read(d.join("exports/solution.ndjson")).unwrap(),
        b"{\"export\":1}\n"
    );
    assert_eq!(
        std::fs::read(d.join("exports/other.ndjson")).unwrap(),
        b"kept\n"
    );
    let j = serde_json::to_value(
        s.cluster
            .jobs
            .lock()
            .unwrap()
            .iter()
            .find(|j| j.metadata.name.as_ref().unwrap().ends_with("-step"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        j["spec"]["template"]["metadata"]["labels"]["qed.so/step"],
        "replay"
    );
}

#[tokio::test]
async fn outputs_over_the_limit_fault_the_step_and_a_failed_step_keeps_its_exit_code() {
    let Some(s) = setup(64 << 10, vec![]) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("in")).unwrap();
    std::fs::create_dir_all(d.join("out")).unwrap();
    let (o, _) = run(&s.exec, sh(d, "head -c 200000 /dev/zero > big")).await;
    assert_eq!(o.exit_code, Some(0));
    assert!(o.copy_back_failed, "{o:?}");
    assert!(
        o.sandbox_error
            .as_deref()
            .is_some_and(|e| e.contains("a file may have at most")),
        "{o:?}"
    );
    let (o, _) = run(&s.exec, sh(d, "echo no; exit 1")).await;
    assert_eq!((o.exit_code, o.sandbox_error), (Some(1), None));
}

#[tokio::test]
async fn finishing_a_run_deletes_its_volume_and_staged_files() {
    let Some(s) = setup(1 << 20, vec![]) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("in")).unwrap();
    std::fs::create_dir_all(d.join("out")).unwrap();
    std::fs::write(d.join("in/a.txt"), b"x").unwrap();
    let (o, _) = run(&s.exec, sh(d, "cp ../in/a.txt .")).await;
    assert_eq!(o.exit_code, Some(0));
    assert!(!s.staging.0.lock().unwrap().is_empty());
    let claim = d.file_name().unwrap().to_str().unwrap().to_string();
    assert!(s.cluster.volumes.join(&claim).exists());
    s.exec.finish(d).await;
    assert!(!s.cluster.volumes.join(&claim).exists());
    assert!(s.staging.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn with_a_pull_secret_every_job_of_a_step_names_it() {
    let Some(s) = setup_with(1 << 20, vec![], |st| {
        st.pull_secret = Some("ghcr-pull".into())
    }) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("in")).unwrap();
    std::fs::create_dir_all(d.join("out")).unwrap();
    std::fs::write(d.join("in/a.txt"), b"x").unwrap();
    let (o, log) = run(&s.exec, sh(d, "cp ../in/a.txt .")).await;
    assert_eq!(o.exit_code, Some(0), "{log}");
    let jobs = s.cluster.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 3, "in, step and out");
    for j in jobs.iter() {
        let v = serde_json::to_value(j).unwrap();
        assert_eq!(
            v["spec"]["template"]["spec"]["imagePullSecrets"],
            serde_json::json!([{"name": "ghcr-pull"}]),
            "{}",
            v["metadata"]["name"]
        );
    }
}

#[test]
fn a_pull_secret_that_is_not_a_kubernetes_name_stops_the_executor() {
    let staging = Arc::new(MemoryStaging::default());
    let cluster = Arc::new(FakeCluster {
        volumes: PathBuf::from("/nonexistent"),
        staging: staging.clone(),
        jobs: Mutex::new(vec![]),
        read_only: vec![],
        runsc: None,
        step_fixture: None,
        deleted: Mutex::new(vec![]),
        simulate: None,
        after_batch: None,
        ends_128: Mutex::default(),
        kept: Mutex::default(),
        held: tokio::sync::watch::channel(vec![]).0,
        no_room_above: Mutex::default(),
        remove_takes: Mutex::default(),
    });
    let mut settings = spec::test_settings(Path::new("/var/lib/qed/work"));
    for bad in ["GHCR_pull", " ghcr-pull", "ghcr-pull-"] {
        settings.pull_secret = Some(bad.into());
        let Err(e) = KubeExecutor::with(cluster.clone(), staging.clone(), settings.clone()) else {
            panic!("{bad:?} was accepted");
        };
        let e = e.to_string();
        assert!(
            e.contains("QED_VERIFY_PULL_SECRET") && e.contains(&format!("{bad:?}")),
            "{e}"
        );
    }
    settings.pull_secret = Some("ghcr-pull".into());
    assert!(KubeExecutor::with(cluster, staging, settings).is_ok());
}

#[tokio::test]
async fn a_collect_job_can_do_only_what_its_urls_allow() {
    let staging = Arc::new(MemoryStaging::default());
    staging.put_bytes("r/x", b"secret".to_vec()).await.unwrap();
    let http = UrlHttp(staging.clone());
    let mut f = tempfile::tempfile().unwrap();
    assert!(http.get("mem://PUT/r/x", &mut f, 100).await.is_err());
    assert!(http.put("mem://GET/r/x", b"over".to_vec()).await.is_err());
    assert_eq!(staging.get_bytes("r/x", 100).await.unwrap(), b"secret");
}

/// Writes every pod the executor makes, as JSON, for stubbi/cloud's admission policy test
/// (`docs/integration.md`, "Changes for stubbi/cloud"). Runs when QED_RENDER_PODS_TO is set.
#[tokio::test]
async fn render_pods_for_the_admission_policy() {
    let Some(out) = std::env::var_os("QED_RENDER_PODS_TO").map(PathBuf::from) else {
        return;
    };
    // The verifier image is private (ADR 0007), so production pods name a pull secret.
    let Some(s) = setup_with(1 << 20, vec![], |st| {
        st.pull_secret = Some("ghcr-pull".into())
    }) else {
        return;
    };
    let d = &s.dir;
    std::fs::create_dir_all(d.join("in")).unwrap();
    std::fs::create_dir_all(d.join("out")).unwrap();
    std::fs::write(d.join("in/a.txt"), b"x").unwrap();
    let mut fetch = sh(d, "cp ../in/a.txt .");
    fetch.network = true;
    fetch.stage = Stage::Fetch;
    let mut replay = sh(d, "cat a.txt");
    replay.stage = Stage::Replay;
    replay.rw = vec![];
    replay.ro = vec![d.join("out")];
    replay.stdout_to = Some(d.join("exports/x.ndjson"));
    for c in [sh(d, "cp ../in/a.txt ."), fetch, replay] {
        run(&s.exec, c).await;
    }
    std::fs::create_dir_all(&out).unwrap();
    for j in s.cluster.jobs.lock().unwrap().iter() {
        let v = serde_json::to_value(j).unwrap();
        let pod = serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": format!("{}-x", v["metadata"]["name"].as_str().unwrap()), "namespace": "qed-verify",
                "labels": v["spec"]["template"]["metadata"]["labels"]},
            "spec": v["spec"]["template"]["spec"],
        });
        std::fs::write(
            out.join(format!("{}.json", v["metadata"]["name"].as_str().unwrap())),
            serde_json::to_vec_pretty(&pod).unwrap(),
        )
        .unwrap();
        std::fs::write(
            out.join(format!(
                "{}.job.json",
                v["metadata"]["name"].as_str().unwrap()
            )),
            serde_json::to_vec_pretty(&v).unwrap(),
        )
        .unwrap();
    }
}

/// The corpus's good pair through the whole pipeline with this executor: every step a Job on the
/// run's volume. Needs QED_TEST_ENV, like the attack corpus.
#[tokio::test]
async fn the_good_pair_passes_when_every_step_is_a_job() {
    use qed_verify::env::{Environment, Reference};
    use qed_verify::pipeline::{self, Context, NoObserver};
    use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile};
    let Some(path) = std::env::var_os("QED_TEST_ENV") else {
        assert!(
            std::env::var_os("QED_FAKE_CLUSTER_RUNSC").is_none(),
            "set QED_TEST_ENV to a core environment from the verifier image"
        );
        eprintln!("QED_TEST_ENV not set; skipped");
        return;
    };
    let path = Path::new(&path);
    let env = if std::env::var_os("QED_FAKE_CLUSTER_RUNSC").is_some() {
        Environment::load_mounted(path)
    } else {
        Environment::load(path)
    }
    .unwrap();
    let (reference, reference_sha256) = Reference::load(&env.reference).unwrap();
    let mut ro: Vec<PathBuf> = env.mounts();
    ro.push(env.exporter.clone());
    ro.push(PathBuf::from("/home"));
    let Some(s) = setup(1 << 30, ro) else { return };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../qed-verify/tests/fixtures/good");
    let read = |f: &str| std::fs::read_to_string(fixtures.join(f)).unwrap();
    let spec = PairSpec {
        source: "kube-test".into(),
        external_id: "good".into(),
        origin: None,
        challenge: vec![SourceFile {
            module: "QedStatement".into(),
            path: "Statement.lean".into(),
            text: read("Statement.lean"),
        }],
        solution: SourceFile {
            module: SUBMISSION.into(),
            path: "Proof.lean".into(),
            text: read("Proof.lean"),
        },
        target: "QED.Statement.main".into(),
        target_module: "QedStatement".into(),
        candidates: vec!["QED.solution".into()],
        style: PairStyle::Statement,
        theorem_names: vec![],
    };
    let blobs_dir = tempfile::tempdir().unwrap();
    let blobs = qed_core::blob::LocalBlobStore::new(blobs_dir.path());
    let ctx = Context {
        env: &env,
        reference: &reference,
        reference_sha256,
        executor: &s.exec,
        blobs: &blobs,
        observer: &NoObserver,
        work: s.dir.clone(),
        run_id: "kube-test".into(),
        runner: "qed".into(),
        operated_by: "qed".into(),
        keep_exports_up_to: 0,
        limits: Default::default(),
        allow_shared_module_replay: false,
        replay_memory_canary: false,
        stage_codec_canary: false,
        comparator_derive_canary: false,
        warm_placement_canary: false,
        pair_readers_prestage_canary: false,
        library_replay: None,
        analyzer: &qed_verify::pipeline::IN_PROCESS,
        modules: None,
    };
    let a = pipeline::run_pair(&ctx, &spec).await.unwrap().attestation;
    for st in &a.steps {
        eprintln!("{}: {} {}", st.name, st.verdict.as_str(), st.reason);
    }
    assert_eq!(
        a.claim.result,
        qed_core::run::RunResult::Pass,
        "{}",
        a.claim.reason
    );
    // Every step that runs a command is a Job; the trusted ones run in the worker.
    let executed: Vec<_> = a
        .steps
        .iter()
        .filter(|st| st.sandbox != "trusted")
        .collect();
    assert!(executed.iter().all(|st| st.sandbox == "job:gvisor-qed"));
    let jobs = s.cluster.names();
    let executed = executed.len();
    assert_eq!(
        jobs.iter().filter(|n| n.ends_with("-step")).count(),
        executed,
        "{jobs:?}"
    );
    eprintln!(
        "{} Jobs for {executed} executed steps of {}",
        jobs.len(),
        a.steps.len()
    );
    s.exec.finish(&s.dir).await;
}

/// The tail of a failed collect becomes a step's public reason: the query strings of the
/// pre-signed URLs in it are left out.
#[test]
fn a_reason_never_carries_a_signed_url() {
    let tail = "error: GET failed for url (https://s3.example/b/plan.json?X-Amz-Credential=KEY&X-Amz-Signature=SECRET) / \
                retry \"http://h/x?sig=SECRET\" / plain https://h/a and ?not-a-url";
    let r = without_query_strings(tail);
    assert!(!r.contains("SECRET") && !r.contains("KEY"), "{r}");
    assert!(r.contains("(https://s3.example/b/plan.json?…)"), "{r}");
    assert!(r.contains("\"http://h/x?…\""), "{r}");
    assert!(r.contains("plain https://h/a and ?not-a-url"), "{r}");
}

/// Runs nothing and lists what it is given. It refuses the run's volume, or each Job whose name
/// ends with `refuse_jobs`, for lack of room (a quota's, or no node's with `no_node`), and records
/// what it was asked to delete.
#[derive(Default)]
struct RoomCluster {
    listed: Vec<Labelled>,
    quotas: Vec<Quota>,
    pods: Vec<RunPod>,
    listings: std::sync::atomic::AtomicUsize,
    refuse_volume: bool,
    refuse_jobs: Option<&'static str>,
    no_node: bool,
    oom_first_step: bool,
    successful_step_delay: Duration,
    jobs: Mutex<Vec<String>>,
    deleted: Mutex<Vec<String>>,
}

const QUOTA_REFUSAL: &str = "the cluster refused the run's volume: persistentvolumeclaims \
    \"qed-run-1\" is forbidden: exceeded quota: qed-verify, requested: persistentvolumeclaims=1, \
    used: persistentvolumeclaims=8, limited: persistentvolumeclaims=8";

#[async_trait]
impl Cluster for RoomCluster {
    async fn create_volume(&self, _pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        if self.refuse_volume {
            return Err(crate::room::NoRoom::new(QUOTA_REFUSAL, Duration::ZERO).into());
        }
        Ok(())
    }
    async fn delete_volume(&self, name: &str) -> anyhow::Result<()> {
        self.deleted.lock().unwrap().push(name.into());
        Ok(())
    }
    async fn run_job(
        &self,
        job: &Job,
        _wait: Duration,
        _log: &Sender<Vec<u8>>,
        _fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let name = job.metadata.name.clone().unwrap();
        self.jobs.lock().unwrap().push(name.clone());
        if let Some(end) = self.refuse_jobs
            && name.ends_with(end)
        {
            let why = format!("the cluster refused {name}");
            return Err(if self.no_node {
                crate::room::NoRoom::for_no_node(why, Duration::ZERO)
            } else {
                crate::room::NoRoom::new(why, Duration::ZERO)
            }
            .into());
        }
        if name.ends_with("-step") {
            tokio::time::sleep(self.successful_step_delay).await;
        }
        Ok(ran(
            if self.oom_first_step && name.ends_with("-0001-step") {
                Outcome {
                    out_of_memory: Some(0),
                    signal: Some(9),
                    ..Default::default()
                }
            } else {
                Outcome {
                    exit_code: Some(0),
                    ..Default::default()
                }
            },
            None,
        ))
    }
    async fn delete_job(&self, name: &str) -> anyhow::Result<()> {
        self.deleted.lock().unwrap().push(name.into());
        Ok(())
    }
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        self.listings
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.listed.clone())
    }
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(self.quotas.clone())
    }
    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
        Ok(self.pods.clone())
    }
}

fn room_executor(
    cluster: RoomCluster,
) -> (
    tempfile::TempDir,
    Arc<RoomCluster>,
    Arc<MemoryStaging>,
    KubeExecutor,
    PathBuf,
) {
    room_executor_with(cluster, |_| {})
}

fn room_executor_with(
    cluster: RoomCluster,
    adjust: impl FnOnce(&mut JobSettings),
) -> (
    tempfile::TempDir,
    Arc<RoomCluster>,
    Arc<MemoryStaging>,
    KubeExecutor,
    PathBuf,
) {
    let root = tempfile::Builder::new()
        .prefix("qed-kube-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let work = root.path().join("work");
    let dir = work.join("qed-run-0f6b1d2e-6c7a-4e0c-9a51-2b3c4d5e6f70");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    std::fs::create_dir_all(dir.join("out")).unwrap();
    std::fs::write(dir.join("in/a.txt"), b"x").unwrap();
    let cluster = Arc::new(cluster);
    let staging = Arc::new(MemoryStaging::default());
    let mut settings = spec::test_settings(&work);
    adjust(&mut settings);
    let exec = KubeExecutor::with(cluster.clone(), staging.clone(), settings).unwrap();
    (root, cluster, staging, exec, dir)
}

#[tokio::test]
async fn counted_memory_canary_preserves_typed_room_refusals_at_both_tiers() {
    for refuse_volume in [true, false] {
        let (_root, cluster, _, mut exec, dir) = room_executor(RoomCluster {
            refuse_volume,
            oom_first_step: !refuse_volume,
            refuse_jobs: (!refuse_volume).then_some("-0002-step"),
            ..Default::default()
        });
        exec.settings.step_memory = "10Gi".into();
        exec.settings.run_memory = "20Gi".into();
        let mut cmd = step_in(&dir, &["in"], &[], Some(5 << 30));
        cmd.timeout = Duration::from_secs(150);
        cmd.replay_memory_canary = true;
        let (log, _rx) = tokio::sync::mpsc::channel(8);
        let e = exec.run(cmd, log).await.unwrap_err();
        assert!(crate::room::no_room(&e).is_some());
        let timing = KubernetesTimingError::timing(&e).unwrap();
        let first = timing.attempts[0].replay_memory_canary.unwrap();
        if refuse_volume {
            assert_eq!(timing.attempts.len(), 1);
            assert_eq!(first.disposition, CanaryDisposition::NoOutcome);
            assert!(cluster.jobs.lock().unwrap().is_empty());
        } else {
            assert_eq!(timing.attempts.len(), 2);
            assert_eq!(first.disposition, CanaryDisposition::RetryFull);
            assert_eq!(timing.attempts[1].memory_limit_bytes, 10 << 30);
        }
    }
}

fn in_and_out(dir: &Path) -> Command {
    Command {
        argv: vec!["/bin/true".into()],
        cwd: dir.join("out"),
        ro: vec![dir.join("in")],
        rw: vec![dir.join("out")],
        timeout: Duration::from_secs(60),
        ..Default::default()
    }
}

#[tokio::test]
async fn reader_preparation_preserves_typed_room_refusal() {
    let (_root, cluster, _, exec, dir) = room_executor(RoomCluster {
        refuse_jobs: Some("-in"),
        ..Default::default()
    });
    for path in ["exports", "scratch", "comparator"] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    std::fs::write(dir.join("scratch/kernel.json"), b"{}").unwrap();
    std::fs::write(dir.join("comparator/comparator.json"), b"{}").unwrap();
    let mut cmd = step_in(&dir, &["exports", "scratch"], &[], Some(2 << 30));
    cmd.prestage = Some(Prestage::PairExportReaders);
    let (log, _) = tokio::sync::mpsc::channel(8);
    let error = exec.run(cmd, log).await.unwrap_err();
    assert!(crate::room::no_room(&error).is_some());
    let timing = qed_verify::telemetry::KubernetesTimingError::timing(&error).unwrap();
    let [phase] = timing.attempts[0].staging.as_slice() else {
        panic!("refusal occurred in reader prep")
    };
    assert_eq!(phase.phase, StagingPhase::ReaderPrestage);
    let collector = phase.collector.as_ref().unwrap();
    assert_eq!(collector.job_exit_code, None);
    assert_eq!(collector.api_wait_elapsed_ms, None);
    let jobs = cluster.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].ends_with("-in"));
}

/// A run the cluster has no room for ends with the refusal itself, never with a step fault that
/// would count as an attempt: whether the quota refuses its volume or the Job that copies a step's
/// outputs back.
#[tokio::test]
async fn a_step_the_cluster_has_no_room_for_ends_with_the_refusal() {
    let (_root, cluster, _, exec, dir) = room_executor(RoomCluster {
        refuse_volume: true,
        ..Default::default()
    });
    let (log, _) = tokio::sync::mpsc::channel(8);
    let e = exec.run(in_and_out(&dir), log).await.unwrap_err();
    assert_eq!(
        crate::room::no_room(&e).map(|n| n.why.as_str()),
        Some(QUOTA_REFUSAL)
    );
    let timing = qed_verify::telemetry::KubernetesTimingError::timing(&e).unwrap();
    let attempt = &timing.attempts[0];
    assert!(attempt.volume_elapsed_ms.is_some());
    assert_eq!(attempt.job_elapsed_ms, None);

    assert!(
        cluster.jobs.lock().unwrap().is_empty(),
        "no Job without a volume"
    );

    let (_root, cluster, _, exec, dir) = room_executor(RoomCluster {
        refuse_jobs: Some("-out"),
        ..Default::default()
    });
    let (log, _) = tokio::sync::mpsc::channel(8);
    let e = exec.run(in_and_out(&dir), log).await.unwrap_err();
    assert!(
        crate::room::no_room(&e).is_some_and(|n| n.why.ends_with("-0001-out")),
        "{e:#}"
    );
    let timing = KubernetesTimingError::timing(&e).unwrap();
    let [input, output] = timing.attempts[0].staging.as_slice() else {
        panic!("expected the attempted input and output phases");
    };
    assert_eq!(input.phase, StagingPhase::In);
    assert_eq!(output.phase, StagingPhase::Out);
    let refused = output.collector.as_ref().unwrap();
    assert_eq!(refused.job_exit_code, None);
    assert_eq!(refused.job_timed_out, None);
    assert_eq!(refused.api_wait_elapsed_ms, None);
    assert_eq!(refused.pod_timing, None);
    let jobs = cluster.jobs.lock().unwrap();
    let kinds: Vec<&str> = jobs.iter().map(|j| j.rsplit('-').next().unwrap()).collect();
    assert_eq!(kinds, ["in", "step", "out"]);
}

#[tokio::test]
async fn a_memory_retry_refusal_retains_both_attempts_and_the_original_no_room_error() {
    let (_root, _, _, exec, dir) = room_executor(RoomCluster {
        refuse_jobs: Some("-0002-step"),
        oom_first_step: true,
        ..Default::default()
    });
    let watched = crate::room::Watched::new(&exec);
    let (log, _rx) = tokio::sync::mpsc::channel(8);
    let error = watched
        .run(step_in(&dir, &["in"], &[], Some(2 << 30)), log)
        .await
        .unwrap_err();
    let refusal = crate::room::no_room(&error).unwrap();
    assert!(refusal.why.ends_with("-0002-step"));
    assert_eq!(watched.refused().unwrap(), *refusal);
    assert_eq!(error.to_string(), refusal.why);
    let timings = qed_verify::telemetry::KubernetesTimingError::timing(&error).unwrap();
    assert_eq!(timings.attempts.len(), 2);
    assert_eq!(timings.attempts[0].job_out_of_memory, Some(true));
    assert_eq!(timings.attempts[0].memory_limit_bytes, 2 << 30);
    assert_eq!(timings.attempts[1].memory_limit_bytes, 14 << 30);
    assert_eq!(timings.attempts[1].job_out_of_memory, None);
    assert!(timings.attempts[1].job_elapsed_ms.is_some());
}

/// A retry with more than the step memory needs a node with that much free. When no node has it,
/// its refusal says how much, so that a library replay root counts it (ADR 0048); a quota's
/// refusal, and a retry within the step memory, are refused as before.
#[tokio::test]
async fn a_refused_retry_above_the_step_memory_says_how_much() {
    for (retry_memory, memory, no_node, marked) in [
        (Some(16 << 30), None, true, Some(16 << 30)),
        (Some(16 << 30), None, false, None),
        (None, Some(2 << 30), true, None),
    ] {
        let (_root, _, _, exec, dir) = room_executor_with(
            RoomCluster {
                refuse_jobs: Some("-0002-step"),
                no_node,
                oom_first_step: true,
                ..Default::default()
            },
            |s| {
                s.step_memory = "10Gi".into();
                s.run_memory = "20Gi".into();
            },
        );
        let watched = crate::room::Watched::new(&exec);
        let (log, _rx) = tokio::sync::mpsc::channel(8);
        let cmd = Command {
            retry_memory,
            ..step_in(&dir, &["in"], &[], memory)
        };
        let error = watched.run(cmd, log).await.unwrap_err();
        let refusal = watched.refused().unwrap();
        assert_eq!(refusal.retry_memory, marked, "{no_node}");
        assert_eq!(refusal.no_node, no_node);
        assert!(refusal.why.ends_with("-0002-step"), "{}", refusal.why);
        let timings = qed_verify::telemetry::KubernetesTimingError::timing(&error).unwrap();
        assert_eq!(timings.attempts.len(), 2);
    }
}

/// Successful work does not count toward the limit on time refused for room.
#[tokio::test]
async fn a_collect_refusal_does_not_count_successful_step_time() {
    let (_root, _, _, exec, dir) = room_executor(RoomCluster {
        refuse_jobs: Some("-out"),
        successful_step_delay: Duration::from_millis(200),
        ..Default::default()
    });
    let watched = crate::room::Watched::new(&exec);
    let (log, _) = tokio::sync::mpsc::channel(8);
    let e = watched.run(in_and_out(&dir), log).await.unwrap_err();
    assert!(crate::room::no_room(&e).is_some());
    assert_eq!(watched.refused().unwrap().waited, Duration::ZERO);
}

fn listed(job: bool, name: &str, run: &str) -> Labelled {
    Labelled {
        job,
        name: name.into(),
        run: run.into(),
    }
}

/// 7 Dec 2026: volumes of the runs a stopped worker left held the quota for ten minutes, until the
/// reaper's grace had passed. The reaper now removes them at once, however new, and it reads which
/// runs are running only after it has listed the volumes, so a run made in between keeps its own.
#[tokio::test]
async fn the_reaper_removes_what_ended_runs_left_at_once_and_nothing_else() {
    let (_root, cluster, staging, exec, _) = room_executor(RoomCluster {
        listed: vec![
            listed(true, "qed-dead-0001-step", "dead"),
            listed(false, "qed-run-dead", "dead"),
            listed(true, "qed-live-0001-step", "live"),
            listed(false, "qed-run-ended", "ended"),
            listed(false, "qed-run-new", "new"),
        ],
        ..Default::default()
    });
    staging.put_bytes("dead/x.plan", vec![1]).await.unwrap();
    staging.put_bytes("live/x.plan", vec![1]).await.unwrap();
    let listings = &cluster.listings;
    let reaped = exec
        .reap(|| async move {
            assert_eq!(
                listings.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the listing comes first"
            );
            Ok(["live", "new"].map(String::from).into())
        })
        .await
        .unwrap();
    assert_eq!(reaped, 3);
    assert_eq!(
        *cluster.deleted.lock().unwrap(),
        vec!["qed-dead-0001-step", "qed-run-dead", "qed-run-ended"]
    );
    let left: Vec<String> = staging.0.lock().unwrap().keys().cloned().collect();
    assert_eq!(left, vec!["live/x.plan"]);
}

/// The room for runs is measured from listings made before the running runs are read, against
/// what one run needs by the executor's own Job specs.
#[tokio::test]
async fn the_room_is_the_quota_less_what_ended_runs_left() {
    let gi: i64 = 1 << 30;
    let (_root, cluster, _, exec, _) = room_executor(RoomCluster {
        listed: vec![
            listed(false, "qed-run-a", "a"),
            listed(false, "qed-run-ended", "ended"),
            listed(true, "qed-a-0001-step", "a"),
        ],
        quotas: vec![Quota {
            hard: [
                ("persistentvolumeclaims".into(), 8),
                ("requests.memory".into(), 80 * gi),
            ]
            .into(),
            used: [
                ("persistentvolumeclaims".into(), 2),
                ("requests.memory".into(), 14 * gi),
            ]
            .into(),
        }],
        pods: vec![RunPod {
            run: "a".into(),
            counts: [("requests.memory".into(), 14 * gi)].into(),
        }],
        ..Default::default()
    });
    let listings = &cluster.listings;
    let room = exec
        .room(|| async move {
            assert_eq!(listings.load(std::sync::atomic::Ordering::SeqCst), 1);
            Ok(["a".to_string()].into())
        })
        .await
        .unwrap()
        .unwrap();
    // test_settings asks 14 GiB per step: 80 / 14 is 5 runs, fewer than the 7 claims left.
    assert_eq!(room.by_resource["persistentvolumeclaims"].runs, 7);
    assert_eq!(room.by_resource["requests.memory"].need, 14 * gi);
    assert_eq!(room.runs, 5);

    let (_root, _, _, exec, _) = room_executor(RoomCluster::default());
    let unlimited = exec.room(|| async { Ok(HashSet::new()) }).await.unwrap();
    assert_eq!(unlimited, None, "no quota, no limit");
}

/// A build as a simulated step: it writes its module and exits 0.
fn writes_its_module(vol: &Path) -> i32 {
    std::fs::create_dir_all(vol.join("out")).unwrap();
    std::fs::write(vol.join("out/out.olean"), b"compiled").unwrap();
    0
}

/// A build as a simulated step that Lean rejects: it writes a partial module and exits 1.
fn fails_to_compile(vol: &Path) -> i32 {
    writes_its_module(vol);
    1
}

/// The tests that fail the staging bucket on purpose, one at a time, so that each reads only its
/// own change of the process-wide counter.
static STAGING_COUNTER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Run da472352 on 13 Dec 2026: steps exited 0 while the object store answered 503. Wherever the
/// copy back stops (the worker's plan, the collector's upload, the worker's download), the step is
/// a fault, nothing it wrote reaches the run's directory, and the failure is counted by its cause.
/// These run no sandbox.
#[tokio::test]
async fn outputs_the_object_store_lost_make_the_step_a_fault() {
    for (method, key, cause) in [
        (Method::PUT, "-out.plan", "storage"),
        (Method::PUT, "-out/index", "storage"),
        (Method::GET, "-out/000000", "storage"),
    ] {
        let _counter = STAGING_COUNTER.lock().await;
        let setup = setup_simulated(writes_its_module);
        setup.staging.fail(method.clone(), key);
        let before = crate::metrics::staging_failures("out", cause);
        let (out, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
        assert_eq!(out.exit_code, Some(0), "{key}");
        let why = out.sandbox_error.as_deref().unwrap_or_default();
        assert!(why.contains("503"), "{method} {key}: {out:?}");
        // The step ran; only the copy back failed, and the reason says so.
        assert!(out.copy_back_failed, "{key}");
        assert!(!out.ok(), "{key}");
        assert!(out.special_files.is_empty(), "{key}");
        assert!(!setup.dir.join("out/out.olean").exists(), "{key}");
        assert!(
            crate::metrics::staging_failures("out", cause) > before,
            "{key}"
        );
        let attempt = &out.kubernetes_timing.unwrap().attempts[0];
        let last = attempt.staging.last().unwrap();
        assert_eq!(last.phase, StagingPhase::Out);
        assert!(attempt.stage_out_archive.is_none(), "{key}");
        // As in run da472352: with the plan not stored, no collect Job ran.
        assert_eq!(last.collector.is_none(), key == "-out.plan", "{key}");
    }
}

fn leaves_a_name_that_is_not_utf8(vol: &Path) -> i32 {
    use std::os::unix::ffi::OsStrExt;
    writes_its_module(vol);
    let name = std::ffi::OsStr::from_bytes(b"\xff");
    std::fs::write(vol.join("out").join(name), b"x").unwrap();
    0
}

/// `setup_simulated` allows 1 MiB a file.
fn leaves_a_file_over_the_limit(vol: &Path) -> i32 {
    writes_its_module(vol);
    std::fs::write(vol.join("out/big"), vec![0u8; 2 << 20]).unwrap();
    0
}

/// What a step leaves is the file's to decide: a name that is not UTF-8 or a file over the limit
/// faults the step, and is counted as `outputs`, never as `storage` or `collector`, so that the
/// alert on the staging bucket does not fire for a hostile proof.
#[tokio::test]
async fn outputs_the_collector_refuses_are_counted_as_the_steps() {
    for step in [
        leaves_a_name_that_is_not_utf8 as fn(&Path) -> i32,
        leaves_a_file_over_the_limit,
    ] {
        let _counter = STAGING_COUNTER.lock().await;
        let setup = setup_simulated(step);
        let count = || {
            ["outputs", "storage", "collector"].map(|c| crate::metrics::staging_failures("out", c))
        };
        let before = count();
        let (out, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
        assert_eq!(out.exit_code, Some(0));
        assert!(
            out.sandbox_error.is_some() && out.copy_back_failed,
            "{out:?}"
        );
        assert!(!setup.dir.join("out/out.olean").exists());
        let after = count();
        assert_eq!(after[0], before[0] + 1, "outputs: {out:?}");
        assert_eq!(after[1..], before[1..], "storage and collector: {out:?}");
    }
}

/// A step that exited non-zero is judged by its exit code, and its outputs are not read: a copy
/// back the object store lost does not fault it and is not counted.
#[tokio::test]
async fn outputs_lost_after_a_failed_step_are_not_counted() {
    let _counter = STAGING_COUNTER.lock().await;
    let setup = setup_simulated(fails_to_compile);
    setup.staging.fail(Method::PUT, "-out.plan");
    let before = crate::metrics::staging_failures("out", "storage");
    let (out, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert_eq!(out.exit_code, Some(1));
    assert!(out.sandbox_error.is_none(), "{out:?}");
    assert!(!setup.dir.join("out/out.olean").exists());
    assert_eq!(crate::metrics::staging_failures("out", "storage"), before);
    let attempt = &out.kubernetes_timing.unwrap().attempts[0];
    assert_eq!(
        attempt.staging.last().map(|p| p.phase),
        Some(StagingPhase::Out)
    );
}

/// The copy back works: the module reaches the run's directory and nothing is counted.
#[tokio::test]
async fn outputs_collected_reach_the_run_directory() {
    // Other tests count `other` failures at any time; only the tests holding this lock fail the
    // bucket or the collector.
    let _counter = STAGING_COUNTER.lock().await;
    let setup = setup_simulated(writes_its_module);
    let count =
        || ["storage", "collector"].map(|cause| crate::metrics::staging_failures("out", cause));
    let before = count();
    let (out, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    assert_eq!(
        std::fs::read(setup.dir.join("out/out.olean")).unwrap(),
        b"compiled"
    );
    assert!(out.special_files.is_empty());
    assert!(
        out.kubernetes_timing.unwrap().attempts[0]
            .stage_out_archive
            .is_some()
    );
    assert_eq!(count(), before);
}

fn leaves_a_fifo_for_its_module(vol: &Path) -> i32 {
    std::fs::create_dir_all(vol.join("out")).unwrap();
    let fifo = std::ffi::CString::new(vol.join("out/out.olean").to_str().unwrap()).unwrap();
    // SAFETY: `fifo` is a NUL-terminated path that lives until the call returns.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    0
}

/// A FIFO the step leaves is listed and never made in the run's directory. The outcome names it, so
/// that the pipeline rejects it as the file's doing and does not take it for a lost module.
#[tokio::test]
async fn a_fifo_the_step_leaves_is_named_and_never_made() {
    let setup = setup_simulated(leaves_a_fifo_for_its_module);
    let (out, _) = run(&setup.exec, sh(&setup.dir, "true")).await;
    assert!(out.ok(), "{out:?}");
    let module = setup.dir.join("out/out.olean");
    assert_eq!(out.special_files, std::slice::from_ref(&module));
    assert!(module.symlink_metadata().is_err());
}

fn ends_without_writing(_: &Path) -> i32 {
    0
}

/// A step with a slot plan runs in a ready slot under its run's claim, with no Job. When the slot
/// fails, the step runs as a Job and its outcome says why the slot did not serve it.
#[tokio::test]
async fn a_slot_serves_a_step_and_a_slot_fault_runs_it_as_a_job() {
    use crate::slots::tests as fake;
    use std::sync::atomic::Ordering;
    for corrupt in [false, true] {
        let setup = setup_simulated(ends_without_writing);
        let slots_cluster = Arc::new(fake::FakeSlots::default());
        slots_cluster.corrupt.store(corrupt, Ordering::SeqCst);
        let leases = Arc::new(fake::MemoryLeases::default());
        leases.hold(&fake::claim());
        let slots = fake::slots(slots_cluster.clone(), leases);
        let exec = setup.exec.with_slots(slots.clone());
        let _claim = exec.slot_claim(&setup.dir, fake::claim());
        let plan = fake::plan("cat {input:a}; echo checked >&2");
        fake::warm(&slots, &plan).await;
        let mut cmd = sh(&setup.dir, "true");
        cmd.rw.clear();
        cmd.cwd = setup.dir.join("in");
        cmd.slot = Some(plan);
        let (out, log) = run(&exec, cmd).await;
        let jobs = setup.cluster.jobs.lock().unwrap().len();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        if corrupt {
            assert!(out.slot.is_none());
            assert!(out.slot_fault.is_some(), "{out:?}");
            assert!(jobs > 0, "the step ran as a Job");
        } else {
            let placement = out.slot.as_ref().unwrap();
            assert!(placement.pod.starts_with("qed-slot-"));
            assert!(out.slot_fault.is_none());
            assert!(log.contains("checked"), "{log}");
            assert_eq!(jobs, 0, "no Job for a step a slot served");
        }
    }
}

/// Without a claim registered for the run, or with slots off, a step with a slot plan runs as a
/// Job and no slot is leased.
#[tokio::test]
async fn a_step_without_a_claim_runs_as_a_job() {
    use crate::slots::tests as fake;
    let setup = setup_simulated(ends_without_writing);
    let slots_cluster = Arc::new(fake::FakeSlots::default());
    let leases = Arc::new(fake::MemoryLeases::default());
    leases.hold(&fake::claim());
    let slots = fake::slots(slots_cluster.clone(), leases);
    let exec = setup.exec.with_slots(slots.clone());
    let plan = fake::plan("true");
    fake::warm(&slots, &plan).await;
    let mut cmd = sh(&setup.dir, "true");
    cmd.rw.clear();
    cmd.cwd = setup.dir.join("in");
    cmd.slot = Some(plan);
    let (out, _) = run(&exec, cmd).await;
    assert!(out.slot.is_none() && out.slot_fault.is_none(), "{out:?}");
    assert!(
        !setup.cluster.jobs.lock().unwrap().is_empty(),
        "the step ran as a Job"
    );
    assert_eq!(slots.ready_count(), 1, "the ready slot is untouched");
}
