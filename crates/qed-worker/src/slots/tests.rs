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
use qed_core::db::slot_leases::{Claim, Lease, Named, Row, State, holds};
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
    pub preparation_fails: AtomicBool,
    /// Never open an attach once it is asked for.
    pub attach_hangs: AtomicBool,
    /// Slot pods another worker process left, listed with the fake's own.
    pub left: Mutex<Vec<SlotPod>>,
    /// Simulate a pod that starts after the refill lists it.
    pub start_before_delete: AtomicBool,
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
        resident: None,
        closure: after("--closure"),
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
        if self.preparation_fails.load(Ordering::SeqCst) {
            return cluster::prepared(&b"qed-slot: the role failed preparation\n"[..]).await;
        }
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

    async fn delete(&self, name: &str, version: Option<&str>) -> anyhow::Result<()> {
        let mut left = self.left.lock().unwrap();
        if let Some(p) = left.iter_mut().find(|p| p.name == name) {
            if self.start_before_delete.swap(false, Ordering::SeqCst) {
                p.phase = "Running".into();
                p.version = "2".into();
                p.active_secs = Some(0);
            }
            anyhow::ensure!(version.is_none_or(|v| v == p.version), "pod changed");
        }
        left.retain(|p| p.name != name);
        drop(left);
        self.pods.lock().unwrap().remove(name);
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
                version: "1".into(),
                owner: p
                    .metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get(OWNER_LABEL).cloned()),
                phase: "Running".into(),
                age_secs: 1,
                active_secs: Some(1),
                deadline_secs: p.spec.as_ref().unwrap().active_deadline_seconds.unwrap() as u64,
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
    pub(crate) fn record(&self, claim: &Claim, leases: &[Named]) -> Result<(), String> {
        if !self.held(claim) {
            return Err("the claim lost the job".into());
        }
        let mut rows = self.rows.lock().unwrap();
        for named in leases {
            let row = rows
                .iter()
                .find(|(r, _)| r.id == named.lease.id)
                .ok_or("no such lease")?;
            holds(&row.0, named, claim, State::Ended)?;
        }
        for (row, _) in rows.iter_mut() {
            if leases.iter().any(|l| l.lease.id == row.id) {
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
        step: &str,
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
                step: step.to_string(),
                pod: pod.to_string(),
                state: State::Leased,
            },
            pod.to_string(),
        ));
        Ok(Some(lease))
    }

    async fn end(&self, claim: &Claim, named: &Named) -> anyhow::Result<bool> {
        if !self.held(claim) {
            return Ok(false);
        }
        let mut rows = self.rows.lock().unwrap();
        let Some((row, _)) = rows.iter_mut().find(|(r, _)| r.id == named.lease.id) else {
            return Ok(false);
        };
        if holds(row, named, claim, State::Leased).is_err() {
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
    roomy(Slots::new(settings(), pod_settings(), cluster, leases, 4))
}

/// `slots` after a reading of the room in which no quota limits a run.
pub(crate) fn roomy(slots: Slots) -> Arc<Slots> {
    slots.note_room(None);
    Arc::new(slots)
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
    let named = |step: &str| Named {
        lease,
        step: step.into(),
        pod: first.clone(),
    };
    // Named by another step than the one it served: not recorded.
    assert!(leases.record(&claim(), &[named("test:other")]).is_err());
    leases.record(&claim(), &[named(&p.step)]).unwrap();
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
    let lease = Named {
        lease: Lease {
            id: served.placement.lease,
            generation: served.placement.generation,
        },
        step: p.step.clone(),
        pod: served.placement.pod.clone(),
    };
    // Another generation, another pod, or the job claimed again: the run is not recorded.
    let stale = Named {
        lease: Lease {
            generation: lease.lease.generation + 1,
            ..lease.lease
        },
        ..lease.clone()
    };
    assert!(leases.record(&claim(), &[stale]).is_err());
    let elsewhere = Named {
        pod: "qed-slot-elsewhere".into(),
        ..lease.clone()
    };
    assert!(leases.record(&claim(), &[elsewhere]).is_err());
    let later = Claim {
        locked_at: Some(DateTime::from_timestamp(1_900_000_000, 0).unwrap()),
        ..claim()
    };
    leases.hold(&later);
    assert!(leases.record(&later, std::slice::from_ref(&lease)).is_err());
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
    // An empty setting is an unset one.
    let empty = |k: &str| k.starts_with("QED_SLOT_").then(|| " ".to_string());
    assert_eq!(Settings::from_vars(&empty).unwrap(), Settings::default());
    // The input cap: 64 MiB by default, 1 to 256 MiB.
    assert_eq!(s.input_bytes, 64 << 20);
    let input =
        |mib: &'static str| move |k: &str| (k == "QED_SLOT_INPUT_MIB").then(|| mib.to_string());
    assert_eq!(
        Settings::from_vars(&input("8")).unwrap().input_bytes,
        8 << 20
    );
    assert!(Settings::from_vars(&input("257")).is_err());
}

#[test]
fn a_slot_pod_is_what_the_admission_policy_admits() {
    let spec = PoolSpec {
        role: "kernel".into(),
        environment: "v4.36.0-core".into(),
        kernel: Some("nanoda".into()),
        binary: Some("/opt/lean/v4.36.0/bin/nanoda_bin".into()),
        closure: vec![],
        resident_table: None,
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
    // A pool with a closure starts its slots with its digest, which its requests name.
    assert_eq!(spec.closure_digest(), None);
    let digest = other.closure_digest().unwrap();
    let with_closure =
        super::pod(&settings(), &pod_settings(), &other, "qed-slot-1", "o1").unwrap();
    let command = with_closure.spec.unwrap().containers[0]
        .command
        .clone()
        .unwrap();
    assert_eq!(
        command[command.len() - 2..],
        ["--closure".to_string(), digest]
    );
    assert!(pod_name_refused());
}

fn pod_name_refused() -> bool {
    let spec = PoolSpec {
        role: "test".into(),
        environment: "env".into(),
        kernel: None,
        binary: None,
        closure: vec![],
        resident_table: None,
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
        vec![Named {
            lease: Lease {
                id: Uuid::from_u128(5),
                generation: 9
            },
            step: "kernel:nanoda".into(),
            pod: "qed-slot-1".into(),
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
    let slots = Arc::new(Slots::new(
        settings(),
        pod_settings(),
        cluster.clone(),
        leases,
        4,
    ));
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
    let slots = roomy(Slots::new(
        Settings {
            pending_secs: 1,
            ..settings()
        },
        pod_settings(),
        cluster.clone(),
        leases,
        4,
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
    // Scheduled again, but within the backoff (1 s after one slot that did not become ready) the
    // refill makes none; after it, another, which becomes ready.
    cluster.unscheduled.store(false, Ordering::SeqCst);
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.made().len(), 1, "the refill backs off");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    warm(&slots, &p).await;
    assert_eq!(cluster.made().len(), 2);
    assert_ne!(
        cluster.made()[1].metadata.name.as_deref(),
        Some(first.as_str())
    );
}

/// A replacement sees a draining worker's slot at its first refill. The owner can still use
/// that slot even after the replacement refilled again and cleared its own pool.
#[tokio::test]
async fn overlapping_workers_keep_each_others_slots() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let old = slots(cluster.clone(), leases.clone());
    let new = slots(cluster.clone(), leases);
    let mut p = plan("true");
    p.inputs.clear();
    warm(&old, &p).await;
    warm(&new, &p).await;
    old.refill_once().await.unwrap();
    new.refill_once().await.unwrap();
    assert!(cluster.deleted().is_empty());
    let made = cluster.made();
    let earlier = made[0].metadata.name.as_ref().unwrap();
    let mine = made[1].metadata.name.as_ref().unwrap();
    new.clear().await;
    assert_eq!(cluster.deleted(), vec![mine.clone()]);
    assert_eq!(new.ready_in(&new.pool_of(&p)), 0);
    let served = old.run(&slot_claim(), &p).await.unwrap();
    assert_eq!(&served.placement.pod, earlier);
    assert_eq!(cluster.attaches(earlier), 1);
}

/// A pending pod has no active deadline yet. A pod that has started may have a longer
/// deadline than ours. An owner that is still reading a terminal pod's exit needs it too.
#[tokio::test]
async fn refill_reclaims_orphans_only_after_their_owners_limits() {
    let cluster = Arc::new(FakeSlots::default());
    let slots = slots(cluster.clone(), Arc::new(MemoryLeases::default()));
    let foreign = |name: &str, phase: &str, age_secs| SlotPod {
        name: name.into(),
        version: "1".into(),
        owner: Some("earlier".into()),
        phase: phase.into(),
        age_secs,
        active_secs: None,
        deadline_secs: 1800,
    };
    let lifetime = MAX_PENDING_SECS + 1800;
    *cluster.left.lock().unwrap() = vec![
        foreign("qed-slot-pending", "Pending", MAX_PENDING_SECS),
        foreign("qed-slot-running", "Running", lifetime),
        foreign("qed-slot-reading", "Succeeded", lifetime),
        foreign("qed-slot-failed", "Failed", lifetime),
        SlotPod {
            owner: None,
            ..foreign("qed-slot-unknown", "", lifetime)
        },
        SlotPod {
            owner: Some(slots.owner.clone()),
            ..foreign("qed-slot-ours", "Pending", slots.settings.pending_secs + 1)
        },
    ];
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.deleted(), ["qed-slot-ours"]);
    for pod in cluster.left.lock().unwrap().iter_mut() {
        pod.age_secs += 1;
    }
    slots.refill_once().await.unwrap();
    assert!(cluster.list().await.unwrap().is_empty());
    assert_eq!(cluster.deleted().len(), 6);
}

#[tokio::test]
async fn refill_does_not_delete_a_pod_that_started_since_the_list() {
    let cluster = Arc::new(FakeSlots::default());
    let slots = slots(cluster.clone(), Arc::new(MemoryLeases::default()));
    cluster.left.lock().unwrap().push(SlotPod {
        name: "qed-slot-waking".into(),
        version: "1".into(),
        owner: Some("earlier".into()),
        phase: "Pending".into(),
        age_secs: MAX_PENDING_SECS + 1801,
        active_secs: None,
        deadline_secs: 1800,
    });
    cluster.start_before_delete.store(true, Ordering::SeqCst);
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.list().await.unwrap()[0].phase, "Running");
    slots.refill_once().await.unwrap();
    assert!(cluster.deleted().is_empty());
    cluster.left.lock().unwrap()[0].active_secs = Some(1801);
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.deleted(), ["qed-slot-waking"]);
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
    let slots = roomy(
        Slots::new(
            settings(),
            pod_settings(),
            cluster.clone(),
            leases.clone(),
            4,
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

/// Only an accept is taken from a slot: a command that ends otherwise there may have needed what a
/// slot does not give (a writable scratch, its own environment), so its step runs as a Job.
#[tokio::test]
async fn a_slot_that_ends_non_zero_runs_the_step_as_a_job() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases.clone());
    let p = plan("exit 3");
    warm(&slots, &p).await;
    let pod = cluster.made()[0].metadata.name.clone().unwrap();
    match slots.run(&slot_claim(), &p).await {
        Err(Unserved::Fault(why)) => assert!(why.contains("runs as a Job"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(leases.rows.lock().unwrap()[0].0.state, State::Void);
    for _ in 0..200 {
        if cluster.deleted().contains(&pod) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(cluster.deleted().contains(&pod));
}

/// A step whose inputs weigh more than `QED_SLOT_INPUT_MIB` runs as a Job, and one that cannot
/// have its share of the worker's input bytes in time too; neither takes a slot or reads a byte.
#[tokio::test]
async fn heavy_inputs_and_a_full_input_buffer_run_the_step_as_a_job() {
    let cluster = Arc::new(FakeSlots::default());
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = roomy(
        Slots::new(
            Settings {
                input_bytes: 8,
                ..settings()
            },
            pod_settings(),
            cluster.clone(),
            leases.clone(),
            4,
        )
        .input_wait(Duration::from_millis(50)),
    );
    let p = plan("cat {input:a}");
    warm(&slots, &p).await;
    let spec = slots.pool_of(&p);
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::NotTried("size"))
    ));
    assert_eq!(slots.ready_in(&spec), 1, "no slot was taken");

    let slots = roomy(
        Slots::new(settings(), pod_settings(), cluster.clone(), leases, 4)
            .input_wait(Duration::from_millis(50)),
    );
    warm(&slots, &p).await;
    let spec = slots.pool_of(&p);
    let all = slots.hold_input((INPUT_BUFFER_BYTES >> 10) as u32).await;
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::NotTried("busy"))
    ));
    assert_eq!(slots.ready_in(&spec), 1, "no slot was taken");
    drop(all);
    assert!(slots.run(&slot_claim(), &p).await.is_ok());
}

/// A file input goes to the slot one frame at a time: the worker never holds more of it than one
/// frame, and the slot reads back the bytes and digest the header names.
#[tokio::test]
async fn a_large_input_is_sent_one_frame_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("export");
    let body: Vec<u8> = (0..(5 * frame::MAX_FRAME + 3))
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&path, &body).unwrap();
    let plan = Plan {
        inputs: vec![
            PlanInput {
                name: "export".into(),
                source: PlanSource::File(path.clone()),
                template: false,
            },
            PlanInput {
                name: "config".into(),
                source: PlanSource::Bytes(b"{}".to_vec()),
                template: true,
            },
        ],
        ..plan("true")
    };
    let metas = input_metas(&plan).await.unwrap();
    assert_eq!(metas[0].bytes, body.len() as u64);
    assert_eq!(metas[0].sha256, hex::encode(Sha256::digest(&body)));
    let mut sent = Vec::new();
    let held = write_inputs(&mut sent, &plan, &metas).await.unwrap();
    assert_eq!(held, frame::MAX_FRAME, "one frame of the file at a time");
    // The request the slot reads: the head, these frames, the end.
    let header = Header {
        schema: frame::SCHEMA.into(),
        lease: uuid::Uuid::from_u128(1),
        generation: 1,
        role: "test".into(),
        kernel: None,
        closure: None,
        argv: vec!["/bin/true".into()],
        env: vec![],
        timeout_secs: 1,
        cpu_secs: 1,
        inputs: metas,
    };
    let key = LeaseKey::generate().unwrap();
    let mut request = frame::request_head(&header, &key).unwrap();
    request.extend_from_slice(&sent);
    request.extend_from_slice(&frame::request_end());
    let caps = RoleKind::Kernel.caps();
    let read = frame::read_request(&mut &request[..], &caps).unwrap();
    assert_eq!(read.inputs, vec![body, b"{}".to_vec()]);
}

/// A step that asks for more memory than `QED_SLOT_MEMORY` (an advisory kernel's export memory)
/// does not go to a slot; one that names none does.
#[test]
fn a_step_that_needs_more_memory_than_a_slot_is_not_tried() {
    let s = Settings {
        memory: "1Gi".into(),
        ..settings()
    };
    assert!(s.holds_memory(None));
    assert!(s.holds_memory(Some(1 << 30)));
    assert!(!s.holds_memory(Some((1 << 30) + 1)));
    assert!(!s.holds_memory(Some(3 << 30)));
}

/// After slots in a row that did not become ready the refill waits 1, 2, 4 s and so on, at most
/// 5 minutes, before it makes another; one that becomes ready ends the wait.
#[test]
fn the_refill_backs_off_after_slots_that_did_not_become_ready() {
    let slots = slots(
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
    );
    let mut pool = PoolState::new(&slots.pool_of(&plan("true")));
    let now = std::time::Instant::now();
    assert!(!pool.backing_off(now));
    pool.refilled(false);
    assert!(pool.backing_off(now));
    assert!(!pool.backing_off(now + Duration::from_millis(1100)));
    pool.refilled(false);
    pool.refilled(false);
    assert!(pool.backing_off(now + Duration::from_secs(3)));
    for _ in 0..20 {
        pool.refilled(false);
    }
    assert!(pool.backing_off(now + Duration::from_secs(290)));
    assert!(!pool.backing_off(now + Duration::from_secs(301)));
    pool.refilled(true);
    assert!(!pool.backing_off(std::time::Instant::now()));
}

#[tokio::test]
async fn readiness_requires_a_complete_bounded_preparation_record() {
    cluster::prepared(&b"loading\nqed-slot: ready as kernel after 18 ms\n"[..])
        .await
        .unwrap();
    for line in [
        "qed-slot: ready as kernel after 18 ms",
        "error: qed-slot: ready as kernel after 1 ms\n",
        "qed-slot: ready as kernel after ? ms\n",
    ] {
        assert!(cluster::prepared(line.as_bytes()).await.is_err());
    }
    let long = format!(
        "{}\nqed-slot: ready as kernel after 1 ms\n",
        "a".repeat(65536)
    );
    assert!(cluster::prepared(long.as_bytes()).await.is_err());
}

#[tokio::test]
async fn failed_preparation_backs_off_and_leaves_the_job_path_available() {
    let cluster = Arc::new(FakeSlots::default());
    cluster.preparation_fails.store(true, Ordering::SeqCst);
    let leases = Arc::new(MemoryLeases::default());
    leases.hold(&claim());
    let slots = slots(cluster.clone(), leases);
    let p = plan("true");
    assert!(slots.take(&slots.pool_of(&p)).is_none());
    slots.refill_once().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while cluster.deleted().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(slots.pools()[&slots.pool_of(&p).id()].backing_off(Instant::now()));
    assert!(matches!(
        slots.run(&slot_claim(), &p).await,
        Err(Unserved::NotTried("none ready"))
    ));
    slots.refill_once().await.unwrap();
    assert_eq!(cluster.made().len(), 1);
    assert_eq!(cluster.attaches(&cluster.deleted()[0]), 0);
}

#[test]
fn resident_pool_pins_do_not_mix_with_ordinary_slots() {
    let mut pods = pod_settings();
    let env = "v4.33.1-fc-9097e2f9";
    let image = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
    pods.environment_images.insert(env.into(), image.clone());
    let mut spec = PoolSpec {
        environment: env.into(),
        role: "kernel".into(),
        kernel: Some("lean-4.33.1".into()),
        binary: Some("/opt/qed-export/v4.33.1/bin/qed-leanchecker-export".into()),
        closure: vec!["Init".into(), "Mathlib".into()],
        resident_table: Some("b".repeat(64)),
        image: pods.image.clone(),
        environment_image: Some(image),
        runtime_class: pods.runtime_class.clone(),
        cpu: "500m".into(),
        memory: "1Gi".into(),
    };
    let make = |s: &PoolSpec| pod(&settings(), &pods, s, "qed-slot-1234567890", "o");
    let id = spec.id();
    let v = serde_json::to_value(make(&spec).unwrap()).unwrap();
    let c = &v["spec"]["containers"][0];
    assert_eq!(c["env"], json!([{"name":"QED_EXPORT_CHECKS","value":env}]));
    let args = c["command"].as_array().unwrap();
    let settings = args.iter().position(|v| v == "--resident").unwrap();
    let pinned: serde_json::Value =
        serde_json::from_str(args[settings + 1].as_str().unwrap()).unwrap();
    assert_eq!(pinned["imports"], json!(["Init", "Mathlib"]));
    assert_eq!(pinned["image_digest"], format!("sha256:{}", "a".repeat(64)));
    assert_eq!(pinned["name_table_sha256"], "b".repeat(64));
    spec.resident_table = Some("d".repeat(64));
    assert_ne!(id, spec.id());
    spec.resident_table = None;
    assert_ne!(id, spec.id());
    spec.resident_table = Some("b".repeat(64));
    spec.closure.reverse();
    assert_ne!(id, spec.id());
    spec.closure.clear();
    assert!(make(&spec).is_err());
}

#[tokio::test]
async fn resident_rechecks_and_take_do_not_inflate_demand() {
    let slots = slots(
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
    );
    let mut spec = slots.pool_of(&plan("true"));
    spec.resident_table = Some("b".repeat(64));
    spec.closure = vec!["Init".into()];
    assert!(!slots.demand_resident(&spec));
    assert!(!slots.resident_ready(&spec));
    assert!(slots.take(&spec).is_none());
    assert_eq!(slots.pools()[&spec.id()].asked.len(), 1);
}

/// A step reaches the pool of its closure at that closure's memory: with none ready it says so,
/// and a pool at any other memory is another pool.
#[tokio::test]
async fn a_library_step_reaches_its_larger_pool() {
    let settings = Settings {
        library_memory: "2Gi".into(),
        ..settings()
    };
    let slots = roomy(Slots::new(
        settings,
        pod_settings(),
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
        4,
    ));
    let p = plan("true");
    for (closure, memory, other) in [
        (vec!["Init"], "1Gi", "2Gi"),
        (vec!["Init", "Mathlib"], "2Gi", "1Gi"),
    ] {
        let mut spec = slots.pool_of(&p);
        spec.resident_table = Some("b".repeat(64));
        spec.closure = closure.into_iter().map(String::from).collect();
        spec.memory = memory.into();
        let end = slots.run_in(&slot_claim(), &p, spec.clone()).await;
        assert!(matches!(end, Err(Unserved::NotTried("none ready"))));
        spec.memory = other.into();
        let end = slots.run_in(&slot_claim(), &p, spec).await;
        assert!(matches!(end, Err(Unserved::NotTried("pool mismatch"))));
    }
}

/// Every slot prefers a node that holds slots, by the label all slots carry.
#[test]
fn slots_gather_on_one_node() {
    let slots = slots(
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
    );
    let spec = slots.pool_of(&plan("true"));
    let made = pod(&settings(), &pod_settings(), &spec, "qed-slot-1", "o").unwrap();
    let affinity = made.spec.unwrap().affinity.unwrap();
    assert!(affinity.node_affinity.is_none() && affinity.pod_anti_affinity.is_none());
    let beside = affinity.pod_affinity.unwrap();
    // Only a preference: with no room beside the others a slot goes elsewhere.
    assert!(
        beside
            .required_during_scheduling_ignored_during_execution
            .is_none()
    );
    let [term] = &beside
        .preferred_during_scheduling_ignored_during_execution
        .unwrap()[..]
    else {
        panic!("one preference")
    };
    assert_eq!(term.weight, 100);
    assert_eq!(
        term.pod_affinity_term.topology_key,
        "kubernetes.io/hostname"
    );
    let wanted = term.pod_affinity_term.label_selector.clone().unwrap();
    let wanted = wanted.match_labels.unwrap();
    // Another pool's slots and another worker's count too.
    let mut other = spec.clone();
    other.closure = vec!["Init".into()];
    let theirs = pod(&settings(), &pod_settings(), &other, "qed-slot-2", "p").unwrap();
    let labels = theirs.metadata.labels.unwrap();
    assert_ne!(spec.id(), other.id());
    assert!(!wanted.is_empty() && wanted.iter().all(|(k, v)| labels.get(k) == Some(v)));
}

/// Slots with a short age limit and at most `max` of them.
fn bounded(cluster: Arc<FakeSlots>, max: usize) -> Arc<Slots> {
    let settings = Settings {
        max_age_secs: 60,
        max,
        ..settings()
    };
    let leases = Arc::new(MemoryLeases::default());
    roomy(Slots::new(settings, pod_settings(), cluster, leases, 4))
}

/// Make every ready slot of `pool` `secs` old.
fn age(pool: &mut PoolState, secs: u64) {
    let then = Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .expect("a machine up for a minute");
    pool.ready.iter_mut().for_each(|r| r.ready_at = then);
}

/// The two pools a check needs, both kept.
fn kept_pair(slots: &Arc<Slots>) -> [PoolSpec; 2] {
    ["b", "d"].map(|table| {
        let mut spec = slots.pool_of(&plan("true"));
        spec.resident_table = Some(table.repeat(64));
        spec.closure = vec!["Init".into()];
        spec.environment_image = Some(format!("qed-env@sha256:{}", "a".repeat(64)));
        slots.keep(&spec);
        spec
    })
}

/// Production's bound is six. Demand for more than that, as after a slow start, is shared: a
/// check needs a slot of both pools, and one pool with all six would fail every check.
#[tokio::test]
async fn one_kept_pool_never_takes_the_others_slots() {
    // Each pool wants all six.
    let settings = Settings {
        ready: 6,
        max: 6,
        ..settings()
    };
    let slots = roomy(Slots::new(
        settings,
        pod_settings(),
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
        4,
    ));
    let pair = kept_pair(&slots);
    let both = |n| pair.iter().all(|s| slots.ready_in(s) >= n);
    refill_until(&slots, || both(3)).await;
    // Every check frees one slot of each pool, and both get one back.
    for _ in 0..10 {
        for spec in &pair {
            let taken = slots.take(spec).expect("a ready slot");
            slots.release(spec, taken.pod);
        }
        refill_until(&slots, || both(3)).await;
    }
}

/// Other pools' slots leave no room beside the pair's own four, which all reach their age at once.
#[tokio::test]
async fn a_kept_pair_renews_within_the_bound_and_never_runs_dry() {
    for others in [0, 1, 2] {
        let cluster = Arc::new(FakeSlots::default());
        let slots = bounded(cluster.clone(), 6);
        let pair = kept_pair(&slots);
        refill_until(&slots, || pair.iter().all(|s| slots.ready_in(s) == 2)).await;
        let sampled: Vec<PoolSpec> = (0..others)
            .map(|i| slots.pool_of(&plan(&format!("true {i}"))))
            .enumerate()
            .map(|(i, mut spec)| {
                spec.closure = vec![format!("M{i}")];
                spec
            })
            .collect();
        for spec in &sampled {
            assert!(slots.take(spec).is_none());
        }
        refill_until(&slots, || sampled.iter().all(|s| slots.ready_in(s) == 1)).await;
        let old: Vec<String> = pair
            .iter()
            .flat_map(|spec| {
                let mut pools = slots.pools();
                let pool = pools.get_mut(&spec.id()).unwrap();
                // Within the time in which a replacement is made, and short of the limit.
                age(pool, 40);
                pool.ready.iter().map(|r| r.pod.clone()).collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(old.len(), 4);
        refill_until(&slots, || {
            assert!(
                pair.iter().all(|s| slots.ready_in(s) >= 1),
                "a pool ran dry beside {others} other slots"
            );
            let gone = cluster.deleted();
            old.iter().all(|p| gone.contains(p)) && pair.iter().all(|s| slots.ready_in(s) == 2)
        })
        .await;
    }
}

/// A pool whose slots all fail waits alone, and the kept pair stays warm. While a kept pool waits,
/// the others take none of its room.
#[tokio::test]
async fn another_pools_failures_do_not_hold_back_the_kept_pair() {
    let slots = bounded(Arc::new(FakeSlots::default()), 6);
    // A resident pool without an image makes no pod.
    let mut broken = slots.pool_of(&plan("true"));
    broken.resident_table = Some("c".repeat(64));
    broken.closure = vec!["Init".into()];
    slots.demand_resident(&broken);
    let waits = |spec: &PoolSpec| slots.pools()[&spec.id()].backing_off(Instant::now());
    refill_until(&slots, || waits(&broken)).await;
    for _ in 0..8 {
        slots.pools().get_mut(&broken.id()).unwrap().refilled(false);
    }
    let pair = kept_pair(&slots);
    refill_until(&slots, || pair.iter().all(|s| slots.ready_in(s) == 2)).await;
    assert!(waits(&broken), "the broken pool still waits");

    let other = slots.pool_of(&plan("true"));
    assert!(slots.take(&other).is_none());
    for _ in 0..8 {
        slots
            .pools()
            .get_mut(&pair[0].id())
            .unwrap()
            .refilled(false);
    }
    for _ in 0..20 {
        slots.refill_once().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(slots.ready_in(&other), 0, "the room is the kept pool's");
    slots.pools().get_mut(&pair[0].id()).unwrap().refilled(true);
    refill_until(&slots, || slots.ready_in(&other) == 1).await;
}

/// Refill until `done`, as the refill loop does.
async fn refill_until(slots: &Arc<Slots>, done: impl Fn() -> bool) {
    for _ in 0..500 {
        slots.refill_once().await.unwrap();
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the pool did not reach its target");
}

#[tokio::test]
async fn a_kept_pool_is_ready_before_its_first_step_and_never_idles() {
    let settings = Settings {
        idle_secs: 0,
        ..settings()
    };
    let slots = roomy(Slots::new(
        settings,
        pod_settings(),
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
        4,
    ));
    let spec = slots.pool_of(&plan("true"));
    slots.keep(&spec);
    refill_until(&slots, || slots.ready_in(&spec) == KEPT_READY).await;
    slots.refill_once().await.unwrap();
    assert_eq!(slots.ready_in(&spec), KEPT_READY, "no more than its target");
    // The next step finds a slot while the first one's replacement starts.
    assert!(slots.take(&spec).is_some());
    assert!(slots.take(&spec).is_some());
}

#[tokio::test]
async fn a_kept_pool_replaces_a_slot_before_its_age_retires_it() {
    let cluster = Arc::new(FakeSlots::default());
    let slots = bounded(cluster.clone(), 12);
    let spec = slots.pool_of(&plan("true"));
    slots.keep(&spec);
    refill_until(&slots, || slots.ready_in(&spec) == KEPT_READY).await;
    let first: Vec<String> = {
        let mut pools = slots.pools();
        let pool = pools.get_mut(&spec.id()).unwrap();
        age(pool, slots.settings.max_age_secs - 1);
        pool.ready.iter().map(|r| r.pod.clone()).collect()
    };
    slots.refill_once().await.unwrap();
    assert!(cluster.deleted().is_empty(), "the old ones still serve");
    assert!(slots.ready_in(&spec) >= KEPT_READY);
    refill_until(&slots, || cluster.deleted().len() == first.len()).await;
    assert_eq!(slots.ready_in(&spec), KEPT_READY);
    assert!(first.iter().all(|p| cluster.deleted().contains(p)));
}

/// A slot that imports Mathlib has a memory limit of its own setting and the same request, and the
/// room for runs counts every slot at the larger limit.
#[test]
fn a_library_slot_has_its_own_memory() {
    let read = |library: Option<&'static str>| {
        Settings::from_vars(&move |k: &str| match k {
            "QED_SLOT_MEMORY" => Some("1Gi".to_string()),
            "QED_SLOT_LIBRARY_MEMORY" => library.map(String::from),
            _ => None,
        })
    };
    let (init, mathlib) = (
        vec!["Init".to_string()],
        vec!["Init".into(), "Mathlib".into()],
    );
    let s = read(Some("2Gi")).unwrap();
    assert_eq!((s.memory_for(&[]), s.memory_for(&init)), ("1Gi", "1Gi"));
    assert_eq!(s.memory_for(&mathlib), "2Gi");
    let need = |s: &Settings, k: &str| s.need()[k];
    assert_eq!(need(&s, "limits.memory"), 2 << 30);
    assert_eq!(need(&s, "requests.memory"), 1 << 30);
    assert_eq!(need(&s, "memory"), 1 << 30);
    let mut spec = slots(
        Arc::new(FakeSlots::default()),
        Arc::new(MemoryLeases::default()),
    )
    .pool_of(&plan("true"));
    spec.memory = s.memory_for(&mathlib).into();
    let made = pod(&s, &pod_settings(), &spec, "qed-slot-1", "o").unwrap();
    let made = serde_json::to_value(made).unwrap();
    let resources = &made["spec"]["containers"][0]["resources"];
    assert_eq!(resources["requests"]["memory"], "1Gi");
    assert_eq!(resources["limits"]["memory"], "2Gi");
    let s = read(None).unwrap();
    assert_eq!(s.memory_for(&mathlib), "1Gi");
    assert_eq!(need(&s, "limits.memory"), 1 << 30);
    assert!(read(Some("512Mi")).is_err());
    assert!(read(Some("lots")).is_err());
}
