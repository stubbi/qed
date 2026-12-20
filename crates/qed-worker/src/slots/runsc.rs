//! Slots under gVisor: the pod the allocator makes runs as an OCI bundle under the pinned `runsc`,
//! with `qed-verify` of this tree, and the allocator leases, feeds and reads it as it would a pod.
//! CI runs this (`.github/workflows/ci.yaml`, "Serve steps in slots under runsc") and writes what
//! it measured to the job's summary.
//!
//! The bundle's root is the host's, read-only, with `/usr/local/bin/qed-verify` installed there.
//! The kubelet, the API server's attach and the watch are outside this test: the slot's standard
//! streams are the sandbox's own pipes, and its exit comes from `runsc`.
//!
//! Set `QED_SLOT_RUNSC` to `runsc`'s path to run it, as root. Without it the test is skipped.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use k8s_openapi::api::core::v1::Pod;
use qed_verify::slot::{Plan, PlanInput, PlanSource, RoleKind};
use serde_json::{Value, json};

use super::tests::{MemoryLeases, claim, pod_settings, settings};
use super::*;
use crate::kube::Quota;

/// A slot pod's sandbox.
struct Sandbox {
    child: Option<tokio::process::Child>,
    /// The slot's standard error, past its "ready" line.
    stderr: Option<tokio::io::BufReader<tokio::process::ChildStderr>>,
    started: Instant,
    _bundle: tempfile::TempDir,
}

struct RunscSlots {
    runsc: PathBuf,
    state: tempfile::TempDir,
    pods: Mutex<HashMap<String, Sandbox>>,
    /// Milliseconds from each pod's create to its slot's "ready" line: the sandbox's boot and
    /// the role's trusted state.
    ready_ms: Mutex<Vec<u64>>,
}

/// The OCI bundle of a slot pod: its command, user and security as the pod says, on the host's
/// root, read-only, with no network.
fn bundle(pod: &Pod) -> Value {
    let v = serde_json::to_value(pod).unwrap();
    let spec = &v["spec"];
    let c = &spec["containers"][0];
    assert_eq!(c["stdin"], true);
    assert_eq!(c["stdinOnce"], true);
    assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
    assert_eq!(c["securityContext"]["capabilities"]["drop"], json!(["ALL"]));
    let user = &spec["securityContext"];
    json!({
        "ociVersion": "1.1.0",
        "process": {
            "user": {"uid": user["runAsUser"], "gid": user["runAsGroup"]},
            "args": c["command"],
            "env": ["PATH=/usr/local/bin:/usr/bin:/bin"],
            "cwd": "/",
            "capabilities": {"bounding": [], "effective": [], "inheritable": [], "permitted": [], "ambient": []},
            "noNewPrivileges": true,
        },
        "root": {"path": "/", "readonly": true},
        "hostname": "qed-slot",
        "mounts": [
            {"destination": "/proc", "type": "proc", "source": "proc"},
            {"destination": "/dev", "type": "tmpfs", "source": "tmpfs"},
            {"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["ro"]},
            {"destination": "/tmp", "type": "tmpfs", "source": "tmpfs", "options": ["mode=1777"]},
        ],
        "linux": {"namespaces": [{"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"}, {"type": "network"}]},
    })
}

#[async_trait]
impl SlotCluster for RunscSlots {
    async fn create(&self, pod: &Pod) -> anyhow::Result<()> {
        let created = Instant::now();
        let name = pod.metadata.name.clone().unwrap();
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("config.json"),
            serde_json::to_vec(&bundle(pod))?,
        )?;
        let child = tokio::process::Command::new(&self.runsc)
            .arg("--root")
            .arg(self.state.path())
            .args(["--ignore-cgroups", "--network=none", "run", "--bundle"])
            .arg(dir.path())
            .arg(&name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        self.pods.lock().unwrap().insert(
            name,
            Sandbox {
                child: Some(child),
                stderr: None,
                started: created,
                _bundle: dir,
            },
        );
        Ok(())
    }

    /// Ready once the slot logs that it is: what the worker's watch of a pod's container stands
    /// for here.
    async fn running(&self, name: &str, within: Duration) -> anyhow::Result<()> {
        use tokio::io::AsyncBufReadExt;
        let (stderr, started) = {
            let mut pods = self.pods.lock().unwrap();
            let s = pods
                .get_mut(name)
                .ok_or_else(|| anyhow::anyhow!("no sandbox {name}"))?;
            let stderr = s.child.as_mut().and_then(|c| c.stderr.take());
            (stderr, s.started)
        };
        let mut stderr = tokio::io::BufReader::new(
            stderr.ok_or_else(|| anyhow::anyhow!("sandbox {name} has no standard error"))?,
        );
        let mut seen = String::new();
        tokio::time::timeout(within, async {
            loop {
                let mut line = String::new();
                if stderr.read_line(&mut line).await? == 0 {
                    anyhow::bail!("sandbox {name} ended before it was ready: {seen}");
                }
                if line.contains("qed-slot: ready") {
                    return Ok(());
                }
                seen.push_str(&line);
            }
        })
        .await??;
        self.ready_ms
            .lock()
            .unwrap()
            .push(started.elapsed().as_millis() as u64);
        if let Some(s) = self.pods.lock().unwrap().get_mut(name) {
            s.stderr = Some(stderr);
        }
        Ok(())
    }

    async fn attach(&self, name: &str) -> anyhow::Result<Attached> {
        let mut pods = self.pods.lock().unwrap();
        let sandbox = pods
            .get_mut(name)
            .ok_or_else(|| anyhow::anyhow!("no sandbox {name}"))?;
        let stderr = sandbox.stderr.take();
        let child = sandbox
            .child
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("sandbox {name} ended"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), stderr)
        else {
            anyhow::bail!("sandbox {name} was attached before, or never ready");
        };
        Ok(Attached {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            hold: Box::new(()),
        })
    }

    async fn ended(&self, name: &str, within: Duration) -> anyhow::Result<Exit> {
        let mut child = self
            .pods
            .lock()
            .unwrap()
            .get_mut(name)
            .and_then(|s| s.child.take())
            .ok_or_else(|| anyhow::anyhow!("no sandbox {name}"))?;
        let status = tokio::time::timeout(within, child.wait()).await??;
        use std::os::unix::process::ExitStatusExt;
        Ok(Exit {
            code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            signal: None,
            reason: None,
        })
    }

    async fn delete(&self, name: &str, _version: Option<&str>) -> anyhow::Result<()> {
        let sandbox = self.pods.lock().unwrap().remove(name);
        if let Some(mut s) = sandbox
            && let Some(mut child) = s.child.take()
        {
            let _ = child.kill().await;
        }
        let _ = tokio::process::Command::new(&self.runsc)
            .arg("--root")
            .arg(self.state.path())
            .args(["delete", "--force", name])
            .output()
            .await;
        Ok(())
    }

    async fn list(&self) -> anyhow::Result<Vec<SlotPod>> {
        Ok(self
            .pods
            .lock()
            .unwrap()
            .iter()
            .map(|(name, s)| SlotPod {
                name: name.clone(),
                version: "1".into(),
                owner: None,
                phase: "Running".into(),
                age_secs: s.started.elapsed().as_secs(),
                active_secs: Some(s.started.elapsed().as_secs()),
                deadline_secs: super::MAX_DEADLINE_SECS,
            })
            .collect())
    }

    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(vec![])
    }
}

fn percentile(mut v: Vec<u64>, p: usize) -> u64 {
    v.sort_unstable();
    v.get((v.len().saturating_sub(1)) * p / 100)
        .copied()
        .unwrap_or(0)
}

/// Serve `plan` `n` times, each in a new slot, and print what each took.
async fn round_trips(slots: &Arc<Slots>, plan: &Plan, n: usize, expect: &[u8]) -> Vec<Served> {
    let mut served = Vec::new();
    for _ in 0..n {
        let warmed = Instant::now();
        super::tests::warm(slots, plan).await;
        let ready_ms = warmed.elapsed().as_millis();
        let started = Instant::now();
        let s = slots
            .run(
                &SlotClaim {
                    claim: claim(),
                    fence: None,
                },
                plan,
            )
            .await
            .unwrap_or_else(|e| panic!("the slot did not serve: {e:?}"));
        let step_ms = started.elapsed().as_millis();
        assert_eq!(s.exit_code, Some(0), "{}", String::from_utf8_lossy(&s.log));
        let seen = if plan.role == RoleKind::Test {
            s.outputs[0].1.clone()
        } else {
            s.log.clone()
        };
        assert!(
            seen.windows(expect.len()).any(|w| w == expect),
            "{}",
            String::from_utf8_lossy(&seen)
        );
        println!(
            "slot {} round trip: create to ready {ready_ms} ms (boot and trusted state), lease to result {step_ms} ms, \
             attach round trip {} ms, exit to watch {} ms, command {} ms wall {} ms CPU",
            plan.role.as_str(),
            s.placement.attach_ms,
            s.placement.exit_to_watch_ms,
            s.wall_ms,
            s.cpu_ms,
        );
        served.push(s);
    }
    served
}

#[tokio::test]
async fn slots_serve_steps_under_runsc() {
    let Some(runsc) = std::env::var_os("QED_SLOT_RUNSC") else {
        eprintln!("QED_SLOT_RUNSC is not set; skipped");
        return;
    };
    let cluster = Arc::new(RunscSlots {
        runsc: runsc.into(),
        state: tempfile::tempdir().unwrap(),
        pods: Mutex::default(),
        ready_ms: Mutex::default(),
    });
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = super::tests::roomy(Slots::new(
        settings(),
        pod_settings(),
        cluster.clone(),
        leases,
        4,
    ));
    let test = Plan {
        role: RoleKind::Test,
        environment: "env".into(),
        step: "test:cat".into(),
        kernel: String::new(),
        argv: vec!["/bin/sh".into(), "-c".into(), "cat {input:a}".into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        inputs: vec![PlanInput {
            name: "a".into(),
            source: PlanSource::Bytes(b"checked under gVisor\n".to_vec()),
            template: false,
        }],
    };
    let mut all = round_trips(&slots, &test, 5, b"checked under gVisor").await;
    // The kernel role, with /bin/cat standing in for a kernel's binary: the role hashes it before
    // its lease and admits only requests for it.
    let kernel = Plan {
        role: RoleKind::Kernel,
        step: "kernel:stand-in".into(),
        kernel: "stand-in".into(),
        argv: vec!["/bin/cat".into(), "{input:export}".into()],
        inputs: vec![PlanInput {
            name: "export".into(),
            source: PlanSource::Bytes(b"an export\n".to_vec()),
            template: false,
        }],
        ..test.clone()
    };
    all.extend(round_trips(&slots, &kernel, 3, b"an export").await);
    let attach: Vec<u64> = all.iter().map(|s| s.placement.attach_ms).collect();
    let watch: Vec<u64> = all.iter().map(|s| s.placement.exit_to_watch_ms).collect();
    let ready = cluster.ready_ms.lock().unwrap().clone();
    println!(
        "slot summary: {} steps, create to ready p50 {} ms max {} ms, attach round trip p50 {} ms \
         max {} ms, exit to watch p50 {} ms max {} ms",
        all.len(),
        percentile(ready.clone(), 50),
        percentile(ready, 100),
        percentile(attach.clone(), 50),
        percentile(attach, 100),
        percentile(watch.clone(), 50),
        percentile(watch, 100),
    );
}
