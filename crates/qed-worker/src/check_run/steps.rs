//! The batch path's counted kernels: one-shot step pods (ADR 0056, decision 12, step 2), through
//! the worker's executor as every other step runs. Each counted kernel of the environment runs its
//! export input once, as a command that imports exactly the closure the header names from the
//! mounted library image and reads the request a slot would read. The checks of a run start at
//! once, since nothing one kernel does feeds another.
//!
//! A step's CPU limit is enforced as a wall deadline of the same length: a kernel is one thread,
//! so its CPU time never passes its wall time, and a kernel that a busy node slowed ends early
//! rather than late. `rules::classify` reads what the executor reports.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use qed_core::export_check::Request;
use qed_core::export_check::rules::Ended;
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use qed_verify::env::KernelSpec;
use qed_verify::local::Command;
use qed_verify::pipeline::Executor;

use super::seams::{KernelJob, KernelRun, Kernels, Read};

/// How a counted kernel's export input runs as a one-shot command.
pub trait ExportInput: Send + Sync {
    /// The command of `kernel` for `read`'s canonical export under `request`, with `cpu` of CPU
    /// (`qed-verify export-check --cpu-seconds` on `feat/kernel-export-input`), writing what it
    /// reads in `dir`, the step's own directory in the run's; or why there is none.
    fn command(
        &self,
        kernel: &KernelSpec,
        request: &Request,
        read: &Read,
        cpu: Duration,
        dir: &Path,
    ) -> Result<Command, String>;
}

/// Production's export input until the kernels' export input lands (ADR 0056, Work 4): none, so a
/// kernel step faults and says why.
pub struct NoExportInput;

impl ExportInput for NoExportInput {
    fn command(
        &self,
        kernel: &KernelSpec,
        _: &Request,
        _: &Read,
        _: Duration,
        _: &Path,
    ) -> Result<Command, String> {
        Err(format!(
            "kernel:{} has no export input in this build (ADR 0056, Work 4)",
            kernel.name
        ))
    }
}

/// The counted kernels of each environment, run as step pods.
pub struct StepKernels {
    pub executor: Arc<dyn Executor>,
    /// Each environment's counted kernels.
    pub kernels: BTreeMap<String, Vec<KernelSpec>>,
    pub input: Arc<dyn ExportInput>,
}

impl StepKernels {
    async fn one(&self, job: &KernelJob<'_>, idx: u32, kernel: &KernelSpec) -> KernelRun {
        let name = format!("kernel:{}", kernel.name);
        let started_at = now();
        let dir = job.work.join(format!("kernel-{}", kernel.name));
        let command = std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not make {}: {e}", dir.display()))
            .and_then(|()| {
                let cpu = Duration::from_secs(job.limit.cpu_secs());
                self.input.command(kernel, job.request, job.read, cpu, &dir)
            });
        let mut cmd = match command {
            Ok(cmd) => cmd,
            Err(reason) => {
                job.observer
                    .step_started(idx, &name, StepKind::Kernel, &[])
                    .await;
                let run = faulted(idx, &name, &started_at, reason);
                job.observer.step_finished(&run.step).await;
                return run;
            }
        };
        cmd.timeout = Duration::from_secs(job.limit.cpu_secs());
        job.observer
            .step_started(idx, &name, StepKind::Kernel, &cmd.argv)
            .await;
        let (log, mut lines) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
        let observer = job.observer;
        let drain = async move {
            while let Some(chunk) = lines.recv().await {
                observer.step_log(idx, &chunk).await;
            }
        };
        let argv = cmd.argv.clone();
        let (outcome, ()) = tokio::join!(self.executor.run(cmd, log), drain);
        let finished_at = now();
        let (ended, reason, step) = match outcome {
            Ok(o) => {
                let fault = o.sandbox_error.is_some() || o.out_of_memory.is_some();
                let ended = Ended {
                    exit_code: if o.signal.is_some() {
                        None
                    } else {
                        o.exit_code
                    },
                    cpu_ms: o.cpu_ms,
                    timed_out: o.timed_out,
                    fault,
                };
                let reason = o
                    .sandbox_error
                    .clone()
                    .or_else(|| {
                        o.out_of_memory
                            .map(|b| format!("used all of its {b} bytes of memory"))
                    })
                    .unwrap_or_default();
                let step = StepRecord {
                    idx,
                    name: name.clone(),
                    kind: StepKind::Kernel,
                    command: argv,
                    image: self.executor.image(),
                    sandbox: self.executor.sandbox(),
                    started_at,
                    finished_at,
                    wall_ms: o.wall_ms,
                    cpu_ms: o.cpu_ms,
                    peak_memory_bytes: o.peak_memory_bytes,
                    exit_code: o.exit_code,
                    signal: o.signal,
                    verdict: StepVerdict::Fault,
                    counts: true,
                    reason: String::new(),
                    log: None,
                    outputs: outputs(kernel),
                };
                (ended, reason, step)
            }
            Err(error) => {
                let run = faulted(idx, &name, &started_at, format!("{error:#}"));
                (run.ended, run.step.reason.clone(), run.step)
            }
        };
        let mut step = step;
        step.reason = reason;
        let run = KernelRun {
            step,
            ended,
            slot: None,
            finalize: None,
        };
        job.observer.step_finished(&run.step).await;
        run
    }
}

#[async_trait]
impl Kernels for StepKernels {
    async fn ready(&self, _: &Request) -> bool {
        true
    }

    async fn run(&self, job: KernelJob<'_>) -> Vec<KernelRun> {
        let Some(kernels) = self.kernels.get(&job.request.environment) else {
            return Vec::new();
        };
        let runs = kernels
            .iter()
            .enumerate()
            .map(|(i, k)| self.one(&job, job.first_idx + i as u32, k));
        futures::future::join_all(runs).await
    }

    async fn finish(&self, work: &Path) {
        self.executor.finish(work).await;
    }
}

/// The counted kernels of an environment: those whose verdict decides a run.
pub fn counted(kernels: &[KernelSpec]) -> Vec<KernelSpec> {
    kernels.iter().filter(|k| k.counts).cloned().collect()
}

fn outputs(kernel: &KernelSpec) -> BTreeMap<String, serde_json::Value> {
    BTreeMap::from([
        ("version".into(), kernel.version.clone().into()),
        ("from".into(), kernel.from.clone().into()),
    ])
}

fn faulted(idx: u32, name: &str, started_at: &str, reason: String) -> KernelRun {
    KernelRun {
        step: StepRecord {
            idx,
            name: name.to_string(),
            kind: StepKind::Kernel,
            command: Vec::new(),
            image: String::new(),
            sandbox: String::new(),
            started_at: started_at.to_string(),
            finished_at: now(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: None,
            signal: None,
            verdict: StepVerdict::Fault,
            counts: true,
            reason,
            log: None,
            outputs: BTreeMap::new(),
        },
        ended: Ended {
            fault: true,
            ..Ended::default()
        },
        slot: None,
        finalize: None,
    }
}

/// RFC 3339, UTC, seconds, as step records have it.
pub(crate) fn now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_run::tests::{read_of, request_in};
    use qed_verify::local::Outcome;
    use qed_verify::pipeline::NoObserver;
    use std::sync::Mutex;

    /// Runs nothing: answers each command by the first word of its argv.
    struct Scripted(Mutex<Vec<Command>>);

    #[async_trait]
    impl Executor for Scripted {
        async fn run(
            &self,
            cmd: Command,
            log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<Outcome> {
            let _ = log.send(b"checked\n".to_vec()).await;
            self.0.lock().unwrap().push(cmd.clone());
            match cmd.argv[0].as_str() {
                "accept" => Ok(Outcome {
                    exit_code: Some(0),
                    cpu_ms: 1200,
                    wall_ms: 1300,
                    ..Outcome::default()
                }),
                "reject" => Ok(Outcome {
                    exit_code: Some(1),
                    cpu_ms: 900,
                    ..Outcome::default()
                }),
                "slow" => Ok(Outcome {
                    exit_code: None,
                    signal: Some(9),
                    timed_out: true,
                    cpu_ms: 30_000,
                    ..Outcome::default()
                }),
                "oom" => Ok(Outcome {
                    exit_code: None,
                    signal: Some(9),
                    out_of_memory: Some(1 << 30),
                    ..Outcome::default()
                }),
                _ => anyhow::bail!("the cluster said no"),
            }
        }
        fn sandbox(&self) -> String {
            "test".into()
        }
        fn image(&self) -> String {
            "local:test".into()
        }
        fn host(&self) -> String {
            "test".into()
        }
    }

    struct ByName;

    impl ExportInput for ByName {
        fn command(
            &self,
            k: &KernelSpec,
            _: &Request,
            read: &Read,
            cpu: Duration,
            dir: &Path,
        ) -> Result<Command, String> {
            assert_eq!(cpu, Duration::from_secs(30));
            if k.name == "missing" {
                return Err("no export input".into());
            }
            Ok(Command {
                argv: vec![k.argv[0].clone(), read.canonical.display().to_string()],
                cwd: dir.to_path_buf(),
                ..Command::default()
            })
        }
    }

    fn kernel(name: &str, bin: &str) -> KernelSpec {
        serde_json::from_value(serde_json::json!({
            "name": name, "input": "export", "argv": [bin], "from": "test", "version": "1",
            "counts": true, "note": ""
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn each_counted_kernel_runs_once_with_the_limit_as_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted(Mutex::new(Vec::new())));
        let request = request_in("v4.33.1-fc-9097e2f9");
        let steps = StepKernels {
            executor: executor.clone(),
            kernels: BTreeMap::from([(
                request.environment.clone(),
                vec![
                    kernel("a", "accept"),
                    kernel("b", "reject"),
                    kernel("c", "slow"),
                    kernel("d", "oom"),
                    kernel("e", "error"),
                    kernel("missing", "accept"),
                ],
            )]),
            input: Arc::new(ByName),
        };
        let read = read_of(dir.path());
        let runs = steps
            .run(KernelJob {
                request: &request,
                read: &read,
                limit: qed_core::export_check::rules::Limit::Check,
                work: dir.path(),
                first_idx: 1,
                observer: &NoObserver,
                fence: None,
            })
            .await;
        let ends: Vec<_> = runs
            .iter()
            .map(|r| (r.step.name.as_str(), r.step.idx, r.ended))
            .collect();
        assert_eq!(ends.len(), 6);
        assert_eq!(ends[0].0, "kernel:a");
        assert_eq!(ends[0].1, 1);
        assert_eq!(ends[0].2.exit_code, Some(0));
        assert_eq!(ends[1].2.exit_code, Some(1));
        assert!(ends[2].2.timed_out && ends[2].2.exit_code.is_none());
        assert!(ends[3].2.fault, "a memory kill is no verdict");
        assert!(ends[4].2.fault, "an executor error is no verdict");
        assert!(ends[5].2.fault);
        assert_eq!(runs[5].step.reason, "no export input");
        let ran = executor.0.lock().unwrap().clone();
        assert_eq!(ran.len(), 5);
        assert!(ran.iter().all(|c| c.timeout == Duration::from_secs(30)));
        // An environment without counted kernels runs nothing.
        let other = request_in("v4.36.0-core");
        assert!(
            steps
                .run(KernelJob {
                    request: &other,
                    read: &read,
                    limit: qed_core::export_check::rules::Limit::Step,
                    work: dir.path(),
                    first_idx: 1,
                    observer: &NoObserver,
                    fence: None,
                })
                .await
                .is_empty()
        );
    }
}
