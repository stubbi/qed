//! One batch of a pair group in one pod (ADR 0046, decision 3).
//!
//! A batch holds at most one command of each member of a group, each under the member's own
//! `m<k>` of the group's run directory. One `collect` Job copies onto the volume what the members
//! read, with the plan. One batch Job runs `qed-verify batch`, which runs the members one after
//! another, each in a bubblewrap sandbox of its own inside the pod's gVisor sandbox. One `collect`
//! Job copies back what the members wrote, the report and the members' logs. A member's outcome is
//! its entry in the report, read only when the pod's own exit code, from the API server, is 0 and
//! the report is for this plan and this sandbox, with a log that matches it. Anything else gives no
//! member an outcome, and the group runs each pair again alone.
//!
//! At most one batch pod of a group runs on its volume at a time. The supervisor checks a member's
//! free space before it starts and after an unsuccessful end, and a full volume is no verdict; that
//! holds only while no other submitted code writes the volume. Members of one pod run one after
//! another, and the run's batch pods take turns. A turn ends when the worker saw the pod's container
//! end; after a pod whose end it did not see, the group starts no other batch pod.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use qed_verify::batch::{self, Plan, PlannedCommand, Reserve};
use qed_verify::group::BatchCommand;
use qed_verify::local::{self, Command, LOG_QUEUE_CHUNKS, Outcome, Sandbox};
use qed_verify::telemetry::{KubernetesAttemptTiming, StagingPhase};
use qed_verify::transfer;
use tokio::sync::mpsc::{Sender, channel};

use super::spec::{self, BATCH_DIR, BatchMember};
use super::stage_timing::StageMeasurement;
use super::{
    KubeExecutor, RunPolicy, StagingCause, elapsed_ms, places, short, stage_codec, staging_failure,
};

/// What each filesystem a member writes must have free before it starts, and below which its
/// unsuccessful end is a fault: more than one step of a pair writes, an export of 70 to 83 MB
/// included, and a full volume is no verdict.
pub(super) const RESERVE: Reserve = Reserve {
    bytes: 1 << 30,
    inodes: 10_000,
};

/// What the supervisor may take for a member beyond its limit: its sandbox's start, the wait for
/// its output to close (at most 5 s) and its log.
pub(super) const MEMBER_SLACK: Duration = Duration::from_secs(15);

/// The part of a supervisor's own output kept for the reason a batch pod failed.
const SUPERVISOR_LOG_CAP: usize = 16 << 10;

/// What a batch pod gave its members: each member's outcome, and its log file on the worker.
struct Ran {
    outcomes: Vec<Outcome>,
    logs: Vec<PathBuf>,
}

/// Why a batch gave its members no outcome: the error, and its cause for
/// `qed_pair_group_batch_failures_total` (`metrics::BATCH_FAILURE_CAUSES`).
struct Failed {
    cause: &'static str,
    error: anyhow::Error,
}

fn failed(cause: &'static str) -> impl FnOnce(anyhow::Error) -> Failed {
    move |error| Failed { cause, error }
}

/// A batch pod whose end the worker did not see, and so may still run on the group's volume.
pub(super) struct LostPod {
    why: String,
    /// The refusal for room that lost it, if one did: the later batches wait for room as well.
    no_room: Option<crate::room::NoRoom>,
}

/// Refuse a batch of `run` while an earlier batch pod of it may still run on its volume. A
/// member's free space holds only while no other submitted code writes the volume, and such a pod
/// may run until its deadline.
fn after_lost(run: &super::Run) -> anyhow::Result<()> {
    let lost = run.batch_pod_lost.lock().unwrap_or_else(|e| e.into_inner());
    match lost.as_ref() {
        None => Ok(()),
        Some(LostPod {
            no_room: Some(refusal),
            ..
        }) => Err(refusal.clone().into()),
        Some(LostPod { why, .. }) => anyhow::bail!(
            "an earlier batch pod of this group may still run on the group's volume ({why}); no \
             batch pod starts beside it, and the members run alone"
        ),
    }
}

/// What the worker's log says of a batch, learned as it runs.
#[derive(Default)]
struct Seen {
    run: String,
    job: String,
    pod_wait_ms: Option<u64>,
    /// The batch's own directory in the run's directory on the worker, removed when it ends.
    local_dir: Option<PathBuf>,
}

/// A batch as the worker planned it, before any Job.
struct Prepared {
    dir: PathBuf,
    members: Vec<Planned>,
    plan: Plan,
    plan_bytes: Vec<u8>,
    plan_sha256: String,
    /// What the pod requests: its largest member's memory.
    memory: u64,
}

impl KubeExecutor {
    /// Run `batch` in one pod. The outcomes follow the commands' order; each member's log goes to
    /// its own channel once its outcome is known to be its own.
    pub(super) async fn run_shared(
        &self,
        batch: Vec<BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        let n = batch.len();
        let id = batch.first().map(|c| c.batch.clone()).unwrap_or_default();
        let (cmds, logs): (Vec<Command>, Vec<Sender<Vec<u8>>>) =
            batch.into_iter().map(|c| (c.cmd, c.log)).unzip();
        let started = Instant::now();
        let mut timing = KubernetesAttemptTiming::default();
        let mut seen = Seen::default();
        let result = match self.prepare(&cmds).map_err(failed("plan")) {
            Ok(prepared) => {
                timing.memory_limit_bytes = prepared.memory;
                self.on_volume(&prepared, &mut timing, &mut seen).await
            }
            Err(failed) => Err(failed),
        };
        timing.total_elapsed_ms = elapsed_ms(started);
        // The batch's phases are measured for the batch, not for a member: a member's record never
        // carries what the other members' files weigh.
        tracing::info!(
            batch = %id,
            run = %seen.run,
            job = %seen.job,
            members = n,
            ok = result.is_ok(),
            pod_wait_ms = seen.pod_wait_ms,
            timing = %serde_json::to_string(&timing).unwrap_or_default(),
            "batch pod"
        );
        let outcomes = match result {
            Ok(ran) => {
                let mut outcomes = Vec::with_capacity(n);
                for ((outcome, log), tx) in ran.outcomes.into_iter().zip(ran.logs).zip(logs) {
                    if let Err(error) = forward(&log, &tx).await {
                        tracing::warn!(batch = %id, %error, "a member's log from its batch pod could not be read");
                    }
                    outcomes.push(Ok(outcome));
                }
                outcomes
            }
            Err(Failed { cause, error }) => {
                // A refusal for room is no failure of the batch: its members wait for room.
                if crate::room::no_room(&error).is_none() {
                    crate::metrics::pair_group_batch_failed(cause);
                }
                tracing::warn!(
                    batch = %id,
                    run = %seen.run,
                    job = %seen.job,
                    members = n,
                    cause,
                    error = %format!("{error:#}"),
                    "a batch pod gave its members no outcome"
                );
                (0..n).map(|_| Err(same_error(&error))).collect()
            }
        };
        if let Some(dir) = seen.local_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        outcomes
    }

    /// The batch's plan, refused before any Job when its members cannot share a pod.
    fn prepare(&self, cmds: &[Command]) -> anyhow::Result<Prepared> {
        let first = cmds
            .first()
            .ok_or_else(|| anyhow::anyhow!("a batch has no command"))?;
        let dir = spec::run_dir(&self.settings.work_root, first).ok_or_else(|| {
            anyhow::anyhow!(
                "the step names no path under {}",
                self.settings.work_root.display()
            )
        })?;
        let members = self.plan(&dir, cmds)?;
        let plan = Plan::new(members.iter().map(|m| m.planned.clone()).collect());
        let (plan_bytes, plan_sha256) = plan.to_bytes()?;
        // The supervisor refuses a plan in which a member could see another's paths. So does the
        // worker, before such a plan costs a pod.
        Plan::parse(&plan_bytes)?;
        let mut memory = 0;
        for c in cmds {
            memory = memory.max(self.settings.step_memory_of(c)?);
        }
        Ok(Prepared {
            dir,
            members,
            plan,
            plan_bytes,
            plan_sha256,
            memory,
        })
    }

    /// Copy the batch onto the volume, run its pod, copy it back and read the report.
    async fn on_volume(
        &self,
        prepared: &Prepared,
        timing: &mut KubernetesAttemptTiming,
        seen: &mut Seen,
    ) -> Result<Ran, Failed> {
        let Prepared {
            dir,
            members: planned,
            plan,
            plan_bytes,
            plan_sha256,
            memory,
        } = prepared;
        let codec = stage_codec::choose(
            self.settings.stage_codec,
            self.settings.stage_codec_canary,
            false,
        )
        .map_err(failed("plan"))?;
        let start = Instant::now();
        let run = self
            .volume_of(dir, codec, false, &RunPolicy::default())
            .await;
        timing.volume_elapsed_ms = Some(elapsed_ms(start));
        let run = run.map_err(failed("copy_in"))?;
        seen.run = run.id.clone();
        after_lost(&run).map_err(failed("lost"))?;
        let seq = {
            let mut vol = run.volume.lock().await;
            vol.seq += 1;
            vol.seq
        };
        let batch_rel = spec::batch_dir(seq);
        let local_batch = dir.join(&batch_rel);
        seen.local_dir = Some(local_batch.clone());
        let made = || -> std::io::Result<()> {
            std::fs::create_dir_all(local_batch.join("report"))?;
            for k in 0..planned.len() {
                std::fs::create_dir_all(local_batch.join(format!("m{k}")))?;
            }
            std::fs::write(local_batch.join("plan.json"), plan_bytes)
        };
        made().map_err(|e| failed("copy_in")(e.into()))?;

        let mut reads = BTreeSet::new();
        let mut writes = BTreeSet::new();
        for m in planned {
            for mount in &m.member.mounts {
                if mount.writable {
                    writes.insert(mount.sub.clone());
                } else {
                    reads.insert(mount.sub.clone());
                }
            }
            writes.extend(m.stdout_rel.iter().cloned());
        }
        writes.insert(batch_rel.clone());
        let staged_paths: Vec<String> = planned
            .iter()
            .flat_map(|m| m.member.mounts.iter().map(|mount| mount.sub.clone()))
            .chain(std::iter::once(batch_rel.clone()))
            .collect();
        let writes: Vec<String> = writes.into_iter().collect();

        // The run's share of memory, then the paths, as for a step.
        let start = Instant::now();
        let reservation = spec::reservation(*memory).map_err(failed("plan"))?;
        let _memory = run.steps.memory(reservation).await;
        timing.memory_wait_ms = Some(elapsed_ms(start));
        let start = Instant::now();
        let claimed = run
            .steps
            .claim(reads.into_iter().collect(), writes.clone())
            .await;
        timing.path_wait_ms = Some(elapsed_ms(start));

        let mut measurement = StageMeasurement::new(StagingPhase::In);
        let staged = self
            .stage_in(
                dir,
                &run,
                &claimed,
                seq,
                &staged_paths,
                &[],
                false,
                false,
                None,
                &mut timing.first_warm_placement,
                &mut measurement,
            )
            .await;
        let phase = measurement.finish();
        staging_failure(phase.phase, &staged);
        timing.stage_in_elapsed_ms = Some(phase.elapsed_ms);
        timing.staging.push(phase);
        match staged.map_err(failed("copy_in"))? {
            Ok(size) => timing.add_stage_in_archive(size),
            Err(why) => {
                return Err(failed("copy_in")(anyhow::anyhow!(
                    "the batch's inputs could not be copied to its volume: {why}"
                )));
            }
        }
        claimed.staged();

        let seconds = supervisor_seconds(planned.iter().map(|m| m.member.cmd.timeout));
        let members: Vec<BatchMember> = planned
            .iter()
            .map(|m| BatchMember {
                cmd: m.member.cmd.clone(),
                mounts: m.member.mounts.clone(),
            })
            .collect();
        let name = format!("qed-{}-{seq:04}-batch", short(&run.id));
        seen.job = name.clone();
        let job = spec::batch_job(
            &self.settings,
            &name,
            &run.id,
            &run.claim,
            seq,
            &members,
            plan_sha256,
            seconds,
            *memory,
        )
        .map_err(failed("plan"))?;
        let wait = spec::batch_pod_deadline(seconds) + Duration::from_secs(900);
        // One batch pod of the run at a time: a member's free space holds only while no other
        // submitted code writes the volume. The copies to and from the volume are QED's own and
        // may run beside another pod.
        let start = Instant::now();
        let pod_turn = run.batch_pod.lock().await;
        seen.pod_wait_ms = Some(elapsed_ms(start));
        after_lost(&run).map_err(failed("lost"))?;
        let (tx, mut rx) = channel(LOG_QUEUE_CHUNKS);
        let run_ref = &run;
        let timing_ref = &mut *timing;
        let ran = async move {
            let ran = self
                .run_on_volume(run_ref, job, wait, &tx, timing_ref, None)
                .await;
            drop(tx);
            ran
        };
        let mut supervisor = Vec::new();
        let drain = async {
            while let Some(chunk) = rx.recv().await {
                let room = SUPERVISOR_LOG_CAP.saturating_sub(supervisor.len());
                supervisor.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
        };
        let (outcome, ()) = tokio::join!(ran, drain);
        // The turn ends with the pod only when the worker saw its container end. Otherwise the
        // pod may run until its deadline, and the group starts no other batch pod.
        let ended = matches!(&outcome, Ok(o) if o.exit_code.is_some() || o.signal.is_some());
        if !ended {
            let lost = match &outcome {
                Err(e) => LostPod {
                    why: format!("{name}: {e:#}"),
                    no_room: crate::room::no_room(e).cloned(),
                },
                Ok(o) => LostPod {
                    why: format!("{name}: {}", pod_failure(o)),
                    no_room: None,
                },
            };
            *run.batch_pod_lost.lock().unwrap_or_else(|e| e.into_inner()) = Some(lost);
        }
        drop(pod_turn);
        let outcome = outcome.map_err(failed("pod"))?;
        timing.api_wait_elapsed_ms = Some(outcome.wall_ms);
        timing.container_wall_ms = outcome.container_wall_ms;
        timing.pod_timing = outcome.kubernetes_pod_timing.clone();
        timing.job_exit_code = outcome.exit_code;
        timing.job_signal = outcome.signal;
        timing.job_timed_out = Some(outcome.timed_out);
        timing.job_out_of_memory = Some(outcome.out_of_memory.is_some());
        if !outcome.ok() {
            return Err(failed("pod")(anyhow::anyhow!(
                "the batch pod did not succeed ({}): {}",
                pod_failure(&outcome),
                String::from_utf8_lossy(&supervisor).trim()
            )));
        }

        // One copy back for the batch: what the members wrote, each member's standard output
        // moved from the batch's directory to where its step expects it, the report and the logs.
        let place: Vec<(String, String)> = planned
            .iter()
            .enumerate()
            .filter_map(|(k, m)| {
                m.stdout_rel
                    .clone()
                    .map(|to| (format!("{batch_rel}/m{k}/stdout"), to))
            })
            .collect();
        let max_file_bytes = if planned.iter().any(|m| m.member.cmd.max_file_bytes == 0) {
            0
        } else {
            planned
                .iter()
                .map(|m| m.member.cmd.max_file_bytes)
                .max()
                .unwrap_or(0)
        };
        let mut measurement = StageMeasurement::new(StagingPhase::Out);
        let staged = self
            .stage_out(
                dir,
                &run,
                seq,
                &writes,
                place,
                max_file_bytes,
                &mut timing.first_warm_placement,
                &mut measurement,
            )
            .await;
        let phase = measurement.finish();
        staging_failure(phase.phase, &staged);
        timing.stage_out_elapsed_ms = Some(phase.elapsed_ms);
        timing.staging.push(phase);
        let special = match staged.map_err(failed("copy_out"))? {
            Ok(copied) => {
                timing.stage_out_archive = Some(copied.size);
                copied
                    .special
                    .iter()
                    .map(|rel| dir.join(rel))
                    .collect::<Vec<_>>()
            }
            Err(why) => {
                let cause = match why.cause {
                    StagingCause::Outputs => "outputs",
                    _ => "copy_out",
                };
                return Err(failed(cause)(anyhow::anyhow!(
                    "what the batch's members wrote, its report and its logs could not be copied \
                     back: {why}"
                )));
            }
        };

        let report_dir = local_batch.join("report");
        let read = || -> anyhow::Result<Ran> {
            let bytes = local::read_capped(
                &report_dir.join(batch::REPORT_FILE),
                batch::MAX_REPORT_BYTES as u64 + 1,
            )
            .map_err(|e| anyhow::anyhow!("the batch pod left no report: {e}"))?;
            let report = batch::read_report(&bytes, plan, plan_sha256, Sandbox::Nested)?;
            let mut outcomes = Vec::with_capacity(report.members.len());
            let mut logs = Vec::with_capacity(report.members.len());
            for (m, member) in report.members.iter().zip(planned) {
                let path = batch::log_path(&report_dir, m.position);
                let log =
                    local::read_capped(&path, batch::MAX_MEMBER_LOG_BYTES + 1).map_err(|e| {
                        anyhow::anyhow!("member {}'s log cannot be read: {e}", m.position)
                    })?;
                batch::check_log(m, &log)?;
                let writes = member.writes();
                outcomes.push(Outcome {
                    special_files: special
                        .iter()
                        .filter(|p| writes.iter().any(|w| p.starts_with(w)))
                        .cloned()
                        .collect(),
                    ..m.outcome()
                });
                logs.push(path);
            }
            Ok(Ran { outcomes, logs })
        };
        read().map_err(failed("report"))
    }

    /// Each member's command as the batch pod runs it, with its mounts. A member's limit is the
    /// lesser of its own and `QED_PAIR_GROUP_STEP_SECS`, and its standard output goes to its own
    /// file in [`BATCH_DIR`]. A prepared copy is dropped: it only copies a pair's first inputs
    /// sooner, and the batch copies every member's inputs at once. The members share one pod, so
    /// they share its network and admission class, its memory class and its environment image.
    fn plan(&self, dir: &Path, cmds: &[Command]) -> anyhow::Result<Vec<Planned>> {
        let first = &cmds[0];
        let environment = spec::step_environment(&self.settings, first)?;
        let hide = [dir.to_path_buf(), PathBuf::from(BATCH_DIR)];
        let mut planned: Vec<Planned> = Vec::with_capacity(cmds.len());
        for (k, cmd) in cmds.iter().enumerate() {
            anyhow::ensure!(
                spec::run_dir(&self.settings.work_root, cmd).as_deref() == Some(dir),
                "the members of a batch are of one group run"
            );
            anyhow::ensure!(
                cmd.stage == first.stage && cmd.memory.is_some() == first.memory.is_some(),
                "the members of a batch share one pod class"
            );
            anyhow::ensure!(
                spec::step_environment(&self.settings, cmd)? == environment,
                "the members of a batch read one environment"
            );
            let mut c = Command {
                prestage: None,
                timeout: cmd.timeout.min(self.settings.batch_step),
                ..cmd.clone()
            };
            let mounts = spec::mounts(dir, &c)?;
            anyhow::ensure!(
                mounts.iter().all(|m| !m.sub.is_empty()),
                "a step may not mount the whole run directory; name the paths it reads and writes"
            );
            let stdout_rel = match &cmd.stdout_to {
                Some(out) => Some(transfer::rel_under(dir, out).ok_or_else(|| {
                    anyhow::anyhow!("standard output goes to {}, outside the run", out.display())
                })?),
                None => None,
            };
            if stdout_rel.is_some() {
                c.stdout_to = Some(Path::new(BATCH_DIR).join(format!("m{k}")).join("stdout"));
            }
            let member = PlannedCommand::of(&c, RESERVE, &hide)?;
            let paths: Vec<&str> = mounts
                .iter()
                .map(|m| m.sub.as_str())
                .chain(stdout_rel.as_deref())
                .collect();
            for (j, other) in planned.iter().enumerate() {
                for theirs in other.paths() {
                    anyhow::ensure!(
                        !paths.iter().any(|p| places::overlaps(p, theirs)),
                        "members {j} and {k} of a batch both use {theirs}"
                    );
                }
            }
            planned.push(Planned {
                member: BatchMember { cmd: c, mounts },
                stdout_rel,
                planned: member,
                stdout_to: cmd.stdout_to.clone(),
            });
        }
        Ok(planned)
    }
}

/// One member of a batch as the worker planned it.
struct Planned {
    member: BatchMember,
    /// Where the member's step expects its standard output, relative to the run, and as a path.
    stdout_rel: Option<String>,
    stdout_to: Option<PathBuf>,
    planned: PlannedCommand,
}

impl Planned {
    /// The member's paths on the volume.
    fn paths(&self) -> impl Iterator<Item = &str> {
        self.member
            .mounts
            .iter()
            .map(|m| m.sub.as_str())
            .chain(self.stdout_rel.as_deref())
    }

    /// Where the member writes, as the worker's paths.
    fn writes(&self) -> Vec<PathBuf> {
        self.member
            .mounts
            .iter()
            .filter(|m| m.writable)
            .map(|m| m.path.clone())
            .chain(self.stdout_to.iter().cloned())
            .collect()
    }
}

/// What the supervisor may take: each member's limit and its slack.
pub(super) fn supervisor_seconds(limits: impl Iterator<Item = Duration>) -> u64 {
    limits
        .map(|t| (t + MEMBER_SLACK).as_millis().div_ceil(1000) as u64)
        .sum()
}

fn pod_failure(o: &Outcome) -> String {
    if o.timed_out {
        "it did not finish in time".into()
    } else if let Some(bytes) = o.out_of_memory {
        format!("it used all of its {} MiB", bytes >> 20)
    } else if let Some(why) = &o.sandbox_error {
        why.clone()
    } else if let Some(signal) = o.signal {
        format!("signal {signal}")
    } else {
        format!("exit {:?}", o.exit_code)
    }
}

/// The batch's error for one member. A refusal for room stays one, so that the worker waits for
/// room instead of counting a fault.
fn same_error(e: &anyhow::Error) -> anyhow::Error {
    match crate::room::no_room(e) {
        Some(refusal) => refusal.clone().into(),
        None => anyhow::anyhow!("{e:#}"),
    }
}

/// Send the member's log file to its channel, in chunks as a step's log arrives.
async fn forward(path: &Path, tx: &Sender<Vec<u8>>) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 || tx.send(buf[..n].to_vec()).await.is_err() {
            return Ok(());
        }
    }
}
