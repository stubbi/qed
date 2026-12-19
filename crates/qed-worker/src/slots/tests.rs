//! The allocator against a cluster whose slots run in this process (`qed_verify::slot::
//! serve_streams`, the code a slot pod runs) and leases kept in memory by the rules of
//! `slot_leases::holds`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::Pod;
use qed_core::db::slot_leases::{Claim, Lease, Row, State, holds};
use qed_verify::slot::{KernelMode, Plan, PlanInput, PlanSource, RoleKind};
use uuid::Uuid;

use super::*;
use crate::kube::Quota;

/// A slot pod of the fake cluster: the arguments its command gives `qed-verify slot`.
struct FakePod {
    args: qed_verify::slot::Args,
    exit: Option<tokio::sync::oneshot::Receiver<i32>>,
}

/// Slot pods whose slot runs in a thread of this process when attached.
#[derive(Default)]
pub(crate) struct FakeSlots {
    pods: Mutex<BTreeMap<String, FakePod>>,
    made: Mutex<Vec<Pod>>,
    attaches: Mutex<HashMap<String, usize>>,
    deleted: Mutex<Vec<String>>,
    /// Flip a byte of every answer.
    pub corrupt: AtomicBool,
    /// Report another exit code than the slot's.
    pub wrong_exit: AtomicBool,
    /// Refuse every attach.
    pub no_attach: AtomicBool,
    /// Never schedule a pod: it stays Pending.
    pub unscheduled: AtomicBool,
    /// Never open an attach once it is asked for.
    pub attach_hangs: AtomicBool,
    /// Slot pods another worker process left, listed with the fake's own.
    pub left: Mutex<Vec<SlotPod>>,
}

impl FakeSlots {
    fn attaches(&self, pod: &str) -> usize {
        self.attaches.lock().unwrap().get(pod).copied().unwrap_or(0)
    }

    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().unwrap().clone()
    }

    fn made(&self) -> Vec<Pod> {
        self.made.lock().unwrap().clone()
    }
}

fn args_of(pod: &Pod) -> qed_verify::slot::Args {
    let command = pod.spec.as_ref().unwrap().containers[0]
        .command
        .clone()
        .unwrap();
    let after = |flag: &str| {
        command
            .iter()
            .position(|a| a == flag)
            .map(|i| command[i + 1].clone())
    };
    qed_verify::slot::Args {
        role: after("--role").unwrap(),
        kernel: after("--kernel"),
        binary: after("--binary").map(Into::into),
        mode: KernelMode::OneShot,
    }
}

fn tokio_side(s: std::os::unix::net::UnixStream) -> tokio::net::UnixStream {
    s.set_nonblocking(true).unwrap();
    tokio::net::UnixStream::from_std(s).unwrap()
}

#[async_trait]
impl SlotCluster for FakeSlots {
    async fn create(&self, pod: &Pod) -> anyhow::Result<()> {
        let name = pod.metadata.name.clone().unwrap();
        let mut pods = self.pods.lock().unwrap();
        anyhow::ensure!(!pods.contains_key(&name), "pod {name} exists");
        pods.insert(
            name,
            FakePod {
                args: args_of(pod),
                exit: None,
            },
        );
        self.made.lock().unwrap().push(pod.clone());
        Ok(())
    }

    async fn running(&self, name: &str, within: Duration) -> anyhow::Result<()> {
        if self.unscheduled.load(Ordering::SeqCst) {
            tokio::time::sleep(within).await;
            anyhow::bail!("pod {name} is still Pending after {} s", within.as_secs());
        }
        Ok(())
    }

    async fn attach(&self, name: &str) -> anyhow::Result<Attached> {
        anyhow::ensure!(!self.no_attach.load(Ordering::SeqCst), "attach refused");
        *self
            .attaches
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default() += 1;
        if self.attach_hangs.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let args = {
            let mut pods = self.pods.lock().unwrap();
            let pod = pods
                .get_mut(name)
                .ok_or_else(|| anyhow::anyhow!("no pod {name}"))?;
            anyhow::ensure!(
                pod.exit.is_none(),
                "stdinOnce: pod {name} was attached before"
            );
            let (tx, rx) = tokio::sync::oneshot::channel();
            pod.exit = Some(rx);
            (pod.args.clone(), tx)
        };
        let (args, exit) = args;
        let (stdin_w, stdin_r) = std::os::unix::net::UnixStream::pair()?;
        let (stdout_r, mut stdout_w) = std::os::unix::net::UnixStream::pair()?;
        let (stderr_r, mut stderr_w) = std::os::unix::net::UnixStream::pair()?;
        let corrupt = self.corrupt.load(Ordering::SeqCst);
        std::thread::spawn(move || {
            let mut answer = Vec::new();
            let code = qed_verify::slot::serve_streams(&args, stdin_r, &mut answer, &mut stderr_w);
            if corrupt && answer.len() > 20 {
                answer[20] ^= 1;
            }
            let _ = std::io::Write::write_all(&mut stdout_w, &answer);
            drop(stdout_w);
            drop(stderr_w);
            let _ = exit.send(code);
        });
        Ok(Attached {
            stdin: Box::new(tokio_side(stdin_w)),
            stdout: Box::new(tokio_side(stdout_r)),
            stderr: Box::new(tokio_side(stderr_r)),
            hold: Box::new(()),
        })
    }

    async fn ended(&self, name: &str, within: Duration) -> anyhow::Result<Exit> {
        let rx = self
            .pods
            .lock()
            .unwrap()
            .get_mut(name)
            .and_then(|p| p.exit.take())
            .ok_or_else(|| anyhow::anyhow!("pod {name} never ran"))?;
        let code = tokio::time::timeout(within, rx).await??;
        let code = if self.wrong_exit.load(Ordering::SeqCst) {
            code + 1
        } else {
            code
        };
        Ok(Exit {
            code,
            signal: None,
            reason: Some(if code == 0 { "Completed" } else { "Error" }.into()),
        })
    }

    async fn delete(&self, name: &str) -> anyhow::Result<()> {
        self.pods.lock().unwrap().remove(name);
        self.left.lock().unwrap().retain(|p| p.name != name);
        self.deleted.lock().unwrap().push(name.to_string());
        Ok(())
    }

    async fn list(&self) -> anyhow::Result<Vec<SlotPod>> {
        Ok(self
            .made()
            .iter()
            .filter(|p| {
                self.pods
                    .lock()
                    .unwrap()
                    .contains_key(p.metadata.name.as_ref().unwrap())
            })
            .map(|p| SlotPod {
                name: p.metadata.name.clone().unwrap(),
                owner: p
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get(OWNER_LABEL).cloned()),
                phase: "Running".into(),
                age_secs: 1,
            })
            .chain(self.left.lock().unwrap().iter().cloned())
            .collect())
    }

    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        Ok(vec![])
    }
}

/// A job's holder and claim.
type Holder = (String, Option<DateTime<Utc>>);

/// Leases in memory, by the rules of `slot_leases`: a lease only while the claim holds the job, a
/// pod's name once, generations that grow.
#[derive(Default)]
pub(crate) struct MemoryLeases {
    /// Each job's holder and claim, as `jobs` has them.
    jobs: Mutex<HashMap<Uuid, Holder>>,
    rows: Mutex<Vec<(Row, String)>>,
    next: AtomicI64,
}

impl MemoryLeases {
    pub(crate) fn hold(&self, claim: &Claim) {
        self.jobs
            .lock()
            .unwrap()
            .insert(claim.job, (claim.worker.clone(), claim.locked_at));
    }

    fn held(&self, claim: &Claim) -> bool {
        self.jobs.lock().unwrap().get(&claim.job) == Some(&(claim.worker.clone(), claim.locked_at))
    }

    pub(crate) fn state(&self, lease: &Lease) -> Option<State> {
        self.rows
            .lock()
            .unwrap()
            .iter()
            .find(|(r, _)| r.id == lease.id)
            .map(|(r, _)| r.state)
    }

    /// What `slot_leases::record` does in the transaction that holds the job.
    pub(crate) fn record(&self, claim: &Claim, leases: &[Lease]) -> Result<(), String> {
        if !self.held(claim) {
            return Err("the claim lost the job".into());
        }
        let mut rows = self.rows.lock().unwrap();
        for lease in leases {
            let row = rows
                .iter()
                .find(|(r, _)| r.id == lease.id)
                .ok_or("no such lease")?;
            holds(&row.0, lease, claim, State::Ended)?;
        }
        for (row, _) in rows.iter_mut() {
            if leases.iter().any(|l| l.id == row.id) {
                row.state = State::Recorded;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Leases for MemoryLeases {
    async fn lease(
        &self,
        claim: &Claim,
        pod: &str,
        _: &str,
        _: &str,
    ) -> anyhow::Result<Option<Lease>> {
        if !self.held(claim) {
            return Ok(None);
        }
        let mut rows = self.rows.lock().unwrap();
        anyhow::ensure!(
            !rows.iter().any(|(_, p)| p == pod),
            "duplicate key value violates unique constraint on pod"
        );
        let lease = Lease {
            id: Uuid::new_v4(),
            generation: self.next.fetch_add(1, Ordering::SeqCst) + 1,
        };
        rows.push((
            Row {
                id: lease.id,
                generation: lease.generation,
                job: claim.job,
                claim: claim.locked_at,
                worker: claim.worker.clone(),
                run: claim.run,
                state: State::Leased,
            },
            pod.to_string(),
        ));
        Ok(Some(lease))
    }

    async fn end(&self, claim: &Claim, lease: &Lease) -> anyhow::Result<bool> {
        if !self.held(claim) {
            return Ok(false);
        }
        let mut rows = self.rows.lock().unwrap();
        let Some((row, _)) = rows.iter_mut().find(|(r, _)| r.id == lease.id) else {
            return Ok(false);
        };
        if holds(row, lease, claim, State::Leased).is_err() {
            return Ok(false);
        }
        row.state = State::Ended;
        Ok(true)
    }

    async fn void(&self, lease: &Lease) -> anyhow::Result<()> {
        for (row, _) in self.rows.lock().unwrap().iter_mut() {
            if row.id == lease.id
                && row.generation == lease.generation
                && matches!(row.state, State::Leased | State::Ended)
            {
                row.state = State::Void;
            }
        }
        Ok(())
    }
}

pub(crate) fn settings() -> Settings {
    Settings {
        environments: ["env".to_string()].into(),
        share: 100,
        ..Settings::default()
    }
}

pub(crate) fn pod_settings() -> PodSettings {
    PodSettings {
        namespace: "qed-verify".into(),
        image: "ghcr.io/stubbi/qed-verify@sha256:0".into(),
        environment_images: BTreeMap::new(),
        runtime_class: "gvisor-qed".into(),
        pool: ("qed.so/pool".into(), "lean".into()),
        priority_class: Some("qed-verify".into()),
        pull_secret: None,
    }
}

pub(crate) fn claim() -> Claim {
    Claim {
        job: Uuid::from_u128(11),
        worker: "worker-test".into(),
        locked_at: Some(DateTime::from_timestamp(1_800_000_000, 0).unwrap()),
        run: Uuid::from_u128(12),
    }
}

pub(crate) fn plan(script: &str) -> Plan {
    Plan {
        role: RoleKind::Test,
        environment: "env".into(),
        step: "test:echo".into(),
        kernel: String::new(),
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        inputs: vec![PlanInput {
            name: "a".into(),
            source: PlanSource::Bytes(b"hello from the worker\n".to_vec()),
            template: false,
        }],
    }
}

pub(crate) fn slots(cluster: Arc<FakeSlots>, leases: Arc<MemoryLeases>) -> Arc<Slots> {
    Arc::new(Slots::new(
        settings(),
        pod_settings(),
        cluster,
        leases,
        BTreeMap::new(),
    ))
}

/// Wait until `plan`'s pool has a ready slot: when it has none, ask for one once, so that the pool
/// is in use, and refill.
pub(crate) async fn warm(slots: &Arc<Slots>, plan: &Plan) {
    let spec = slots.pool_of(plan);
    if slots.ready_in(&spec) == 0 {
        assert!(slots.take(&spec).is_none());
        slots.refill_once().await.unwrap();
    }
    for _ in 0..1000 {
        if slots.ready_in(&spec) > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no slot became ready");
}

fn slot_claim() -> SlotClaim {
    SlotClaim {
        claim: claim(),
        fence: None,
    }
}

#[tokio::test]
async fn a_slot_serves_one_step_and_is_never_used_again() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("cat {input:a}; echo to-the-log >&2");
    warm(&slots, &p).await;
    let served = slots.run(&slot_claim(), &p).await.unwrap();
    assert_eq!(served.exit_code, Some(0));
    assert_eq!(
        served.outputs,
        vec![("stdout".to_string(), b"hello from the worker\n".to_vec())]
    );
    assert!(String::from_utf8_lossy(&served.log).contains("to-the-log"));
    let first = served.placement.pod.clone();
    assert_eq!(served.placement.sandbox, "slot:gvisor-qed");
    assert_eq!(cluster.attaches(&first), 1);
    let lease = Lease {
        id: served.placement.lease,
        generation: served.placement.generation,
    };
    assert_eq!(leases.state(&lease), Some(State::Ended));
    leases.record(&claim(), &[lease]).unwrap();
    // The slot goes once used, and the next step gets another.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(cluster.deleted().contains(&first));
    warm(&slots, &p).await;
    let again = slots.run(&slot_claim(), &p).await.unwrap();
    assert_ne!(again.placement.pod, first);
    assert!(again.placement.generation > served.placement.generation);
    assert_eq!(cluster.attaches(&first), 1, "never attached again");
}

#[tokio::test]
async fn a_pod_name_is_leased_once() {
    let leases = MemoryLeases::default();
    leases.hold(&claim());
    let a = leases
        .lease(&claim(), "qed-slot-a", "p", "s")
        .await
        .unwrap();
    assert!(a.is_some());
    assert!(
        leases
            .lease(&claim(), "qed-slot-a", "p", "s")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_damaged_answer_is_a_fault_and_the_slot_goes() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.corrupt.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("cat {input:a}");
    warm(&slots, &p).await;
    let Err(Unserved::Fault(why)) = slots.run(&slot_claim(), &p).await else {
        panic!("a damaged answer was taken");
    };
    assert!(why.contains("refused"), "{why}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(cluster.deleted().len(), 1);
    let rows = leases.rows.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.state, State::Void);
}

#[tokio::test]
async fn an_exit_the_answer_disagrees_with_is_a_fault() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.wrong_exit.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("exit 0");
    warm(&slots, &p).await;
    let Err(Unserved::Fault(why)) = slots.run(&slot_claim(), &p).await else {
        panic!("an exit code the answer disagrees with was taken");
    };
    assert!(why.contains("exited with 1"), "{why}");
}

#[tokio::test]
async fn a_failed_attach_voids_the_lease() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.no_attach.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("true");
    warm(&slots, &p).await;
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::Fault(_))
    ));
    assert_eq!(leases.rows.lock().unwrap()[0].0.state, State::Void);
}

#[tokio::test]
async fn a_lost_claim_leases_nothing_and_the_slot_goes() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    // The job was claimed again since.
    leases.hold(&Claim {
        locked_at: Some(DateTime::from_timestamp(1_900_000_000, 0).unwrap()),
        ..claim()
    });
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("true");
    warm(&slots, &p).await;
    let ready = cluster.made()[0].metadata.name.clone().unwrap();
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::Fault(_))
    ));
    assert!(leases.rows.lock().unwrap().is_empty());
    assert_eq!(cluster.attaches(&ready), 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(cluster.deleted().contains(&ready));
}

#[tokio::test]
async fn a_revoked_fence_takes_no_slot() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("true");
    warm(&slots, &p).await;
    let fence = crate::kube::Fence::new(600);
    fence.revoke();
    let claim = SlotClaim {
        claim: claim(),
        fence: Some(fence),
    };
    assert_eq!(
        slots.run(&claim, &p).await,
        Err(Unserved::NotTried("fence"))
    );
    assert_eq!(slots.ready_count(), 1, "the slot stays ready, untouched");
}

#[tokio::test]
async fn a_stale_lease_cannot_be_recorded() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("true");
    warm(&slots, &p).await;
    let served = slots.run(&slot_claim(), &p).await.unwrap();
    let lease = Lease {
        id: served.placement.lease,
        generation: served.placement.generation,
    };
    // Another generation, or the job claimed again: the run is not recorded.
    let stale = Lease {
        generation: lease.generation + 1,
        ..lease
    };
    assert!(leases.record(&claim(), &[stale]).is_err());
    let later = Claim {
        locked_at: Some(DateTime::from_timestamp(1_900_000_000, 0).unwrap()),
        ..claim()
    };
    leases.hold(&later);
    assert!(leases.record(&later, &[lease]).is_err());
    assert!(leases.record(&claim(), &[lease]).is_err());
}

#[tokio::test]
async fn nothing_is_tried_without_a_ready_slot_or_outside_the_settings() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("true");
    assert_eq!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::NotTried("none ready"))
    );
    let mut other = p.clone();
    other.environment = "other".into();
    assert_eq!(
        slots.run(&slot_claim(), &other).await,
        Err(Unserved::NotTried("environment"))
    );
    let mut big = p.clone();
    big.inputs[0].source = PlanSource::Bytes(vec![0u8; (2 << 20) as usize]);
    assert_eq!(
        slots.run(&slot_claim(), &big).await,
        Err(Unserved::NotTried("size"))
    );
    assert!(
        cluster
            .made()
            .iter()
            .all(|p| cluster.attaches(p.metadata.name.as_ref().unwrap()) == 0)
    );
}

#[test]
fn settings_are_off_by_default_and_checked() {
    let none = |_: &str| None;
    let s = Settings::from_vars(&none).unwrap();
    assert_eq!(s, Settings::default());
    assert!(!s.on());
    assert!(!s.chosen("v4.36.0-core", "run"));
    let vars = |share: &'static str| {
        move |k: &str| match k {
            "QED_SLOT_ENVIRONMENTS" => Some("v4.36.0-core, other".to_string()),
            "QED_SLOT_SHARE" => Some(share.to_string()),
            _ => None,
        }
    };
    let all = Settings::from_vars(&vars("100")).unwrap();
    assert!(all.on());
    assert!(all.chosen("v4.36.0-core", "any run"));
    assert!(!all.chosen("v4.37.0-core", "any run"));
    // A share picks about that part of the runs, and a run's choice is fixed.
    let some = Settings::from_vars(&vars("20")).unwrap();
    let picked = (0..1000)
        .filter(|i| some.chosen("other", &Uuid::from_u128(*i).to_string()))
        .count();
    assert!((120..=280).contains(&picked), "{picked}");
    assert_eq!(some.chosen("other", "r1"), some.chosen("other", "r1"));
    assert!(Settings::from_vars(&vars("101")).is_err());
    assert_eq!(s.pending_secs, 120);
    let bad_memory = |k: &str| (k == "QED_SLOT_MEMORY").then(|| "lots".to_string());
    assert!(Settings::from_vars(&bad_memory).is_err());
    // The admission policy admits a slot pod's deadline up to 3600 s.
    let old = |k: &str| (k == "QED_SLOT_MAX_AGE_SECS").then(|| "3500".to_string());
    assert!(Settings::from_vars(&old).is_err());
    let oldest = |k: &str| (k == "QED_SLOT_MAX_AGE_SECS").then(|| "3420".to_string());
    assert_eq!(Settings::from_vars(&oldest).unwrap().deadline_secs(), 3600);
}

#[test]
fn a_slot_pod_is_what_the_admission_policy_admits() {
    let spec = PoolSpec {
        role: "kernel".into(),
        environment: "v4.36.0-core".into(),
        kernel: Some("nanoda".into()),
        binary: Some("/opt/lean/v4.36.0/bin/nanoda_bin".into()),
        closure: vec![],
        image: "ghcr.io/stubbi/qed-verify@sha256:0".into(),
        environment_image: None,
        runtime_class: "gvisor-qed".into(),
        memory: "1Gi".into(),
        cpu: "500m".into(),
    };
    let pod = pod(
        &settings(),
        &pod_settings(),
        &spec,
        "qed-slot-0123456789abcdef",
        "o1",
    )
    .unwrap();
    let v = serde_json::to_value(&pod).unwrap();
    assert_eq!(v["metadata"]["labels"]["qed.so/step"], "slot");
    assert!(
        v["metadata"]["name"]
            .as_str()
            .unwrap()
            .starts_with("qed-slot-")
    );
    let s = &v["spec"];
    assert_eq!(s["restartPolicy"], "Never");
    let deadline = s["activeDeadlineSeconds"].as_u64().unwrap();
    assert!((1..=3600).contains(&deadline), "{deadline}");
    assert!(s.get("serviceAccountName").is_none());
    assert_eq!(s["runtimeClassName"], "gvisor-qed");
    assert_eq!(s["automountServiceAccountToken"], false);
    assert_eq!(s["priorityClassName"], "qed-verify");
    assert_eq!(s["containers"].as_array().unwrap().len(), 1);
    assert!(s.get("initContainers").is_none());
    assert!(
        s.get("volumes")
            .is_none_or(|v| v.as_array().unwrap().is_empty())
    );
    let c = &s["containers"][0];
    // A container restart would give a used slot a fresh standard input.
    assert!(c.get("restartPolicy").is_none() && c.get("restartPolicyRules").is_none());
    assert_eq!(c["stdin"], true);
    assert_eq!(c["stdinOnce"], true);
    assert_eq!(c["tty"], false);
    assert!(c["image"].as_str().unwrap().contains("@sha256:"));
    assert!(c.get("env").is_none());
    assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
    assert_eq!(
        c["command"],
        serde_json::json!([
            "/usr/local/bin/qed-verify",
            "slot",
            "--role",
            "kernel",
            "--kernel",
            "nanoda",
            "--binary",
            "/opt/lean/v4.36.0/bin/nanoda_bin"
        ])
    );
    // Another kernel, image or closure is another pool.
    let mut other = spec.clone();
    other.closure = vec!["Mathlib".into()];
    assert_ne!(other.id(), spec.id());
    assert_eq!(spec.clone().id(), spec.id());
    assert!(pod_name_refused());
}

fn pod_name_refused() -> bool {
    let spec = PoolSpec {
        role: "test".into(),
        environment: "env".into(),
        kernel: None,
        binary: None,
        closure: vec![],
        image: "i".into(),
        environment_image: None,
        runtime_class: "gvisor-qed".into(),
        memory: "1Gi".into(),
        cpu: "500m".into(),
    };
    pod(&settings(), &pod_settings(), &spec, "qed-verify-x", "o").is_err()
}

#[test]
fn a_record_names_the_leases_its_steps_were_served_under() {
    let placement = qed_verify::slot::Placement {
        sandbox: "slot:gvisor-qed".into(),
        role: "kernel".into(),
        pool: "p".into(),
        pod: "qed-slot-1".into(),
        lease: Uuid::from_u128(5),
        generation: 9,
        ready_ms: 1,
        attach_ms: 2,
        exit_to_watch_ms: 3,
    };
    let step = |outputs: BTreeMap<String, serde_json::Value>| qed_core::run::StepRecord {
        idx: 0,
        name: "kernel:nanoda".into(),
        kind: qed_core::run::StepKind::Kernel,
        command: vec![],
        image: String::new(),
        sandbox: String::new(),
        started_at: String::new(),
        finished_at: String::new(),
        wall_ms: 0,
        cpu_ms: 0,
        peak_memory_bytes: 0,
        exit_code: Some(0),
        signal: None,
        verdict: qed_core::run::StepVerdict::Ok,
        counts: true,
        reason: String::new(),
        log: None,
        outputs,
    };
    let served = step(BTreeMap::from([(
        "slot".to_string(),
        serde_json::to_value(&placement).unwrap(),
    )]));
    let job = step(BTreeMap::new());
    assert_eq!(
        leases_of(&[served, job.clone()]).unwrap(),
        vec![Lease {
            id: Uuid::from_u128(5),
            generation: 9
        }]
    );
    let bad = step(BTreeMap::from([(
        "slot".to_string(),
        serde_json::json!("x"),
    )]));
    assert!(leases_of(&[bad]).is_err());
    assert!(leases_of(&[job]).unwrap().is_empty());
}

/// With `QED_MAX_RUNS` the slots leave room for that many runs, by the last reading of the room
/// for runs: none before the first reading, none that would leave fewer runs, and a ready one goes
/// when a reading shows fewer.
#[tokio::test]
async fn slots_leave_room_for_the_capped_runs() {
    use crate::room::{ResourceRoom, Room};
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = Arc::new(
        Slots::new(
            settings(),
            pod_settings(),
            cluster.clone(),
            leases,
            BTreeMap::new(),
        )
        .keep_runs(4),
    );
    let p = plan("true");
    let spec = slots.pool_of(&p);
    assert!(slots.take(&spec).is_none(), "the pool is in use");
    slots.refill_once().await.unwrap();
    assert!(
        cluster.made().is_empty(),
        "no slot before the first reading"
    );
    // A run needs 1 CPU and a slot 500m; the quota allows 6 CPU.
    let cpu = |left_behind: i64| {
        let r = ResourceRoom {
            hard: 6000,
            left_behind,
            need: 1000,
            runs: ((6000 - left_behind) / 1000) as u32,
        };
        Some(Room {
            runs: r.runs,
            by_resource: BTreeMap::from([("requests.cpu".to_string(), r)]),
        })
    };
    // Room for four runs and no slot beside them.
    slots.note_room(cpu(2000));
    slots.refill_once().await.unwrap();
    assert!(cluster.made().is_empty(), "a slot would leave three runs");
    // Room for four runs and one slot.
    slots.note_room(cpu(1500));
    slots.refill_once().await.unwrap();
    for _ in 0..200 {
        if slots.ready_in(&spec) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(slots.ready_in(&spec), 1);
    assert_eq!(cluster.made().len(), 1);
    // A reading that leaves three runs: the ready slot goes.
    slots.note_room(cpu(2500));
    slots.refill_once().await.unwrap();
    assert_eq!(slots.ready_in(&spec), 0);
    assert_eq!(cluster.deleted().len(), 1);
}

/// A slot pod that is not running within `QED_SLOT_PENDING_SECS` of its creation is deleted, and
/// the next refill makes another: its `activeDeadlineSeconds` would never end it, since it counts
/// from the pod's start.
#[tokio::test]
async fn a_slot_that_stays_pending_is_deleted_and_made_again() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.unscheduled.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = Arc::new(Slots::new(
        Settings {
            pending_secs: 1,
            ..settings()
        },
        pod_settings(),
        cluster.clone(),
        leases,
        BTreeMap::new(),
    ));
    let p = plan("true");
    let spec = slots.pool_of(&p);
    assert!(slots.take(&spec).is_none(), "the pool is in use");
    slots.refill_once().await.unwrap();
    let first = loop {
        if let Some(pod) = cluster.made().first() {
            break pod.metadata.name.clone().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        cluster.deleted(),
        vec![first.clone()],
        "deleted once Pending too long"
    );
    assert_eq!(slots.ready_in(&spec), 0);
    // Scheduled again: the refill makes another, which becomes ready.
    cluster.unscheduled.store(false, Ordering::SeqCst);
    warm(&slots, &p).await;
    assert_eq!(cluster.made().len(), 2);
    assert_ne!(
        cluster.made()[1].metadata.name.as_deref(),
        Some(first.as_str())
    );
}

/// The refill deletes any slot pod Pending past the bound, also one another worker process left;
/// one that is younger, or running, stays.
#[tokio::test]
async fn the_refill_deletes_pods_pending_past_the_bound() {
    let cluster = Arc::new(FakeSlots::default());
    let left = |name: &str, phase: &str, age_secs| SlotPod {
        name: name.into(),
        owner: Some("gone".into()),
        phase: phase.into(),
        age_secs,
    };
    *cluster.left.lock().unwrap() = vec![
        left("qed-slot-pending-long", "Pending", 121),
        left("qed-slot-pending-new", "Pending", 30),
        left("qed-slot-running", "Running", 200),
    ];
    let slots = slots(cluster.clone(), Arc::new(MemoryLeases::default()));
    assert_eq!(slots.settings.pending_secs, 120);
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.deleted(), vec!["qed-slot-pending-long".to_string()]);
}

/// A slot is attached at most once (`stdinOnce` closes standard input only when the first attach
/// ends). An attach that does not open in time leaves the slot deleted, never attached again, and
/// the next step gets another slot. A slot that came back to a ready queue anyway is refused
/// before any attach and deleted.
#[tokio::test]
async fn a_slot_is_attached_at_most_once() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.attach_hangs.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = Arc::new(
        Slots::new(
            settings(),
            pod_settings(),
            cluster.clone(),
            leases.clone(),
            BTreeMap::new(),
        )
        .attach_within(Duration::from_millis(200)),
    );
    let p = plan("cat {input:a}");
    let spec = slots.pool_of(&p);
    warm(&slots, &p).await;
    let first = cluster.made()[0].metadata.name.clone().unwrap();
    let Err(Unserved::Fault(why)) = slots.run(&slot_claim(), &p).await else {
        panic!("an attach that never opened served");
    };
    assert!(why.contains("did not open"), "{why}");
    assert_eq!(cluster.attaches(&first), 1);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        cluster.deleted().contains(&first),
        "an uncertain attach deletes the slot"
    );
    assert_eq!(leases.rows.lock().unwrap()[0].0.state, State::Void);
    // The next step gets a new slot, and the first is never attached again.
    cluster.attach_hangs.store(false, Ordering::SeqCst);
    warm(&slots, &p).await;
    let served = slots.run(&slot_claim(), &p).await.unwrap();
    assert_ne!(served.placement.pod, first);
    assert_eq!(cluster.attaches(&first), 1);
    // A used slot back in the ready queue, which no path does: its pod has had a lease, so it
    // gets none, and no attach.
    let second = served.placement.pod.clone();
    slots.put_back(&spec, &second);
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::Fault(_))
    ));
    assert_eq!(cluster.attaches(&second), 1, "no second attach");
    // And a slot this process attached to is refused before any attach, whatever its lease says.
    warm(&slots, &p).await;
    let third = cluster
        .made()
        .last()
        .unwrap()
        .metadata
        .name
        .clone()
        .unwrap();
    slots.attached.lock().unwrap().insert(third.clone());
    let Err(Unserved::Fault(why)) = slots.run(&slot_claim(), &p).await else {
        panic!("a slot was attached twice");
    };
    assert!(why.contains("attached before"), "{why}");
    assert_eq!(cluster.attaches(&third), 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(cluster.deleted().contains(&third));
}
