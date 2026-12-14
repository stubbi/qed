//! Pairs verified in a group (ADR 0046). Each member runs the pair pipeline unchanged, with its own
//! context, record and attestation; the members' commands reach the real executor in batches.
//!
//! A batch holds at most one command of each member, all of one [`Stage`] and one memory class, so
//! a member's two counted kernels never share one. A batch starts when every member still running
//! has a command in it; when every member still running waits for some batch and no member has
//! sent a command for the group's settling time, so that none is about to add one; or when the
//! group's window has passed since its first command. The window bounds every wait: a member that
//! takes another branch of the step graph only makes batches smaller.
//!
//! When a batch whose commands share a sandbox gives a member's command no outcome of its own, the
//! member sends nothing more to batches and its run counts for nothing: [`run_pair_group`] answers
//! [`MemberRun::RunAlone`], and the caller runs the pair again alone, in a run and a work
//! directory of its own. The run alone starts from nothing the batch left behind. The group tells
//! the caller at once ([`SentAlone`]), so that the pair need not wait for the other members.
//!
//! A shared batch's member logs are held on disk until each outcome is known to be the member's
//! own. Each member holds at most an equal slice of the group's share of held bytes, across its
//! batches in flight. A log that would pass the member's slice cannot be held, and that member
//! runs alone; no member's logs can send another member alone.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::mpsc::Sender;
use tokio::sync::oneshot;

use crate::local::{Command, Outcome, Stage};
use crate::pipeline::{Context, Executor, RunOutput, run_pair};
use crate::spec::PairSpec;

/// Which batch of a group ran a command, recorded in its step as `outputs.batch`. It names no
/// other member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchPlacement {
    /// A random id, the same for every command of the batch.
    pub id: String,
    pub members: usize,
    pub position: usize,
    /// The sandbox the command ran in, which the step records as its `sandbox`.
    #[serde(skip)]
    pub sandbox: String,
}

/// A shared batch's log of one member, held on disk until the batch says whether the outcome is the
/// member's own. A batch pod's member log is at most `batch::MAX_MEMBER_LOG_BYTES`.
const HELD_LOG_BYTES: usize = 2 * crate::batch::MAX_MEMBER_LOG_BYTES as usize;

/// Told when a batch that shares a sandbox sends a member to run alone, before the member's
/// command is answered (ADR 0046, decision 5). The worker puts the member back in the queue then,
/// while the other members go on.
pub trait SentAlone: Send + Sync {
    /// The batch gave member `position`'s command no outcome of its own, for `why`. `error` is
    /// the batch's error when it gave the command no outcome at all. Called for each such
    /// command, so possibly more than once for one member. It runs on the group's task and must
    /// not block.
    fn sent_alone(&self, position: usize, why: &str, error: Option<&anyhow::Error>);
}

/// What a group gives one member.
pub enum MemberRun {
    /// The member's run, as `run_pair` gave it.
    Ran(Box<anyhow::Result<RunOutput>>),
    /// A batch gave one of the member's commands no outcome of its own, for this reason. The run
    /// counts for nothing: the pair must run again alone, in a run and a work directory of its
    /// own, so that it gets what a pair alone gets.
    RunAlone(String),
}

/// Why a member's outcome from a shared batch is not its own doing: the batch gave it none, it
/// did not start, its sandbox could not run, it reached a limit shorter than its own, or the pod's
/// memory ran out. The pair then runs again alone, so that a group never leaves a member a fault,
/// counted or advisory, that the pair alone would not have (ADR 0046, decision 5).
fn not_its_own(timeout: Duration, outcome: &anyhow::Result<Outcome>) -> Option<String> {
    match outcome {
        Err(e) => Some(format!("the batch gave no outcome: {e}")),
        Ok(o) => {
            if let Some(why) = &o.sandbox_error {
                Some(format!("its sandbox in the batch did not run: {why}"))
            } else if o.timed_out && Duration::from_millis(o.wall_ms) < timeout {
                Some("it reached the batch's time limit, which is shorter than its own".into())
            } else if o.out_of_memory.is_some() {
                Some("the batch ran out of memory".into())
            } else {
                None
            }
        }
    }
}

/// One member's command in a batch, with the channel its log goes to.
pub struct BatchCommand {
    pub cmd: Command,
    pub log: Sender<Vec<u8>>,
    /// The batch's id, as its steps record it in `outputs.batch`, for the executor's logs.
    pub batch: String,
}

/// Commands batch together only within one pod class: the same network and admission stage, and
/// either the full step memory or a measured request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    stage: Stage,
    sized: bool,
}

impl Key {
    fn of(cmd: &Command) -> Key {
        Key {
            stage: cmd.stage,
            sized: cmd.memory.is_some(),
        }
    }
}

struct Entry {
    member: usize,
    cmd: Command,
    log: Sender<Vec<u8>>,
    reply: oneshot::Sender<anyhow::Result<Outcome>>,
}

struct Pending {
    id: u64,
    key: Key,
    opened: Instant,
    entries: Vec<Entry>,
}

impl Pending {
    fn holds(&self, member: usize) -> bool {
        self.entries.iter().any(|e| e.member == member)
    }
}

struct State {
    active: Vec<bool>,
    /// Why a member must run alone, once a shared batch gave it no outcome of its own.
    alone: Vec<Option<String>>,
    pending: Vec<Pending>,
    next: u64,
    /// When a member last sent a command or left.
    last_event: Instant,
}

impl State {
    fn active(&self) -> Vec<usize> {
        (0..self.active.len()).filter(|&m| self.active[m]).collect()
    }

    /// The batches every member still running has a command in: none can join them.
    fn take_full(&mut self) -> Vec<Pending> {
        let active = self.active();
        let (full, waiting): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|p| active.iter().all(|&m| p.holds(m)));
        self.pending = waiting;
        full
    }

    /// Every pending batch, when every member still running waits in one of them and none has
    /// sent a command for `settle`.
    fn take_settled(&mut self, now: Instant, settle: Duration) -> Vec<Pending> {
        let all_waiting = self
            .active()
            .iter()
            .all(|&m| self.pending.iter().any(|p| p.holds(m)));
        if all_waiting && now >= self.last_event + settle {
            std::mem::take(&mut self.pending)
        } else {
            vec![]
        }
    }

    fn take(&mut self, id: u64) -> Option<Pending> {
        let i = self.pending.iter().position(|p| p.id == id)?;
        Some(self.pending.remove(i))
    }

    /// Member `member` must run alone: it is no longer waited for, and its commands that wait in
    /// a batch leave it. Returns their replies.
    fn run_alone(
        &mut self,
        member: usize,
        why: String,
    ) -> Vec<oneshot::Sender<anyhow::Result<Outcome>>> {
        if let Some(a) = self.active.get_mut(member) {
            *a = false;
        }
        if let Some(slot) = self.alone.get_mut(member) {
            slot.get_or_insert(why);
        }
        self.last_event = Instant::now();
        let mut replies = Vec::new();
        for p in &mut self.pending {
            let (gone, kept) = std::mem::take(&mut p.entries)
                .into_iter()
                .partition(|e| e.member == member);
            p.entries = kept;
            replies.extend(gone.into_iter().map(|e: Entry| e.reply));
        }
        self.pending.retain(|p| !p.entries.is_empty());
        replies
    }
}

fn runs_alone(why: &str) -> anyhow::Error {
    anyhow::anyhow!("{why}; the pair runs again alone")
}

/// The executor the members of one group share.
pub struct PairGroup<'a> {
    inner: &'a dyn Executor,
    window: Duration,
    settle: Duration,
    state: Mutex<State>,
    held: HeldBytes,
    sent_alone: Option<&'a dyn SentAlone>,
}

impl<'a> PairGroup<'a> {
    /// A group of `members` members, at least one. A batch waits at most `window` for more
    /// members, and starts early once every member waits and none has sent a command for
    /// `settle`. The members' logs of shared batches in flight hold at most `held_log_bytes` on
    /// disk together, each member an equal slice of it.
    pub fn new(
        inner: &'a dyn Executor,
        members: usize,
        window: Duration,
        settle: Duration,
        held_log_bytes: u64,
    ) -> PairGroup<'a> {
        PairGroup {
            inner,
            window,
            settle,
            state: Mutex::new(State {
                active: vec![true; members.max(1)],
                alone: vec![None; members.max(1)],
                pending: vec![],
                next: 0,
                last_event: Instant::now(),
            }),
            held: HeldBytes::new(held_log_bytes, members),
            sent_alone: None,
        }
    }

    /// Tell `to` at once whenever a shared batch sends a member to run alone.
    pub fn telling(mut self, to: &'a dyn SentAlone) -> PairGroup<'a> {
        self.sent_alone = Some(to);
        self
    }

    /// Member `position`'s executor: its context's executor in [`run_pair_group`].
    pub fn member(&self, position: usize) -> GroupMember<'_, 'a> {
        GroupMember {
            group: self,
            position,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn submit(
        &self,
        member: usize,
        cmd: Command,
        log: Sender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let (reply, mut answer) = oneshot::channel();
        let key = Key::of(&cmd);
        let (batch, full) = {
            let mut s = self.lock();
            if let Some(why) = s.alone.get(member).cloned().flatten() {
                return Err(runs_alone(&why));
            }
            let id = match s
                .pending
                .iter()
                .position(|p| p.key == key && !p.holds(member))
            {
                Some(i) => s.pending[i].id,
                None => {
                    let id = s.next;
                    s.next += 1;
                    s.pending.push(Pending {
                        id,
                        key,
                        opened: Instant::now(),
                        entries: vec![],
                    });
                    id
                }
            };
            if let Some(p) = s.pending.iter_mut().find(|p| p.id == id) {
                p.entries.push(Entry {
                    member,
                    cmd,
                    log,
                    reply,
                });
            }
            s.last_event = Instant::now();
            (id, s.take_full())
        };
        self.dispatch_all(full).await;
        self.wait(batch, &mut answer).await
    }

    /// Why member `position` must run alone, when a shared batch gave it no outcome of its own.
    pub fn runs_alone(&self, position: usize) -> Option<String> {
        self.lock().alone.get(position).cloned().flatten()
    }

    /// Wait for the answer to the member's command in batch `batch`, starting the batch when one
    /// of the rules says so.
    async fn wait(
        &self,
        batch: u64,
        answer: &mut oneshot::Receiver<anyhow::Result<Outcome>>,
    ) -> anyhow::Result<Outcome> {
        let ended = || {
            Err(anyhow::anyhow!(
                "the group's batch ended without an outcome"
            ))
        };
        loop {
            let wake = {
                let s = self.lock();
                s.pending.iter().find(|p| p.id == batch).map(|p| {
                    let now = Instant::now();
                    let settled = s.last_event + self.settle;
                    (p.opened + self.window).min(if settled > now {
                        settled
                    } else {
                        now + self.settle
                    })
                })
            };
            let Some(wake) = wake else {
                return answer.await.unwrap_or_else(|_| ended());
            };
            match tokio::time::timeout_at(wake.into(), &mut *answer).await {
                Ok(result) => return result.unwrap_or_else(|_| ended()),
                Err(_) => {
                    let due = {
                        let mut s = self.lock();
                        let now = Instant::now();
                        let late = s
                            .pending
                            .iter()
                            .find(|p| p.id == batch)
                            .is_some_and(|p| now >= p.opened + self.window);
                        if late {
                            s.take(batch).into_iter().collect()
                        } else {
                            s.take_settled(now, self.settle)
                        }
                    };
                    self.dispatch_all(due).await;
                }
            }
        }
    }

    /// Member `position`'s run has ended: it sends no more commands.
    pub async fn leave(&self, position: usize) {
        let ready = {
            let mut s = self.lock();
            if let Some(a) = s.active.get_mut(position) {
                *a = false;
            }
            s.last_event = Instant::now();
            s.take_full()
        };
        self.dispatch_all(ready).await;
    }

    async fn dispatch_all(&self, ready: Vec<Pending>) {
        futures::future::join_all(ready.into_iter().map(|p| self.dispatch(p))).await;
    }

    async fn dispatch(&self, batch: Pending) {
        let id = uuid::Uuid::new_v4().to_string();
        let size = batch.entries.len();
        let shared = self.inner.batches_share_a_sandbox();
        let placement = |position| BatchPlacement {
            id: id.clone(),
            members: size,
            position,
            sandbox: self.inner.batch_sandbox(),
        };
        if !shared {
            // Each command runs as `run` runs it: its outcome is its own and its log streams.
            let mut replies = Vec::with_capacity(size);
            let mut commands = Vec::with_capacity(size);
            for e in batch.entries {
                replies.push(e.reply);
                commands.push(BatchCommand {
                    cmd: e.cmd,
                    log: e.log,
                    batch: id.clone(),
                });
            }
            let mut outcomes = self.inner.run_batch(commands).await.into_iter();
            for (position, reply) in replies.into_iter().enumerate() {
                let outcome = outcomes.next().unwrap_or_else(fewer).map(|mut o| {
                    o.batch = Some(placement(position));
                    o
                });
                let _ = reply.send(outcome);
            }
            return;
        }
        // A shared batch's logs are held until each outcome is known to be the member's own, so
        // that a member whose run counts for nothing writes no step log.
        let mut members = Vec::with_capacity(size);
        let mut commands = Vec::with_capacity(size);
        let mut held = Vec::with_capacity(size);
        for e in batch.entries {
            let (tx, rx) = tokio::sync::mpsc::channel(crate::local::LOG_QUEUE_CHUNKS);
            members.push((e.member, e.cmd.timeout, e.log, e.reply));
            commands.push(BatchCommand {
                cmd: e.cmd,
                log: tx,
                batch: id.clone(),
            });
            held.push(hold(rx, &self.held, e.member));
        }
        let (outcomes, logs) = tokio::join!(
            self.inner.run_batch(commands),
            futures::future::join_all(held)
        );
        let mut outcomes = outcomes.into_iter();
        // Every member this batch sends alone is marked and told before any log is forwarded: a
        // forward can wait, and a stop during that wait would put an untold member back unmarked.
        let mut own = Vec::with_capacity(size);
        for (position, ((member, timeout, log, reply), held)) in
            members.into_iter().zip(logs).enumerate()
        {
            let outcome = outcomes.next().unwrap_or_else(fewer);
            let why = not_its_own(timeout, &outcome).or_else(|| {
                held.as_ref()
                    .err()
                    .map(|e| format!("its log from the batch could not be held: {e}"))
            });
            let Some(why) = why else {
                own.push((position, member, log, reply, held, outcome));
                continue;
            };
            let waiting = self.lock().run_alone(member, why.clone());
            if let Some(to) = self.sent_alone {
                to.sent_alone(member, &why, outcome.as_ref().err());
            }
            for r in waiting.into_iter().chain([reply]) {
                let _ = r.send(Err(runs_alone(&why)));
            }
        }
        for (position, member, log, reply, held, outcome) in own {
            // A batch beside this one may have sent the member to run alone meanwhile: its run
            // counts for nothing, so it gets neither this outcome nor this log.
            if let Some(why) = self.runs_alone(member) {
                let _ = reply.send(Err(runs_alone(&why)));
                continue;
            }
            if let Ok(held) = held
                && let Err(e) = held.forward(&log).await
            {
                tracing::warn!(error = %e, "a member's held log could not be read back");
            }
            let _ = reply.send(outcome.map(|mut o| {
                o.batch = Some(placement(position));
                o
            }));
        }
    }
}

fn fewer() -> anyhow::Result<Outcome> {
    Err(anyhow::anyhow!(
        "the executor returned fewer outcomes than the batch had commands"
    ))
}

/// The bytes a group's held logs take on disk. Each member holds at most an equal slice of the
/// group's share, across its batches in flight, so that only a member's own logs can send it
/// alone and the members together hold at most the share.
struct HeldBytes {
    slice: u64,
    used: Vec<AtomicU64>,
}

impl HeldBytes {
    fn new(share: u64, members: usize) -> HeldBytes {
        let members = members.max(1);
        HeldBytes {
            slice: share / members as u64,
            used: (0..members).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Take `n` bytes for `member`, if its slice leaves them.
    fn take(&self, member: usize, n: usize) -> bool {
        self.used.get(member).is_some_and(|used| {
            used.try_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                used.checked_add(n as u64)
                    .filter(|&total| total <= self.slice)
            })
            .is_ok()
        })
    }

    fn give_back(&self, member: usize, n: usize) {
        if let Some(used) = self.used.get(member) {
            used.fetch_sub(n as u64, Ordering::SeqCst);
        }
    }

    /// The bytes all members hold.
    #[cfg(test)]
    fn total(&self) -> u64 {
        self.used.iter().map(|u| u.load(Ordering::SeqCst)).sum()
    }
}

/// A member's log from a shared batch, held in an unnamed temporary file, so that a batch of many
/// members with long logs holds no more memory than one log's chunk in flight. Its bytes count
/// against the member's slice of the group's [`HeldBytes`] until it is dropped.
struct Held<'g> {
    file: tokio::fs::File,
    kept: usize,
    dropped: usize,
    bytes: &'g HeldBytes,
    member: usize,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.bytes.give_back(self.member, self.kept);
    }
}

/// Hold `member`'s log from a shared batch, up to [`HELD_LOG_BYTES`], with a marker for the rest.
/// The log is drained to its end even when the file fails or the member's slice of held bytes
/// would be passed, so that the batch never waits on it; a log that could not be held makes the
/// outcome not the member's own.
async fn hold<'g>(
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    bytes: &'g HeldBytes,
    member: usize,
) -> std::io::Result<Held<'g>> {
    use tokio::io::AsyncWriteExt;
    let mut held = tempfile::tempfile().map(|file| Held {
        file: tokio::fs::File::from_std(file),
        kept: 0,
        dropped: 0,
        bytes,
        member,
    });
    while let Some(chunk) = rx.recv().await {
        let Ok(h) = &mut held else { continue };
        if h.kept + chunk.len() > HELD_LOG_BYTES {
            h.dropped += chunk.len();
        } else if !bytes.take(member, chunk.len()) {
            held = Err(std::io::Error::other(format!(
                "the member's logs in flight would pass the {} bytes each member of its group \
                 may hold",
                bytes.slice
            )));
        } else {
            h.kept += chunk.len();
            if let Err(e) = h.file.write_all(&chunk).await {
                held = Err(e);
            }
        }
    }
    let mut held = held?;
    held.file.flush().await?;
    Ok(held)
}

impl Held<'_> {
    /// The bytes held on disk.
    #[cfg(test)]
    fn on_disk(&self) -> usize {
        self.kept
    }

    /// Send the held log to `log`, then the marker for what was dropped.
    async fn forward(mut self, log: &Sender<Vec<u8>>) -> std::io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        self.file.seek(std::io::SeekFrom::Start(0)).await?;
        let mut left = self.kept;
        while left > 0 {
            let mut chunk = vec![0; left.min(64 * 1024)];
            let n = self.file.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            chunk.truncate(n);
            left -= n;
            if log.send(chunk).await.is_err() {
                return Ok(());
            }
        }
        if self.dropped > 0 {
            let note = format!(
                "\n[qed: {} more bytes of the batch's log were dropped]\n",
                self.dropped
            );
            let _ = log.send(note.into_bytes()).await;
        }
        Ok(())
    }
}

/// One member's handle on its group's executor.
pub struct GroupMember<'g, 'a> {
    group: &'g PairGroup<'a>,
    position: usize,
}

#[async_trait]
impl Executor for GroupMember<'_, '_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.group.submit(self.position, cmd, log).await
    }

    async fn finish(&self, work: &std::path::Path) {
        self.group.inner.finish(work).await
    }

    fn steps_at_once(&self) -> usize {
        self.group.inner.steps_at_once()
    }

    fn minimum_step_timeout(&self) -> Duration {
        self.group.inner.minimum_step_timeout()
    }

    fn sandbox(&self) -> String {
        self.group.inner.sandbox()
    }

    fn image(&self) -> String {
        self.group.inner.image()
    }

    fn host(&self) -> String {
        self.group.inner.host()
    }
}

/// Verify every member of `group`: `members[k]` is member k's context, whose executor must be
/// `group.member(k)`, and its pair. Each member's result is what `run_pair` gives it, unless a
/// shared batch gave one of its commands no outcome of its own.
pub async fn run_pair_group(
    group: &PairGroup<'_>,
    members: &[(&Context<'_>, &PairSpec)],
) -> Vec<MemberRun> {
    let runs = members
        .iter()
        .enumerate()
        .map(|(position, (ctx, spec))| async move {
            let out = run_pair(ctx, spec).await;
            group.leave(position).await;
            match group.runs_alone(position) {
                Some(why) => MemberRun::RunAlone(why),
                None => MemberRun::Ran(Box::new(out)),
            }
        });
    futures::future::join_all(runs).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records each batch's members and keys; every command exits 0 after `hold`.
    struct Batches {
        hold: Duration,
        seen: Mutex<Vec<Vec<(String, Stage)>>>,
    }

    #[async_trait]
    impl Executor for Batches {
        async fn run(&self, _cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            unreachable!("a group sends batches")
        }
        async fn run_batch(&self, batch: Vec<BatchCommand>) -> Vec<anyhow::Result<Outcome>> {
            tokio::time::sleep(self.hold).await;
            self.seen.lock().unwrap().push(
                batch
                    .iter()
                    .map(|c| (c.cmd.argv[0].clone(), c.cmd.stage))
                    .collect(),
            );
            batch
                .iter()
                .map(|_| {
                    Ok(Outcome {
                        exit_code: Some(0),
                        ..Default::default()
                    })
                })
                .collect()
        }
        fn sandbox(&self) -> String {
            "test".into()
        }
        fn image(&self) -> String {
            "test".into()
        }
        fn host(&self) -> String {
            "test".into()
        }
    }

    const SETTLE: Duration = Duration::from_millis(50);

    /// No bound on the bytes a group's held logs take.
    const UNBOUNDED: u64 = u64::MAX;

    /// Ends each command of a shared batch as its name says, after sending a log line, and
    /// remembers every command it was given. It never runs a command alone.
    #[derive(Default)]
    struct Faulty {
        given: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Executor for Faulty {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            anyhow::bail!("{} ran alone", cmd.argv[0])
        }
        fn batches_share_a_sandbox(&self) -> bool {
            true
        }
        fn batch_sandbox(&self) -> String {
            "test-batch".into()
        }
        async fn run_batch(&self, batch: Vec<BatchCommand>) -> Vec<anyhow::Result<Outcome>> {
            let mut out = Vec::new();
            for c in batch {
                let name = c.cmd.argv[0].clone();
                self.given.lock().unwrap().push(name.clone());
                if name.starts_with("slow") {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                } else if name.ends_with(":wait") {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let _ = c.log.send(b"in the batch\n".to_vec()).await;
                let o = |f: fn(&mut Outcome)| {
                    let mut o = Outcome::default();
                    f(&mut o);
                    Ok(o)
                };
                out.push(match name.split(':').next().unwrap_or_default() {
                    "no-outcome" => Err(anyhow::anyhow!("the batch pod failed")),
                    "not-started" => o(|o| o.sandbox_error = Some("no time left".into())),
                    "group-limit" => o(|o| {
                        o.timed_out = true;
                        o.wall_ms = 1_000;
                    }),
                    "own-limit" => o(|o| {
                        o.timed_out = true;
                        o.wall_ms = 60_000;
                    }),
                    "memory" => o(|o| {
                        o.signal = Some(9);
                        o.out_of_memory = Some(0);
                    }),
                    "crash" => o(|o| o.signal = Some(11)),
                    "rejects" => o(|o| o.exit_code = Some(1)),
                    _ => o(|o| o.exit_code = Some(0)),
                });
            }
            out
        }
        fn sandbox(&self) -> String {
            "test".into()
        }
        fn image(&self) -> String {
            "test".into()
        }
        fn host(&self) -> String {
            "test".into()
        }
    }

    /// A fault a shared batch caused makes the member run alone: that command and every later
    /// one fail at once and reach no batch, no step log is written, and nothing runs alone inside
    /// the group. An outcome of the member's own doing stands, with its log and the batch's
    /// sandbox.
    #[tokio::test]
    async fn a_member_a_shared_batch_gave_no_outcome_of_its_own_must_run_alone() {
        let inner = Faulty::default();
        let names = [
            "no-outcome",
            "not-started",
            "group-limit",
            "memory",
            "own-limit",
            "crash",
            "rejects",
        ];
        let group = PairGroup::new(
            &inner,
            names.len(),
            Duration::from_secs(600),
            SETTLE,
            UNBOUNDED,
        );
        let members: Vec<_> = (0..names.len()).map(|k| group.member(k)).collect();
        let started = Instant::now();
        let runs = members.iter().zip(names).map(|(m, name)| async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let mut c = cmd(name, Stage::Replay);
            c.timeout = Duration::from_secs(60);
            let first = m.run(c, tx).await;
            let mut log = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                log.extend(chunk);
            }
            let (tx, _rx) = tokio::sync::mpsc::channel(16);
            let later = m.run(cmd(&format!("{name}:later"), Stage::Build), tx).await;
            (name, first, String::from_utf8(log).unwrap(), later)
        });
        let ran = futures::future::join_all(runs).await;
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the later batch waited for a member that runs alone"
        );
        let alone = ["no-outcome", "not-started", "group-limit", "memory"];
        for (k, (name, first, log, later)) in ran.into_iter().enumerate() {
            if alone.contains(&name) {
                let e = first.unwrap_err().to_string();
                assert!(e.ends_with("the pair runs again alone"), "{name}: {e}");
                assert_eq!(log, "", "{name}");
                assert!(later.is_err(), "{name}");
                assert!(group.runs_alone(k).is_some(), "{name}");
            } else {
                let o = first.unwrap();
                assert_ne!(o.exit_code, Some(0), "{name}");
                assert_eq!(log, "in the batch\n", "{name}");
                assert_eq!(o.batch.unwrap().sandbox, "test-batch");
                assert_eq!(later.unwrap().batch.unwrap().members, 3, "{name}");
                assert_eq!(group.runs_alone(k), None, "{name}");
            }
        }
        let given = inner.given.lock().unwrap().clone();
        for name in alone {
            assert!(
                !given.contains(&format!("{name}:later")),
                "{name} sent a command after it had to run alone: {given:?}"
            );
        }
    }

    /// A member that must run alone leaves the batches its other commands wait in, so that no
    /// batch runs a command whose run counts for nothing.
    #[tokio::test]
    async fn a_member_that_must_run_alone_leaves_the_batches_it_waits_in() {
        let inner = Faulty::default();
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let (a, b) = (group.member(0), group.member(1));
        let (failed, waiting, other) = tokio::join!(
            try_send(&a, "no-outcome", Stage::Replay),
            async {
                tokio::time::sleep(Duration::from_millis(5)).await;
                try_send(&a, "a:waits", Stage::Build).await
            },
            async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                try_send(&b, "b", Stage::Replay).await
            }
        );
        assert!(failed.is_err() && waiting.is_err());
        assert_eq!(other.unwrap().exit_code, Some(0));
        let given = inner.given.lock().unwrap().clone();
        assert!(!given.contains(&"a:waits".to_string()), "{given:?}");
    }

    fn cmd(name: &str, stage: Stage) -> Command {
        Command {
            argv: vec![name.into()],
            stage,
            ..Default::default()
        }
    }

    async fn send(m: &GroupMember<'_, '_>, name: &str, stage: Stage) -> Outcome {
        try_send(m, name, stage).await.unwrap()
    }

    /// Review of #274, round 1, correctness L2: a member that a batch has sent to run alone gets
    /// no outcome and no log from a batch that ran beside it, even one that gave it an outcome of
    /// its own: its run counts for nothing.
    #[tokio::test]
    async fn a_member_sent_to_run_alone_gets_nothing_from_a_batch_beside_it() {
        let inner = Faulty::default();
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let (a, b) = (group.member(0), group.member(1));
        let (log, mut logged) = tokio::sync::mpsc::channel(16);
        let (failed, beside, _, _) = tokio::join!(
            try_send(&a, "no-outcome:wait", Stage::Replay),
            a.run(cmd("slow-a", Stage::Build), log),
            try_send(&b, "b", Stage::Replay),
            try_send(&b, "slow-b", Stage::Build),
        );
        assert!(failed.is_err());
        let e = beside.unwrap_err().to_string();
        assert!(e.ends_with("the pair runs again alone"), "{e}");
        assert!(logged.try_recv().is_err(), "a log reached the member");
        let given = inner.given.lock().unwrap().clone();
        assert!(given.contains(&"slow-a".to_string()), "{given:?}");
    }

    /// Review of #274, round 1, security L4: a held log waits on disk, not in memory, and comes
    /// back byte for byte, with the marker for what went over the bound.
    #[tokio::test]
    async fn a_held_log_waits_on_disk_and_comes_back_whole() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let chunk: Vec<u8> = (0..=255u8).cycle().take(1 << 20).collect();
        let count = HELD_LOG_BYTES / chunk.len();
        let send = async {
            for _ in 0..count + 2 {
                tx.send(chunk.clone()).await.unwrap();
            }
            drop(tx);
        };
        let bytes = HeldBytes::new(UNBOUNDED, 1);
        let (held, ()) = tokio::join!(hold(rx, &bytes, 0), send);
        let held = held.unwrap();
        assert_eq!(held.on_disk(), count * chunk.len());
        assert_eq!(bytes.total(), held.on_disk() as u64);
        let (out, mut back) = tokio::sync::mpsc::channel(4);
        let read = async {
            let mut all = Vec::new();
            while let Some(c) = back.recv().await {
                all.extend(c);
            }
            all
        };
        let (forwarded, all) = tokio::join!(
            async {
                let r = held.forward(&out).await;
                drop(out);
                r
            },
            read
        );
        forwarded.unwrap();
        assert_eq!(bytes.total(), 0, "the bytes came back");
        let (logged, note) = all.split_at(count * chunk.len());
        assert!(logged.chunks(chunk.len()).all(|c| c == chunk.as_slice()));
        assert_eq!(
            String::from_utf8_lossy(note),
            format!(
                "\n[qed: {} more bytes of the batch's log were dropped]\n",
                2 * chunk.len()
            )
        );
    }

    /// The length of the line `Faulty` logs for each command.
    const LINE: u64 = b"in the batch\n".len() as u64;

    /// Logs as many bytes as each command's name ends with (`name:bytes`), waits a moment so that
    /// the group holds them, then waits until `batches` batches have logged, so that their logs
    /// are all held at once.
    struct Together {
        batches: tokio::sync::Barrier,
    }

    #[async_trait]
    impl Executor for Together {
        async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            anyhow::bail!("{} ran alone", cmd.argv[0])
        }
        fn batches_share_a_sandbox(&self) -> bool {
            true
        }
        fn batch_sandbox(&self) -> String {
            "test-batch".into()
        }
        async fn run_batch(&self, batch: Vec<BatchCommand>) -> Vec<anyhow::Result<Outcome>> {
            for c in &batch {
                let bytes = c.cmd.argv[0].rsplit(':').next().unwrap_or_default();
                let bytes: usize = bytes.parse().unwrap_or(0);
                if bytes > 0 {
                    let _ = c.log.send(vec![b'x'; bytes]).await;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.batches.wait().await;
            batch
                .iter()
                .map(|_| {
                    Ok(Outcome {
                        exit_code: Some(0),
                        ..Default::default()
                    })
                })
                .collect()
        }
        fn sandbox(&self) -> String {
            "test".into()
        }
        fn image(&self) -> String {
            "test".into()
        }
        fn host(&self) -> String {
            "test".into()
        }
    }

    /// Review of #274, round 2 (correctness L5, security L3(b)), and of #278, round 1 (security
    /// L1): each member holds at most its slice of the group's held bytes, across its batches in
    /// flight. Logs that would pass it send that member alone and no other; every byte comes back
    /// once its batch has ended, so a later batch holds logs again.
    #[tokio::test]
    async fn a_members_logs_in_flight_count_against_its_own_slice() {
        let inner = Together {
            batches: tokio::sync::Barrier::new(2),
        };
        // Two members: a slice of 100 bytes each.
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, 200);
        let (a, b) = (group.member(0), group.member(1));
        let (a1, a2, b1, b2) = tokio::join!(
            try_send(&a, "a:60", Stage::Build),
            try_send(&a, "a:60", Stage::Replay),
            try_send(&b, "b:90", Stage::Build),
            try_send(&b, "b:0", Stage::Replay),
        );
        assert!(b1.is_ok() && b2.is_ok(), "{b1:?} {b2:?}");
        // The batch that did not fail member 0 may answer it before the other marks it.
        let alone: Vec<String> = [a1, a2]
            .into_iter()
            .filter_map(|r| r.err().map(|e| e.to_string()))
            .collect();
        assert!(
            alone.iter().any(|e| e.contains("could not be held")),
            "{alone:?}"
        );
        assert!(group.runs_alone(0).is_some() && group.runs_alone(1).is_none());
        assert_eq!(group.held.total(), 0);
        let inner = Together {
            batches: tokio::sync::Barrier::new(1),
        };
        let group = PairGroup::new(&inner, 1, Duration::from_secs(600), SETTLE, 100);
        let a = group.member(0);
        for _ in 0..3 {
            try_send(&a, "a:100", Stage::Build).await.unwrap();
        }
        assert_eq!(group.held.total(), 0);
    }

    /// Review of #278, round 2 (security L1): a held log counts against its member's slice, never
    /// against the slice of whichever member has its place in another batch. Here the two
    /// members have opposite places in two batches held at once.
    #[tokio::test]
    async fn a_held_log_counts_against_its_member_not_its_place() {
        let inner = Together {
            batches: tokio::sync::Barrier::new(2),
        };
        // Two members: a slice of 100 bytes each.
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, 200);
        let (quiet, loud) = (group.member(0), group.member(1));
        // The build batch is [loud, quiet], the replay batch [quiet, loud].
        let (l_build, q_build, q_replay, l_replay) = tokio::join!(
            try_send(&loud, "loud:90", Stage::Build),
            try_send(&quiet, "quiet:0", Stage::Build),
            try_send(&quiet, "quiet:60", Stage::Replay),
            try_send(&loud, "loud:0", Stage::Replay),
        );
        for r in [&l_build, &q_build, &q_replay, &l_replay] {
            assert!(
                r.is_ok(),
                "a member within its slice was sent alone: {:?}",
                r.as_ref().err().map(|e| e.to_string())
            );
        }
        assert!(group.runs_alone(0).is_none() && group.runs_alone(1).is_none());
        assert_eq!(group.held.total(), 0);
    }

    /// A member sent to run alone after its log was held gives its held bytes back.
    #[tokio::test]
    async fn a_member_sent_alone_gives_its_held_bytes_back() {
        let inner = Faulty::default();
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, 2 * LINE);
        let (a, b) = (group.member(0), group.member(1));
        let (x, y) = tokio::join!(
            try_send(&a, "not-started", Stage::Build),
            try_send(&b, "b", Stage::Build)
        );
        assert!(x.is_err() && y.is_ok());
        assert_eq!(group.held.total(), 0);
        try_send(&b, "b", Stage::Build).await.unwrap();
    }

    /// What a group told of the members it sent alone: position, reason and the batch's error.
    #[derive(Default)]
    struct Told(Mutex<Vec<(usize, String, Option<String>)>>);

    impl SentAlone for Told {
        fn sent_alone(&self, position: usize, why: &str, error: Option<&anyhow::Error>) {
            self.0
                .lock()
                .unwrap()
                .push((position, why.into(), error.map(|e| e.to_string())));
        }
    }

    /// Review of #274, round 2 (correctness L2 and L3, security L2): the group tells at once,
    /// before the member's command is answered, each time a shared batch gives a member's command
    /// no outcome of its own, with the batch's error when there is one. Two batches that failed
    /// one member side by side are told both. An outcome of the member's own is not told.
    #[tokio::test]
    async fn a_shared_batch_tells_at_once_when_it_sends_a_member_alone() {
        let inner = Faulty::default();
        let told = Told::default();
        let group =
            PairGroup::new(&inner, 3, Duration::from_secs(600), SETTLE, UNBOUNDED).telling(&told);
        let (a, b, c) = (group.member(0), group.member(1), group.member(2));
        let seen_when_answered = |r: anyhow::Result<Outcome>| {
            let told = told.0.lock().unwrap().clone();
            (r.is_ok(), told)
        };
        let (no_outcome, not_started, _, _, rejects, _) = tokio::join!(
            async { seen_when_answered(try_send(&a, "no-outcome:wait", Stage::Replay).await) },
            async { seen_when_answered(try_send(&a, "not-started:wait", Stage::Build).await) },
            try_send(&b, "b", Stage::Replay),
            try_send(&b, "b", Stage::Build),
            try_send(&c, "rejects", Stage::Replay),
            try_send(&c, "c", Stage::Build),
        );
        for (ok, told) in [&no_outcome, &not_started] {
            assert!(!ok);
            assert!(told.iter().any(|(k, _, _)| *k == 0), "{told:?}");
        }
        assert!(rejects.is_ok());
        let mut told = told.0.lock().unwrap().clone();
        told.sort();
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.iter().all(|(k, _, _)| *k == 0), "{told:?}");
        let errors: Vec<_> = told.iter().map(|(_, _, e)| e.clone()).collect();
        assert!(
            errors.contains(&Some("the batch pod failed".into())),
            "{told:?}"
        );
        assert!(errors.contains(&None), "{told:?}");
        assert!(
            told.iter().any(|(_, why, _)| why.contains("no time left")),
            "{told:?}"
        );
    }

    /// Review of #278, round 1 (security): the group tells which member a shared batch sent alone,
    /// never the member's place in that batch. Here member 1 is first in the batch.
    #[tokio::test]
    async fn rv278_the_group_tells_the_member_not_its_place_in_the_batch() {
        let inner = Faulty::default();
        let told = Told::default();
        let group =
            PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED).telling(&told);
        let (a, b) = (group.member(0), group.member(1));
        let (failed, kept) = tokio::join!(
            try_send(&b, "no-outcome", Stage::Build),
            try_send(&a, "a", Stage::Build)
        );
        assert!(failed.is_err() && kept.is_ok());
        let told: Vec<usize> = told.0.lock().unwrap().iter().map(|(k, _, _)| *k).collect();
        assert_eq!(told, [1]);
    }

    /// Review of #278, round 1 (security): one member's long log does not send a quiet member of
    /// its batch alone. The member whose own log takes the group's held bytes is the one that runs
    /// alone, so that it carries the mark and shares no later batch.
    #[tokio::test]
    async fn rv278_a_loud_member_does_not_send_a_quiet_member_alone() {
        struct Loud;
        #[async_trait]
        impl Executor for Loud {
            async fn run(&self, cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
                anyhow::bail!("{} ran alone", cmd.argv[0])
            }
            fn batches_share_a_sandbox(&self) -> bool {
                true
            }
            fn batch_sandbox(&self) -> String {
                "test-batch".into()
            }
            async fn run_batch(&self, batch: Vec<BatchCommand>) -> Vec<anyhow::Result<Outcome>> {
                let mut out = Vec::new();
                for c in batch {
                    let n = if c.cmd.argv[0] == "loud" { 1_995 } else { 13 };
                    let _ = c.log.send(vec![b'x'; n]).await;
                    out.push(Ok(Outcome {
                        exit_code: Some(0),
                        ..Default::default()
                    }));
                }
                out
            }
            fn sandbox(&self) -> String {
                "test".into()
            }
            fn image(&self) -> String {
                "test".into()
            }
            fn host(&self) -> String {
                "test".into()
            }
        }
        let inner = Loud;
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, 2_000);
        let (loud, quiet) = (group.member(0), group.member(1));
        let (l, q) = tokio::join!(
            try_send(&loud, "loud", Stage::Build),
            try_send(&quiet, "quiet", Stage::Build)
        );
        assert!(
            q.is_ok(),
            "the quiet member was sent alone: {:?}",
            q.err().map(|e| e.to_string())
        );
        assert!(
            l.is_err() && group.runs_alone(0).is_some(),
            "the loud member keeps sharing batches"
        );
    }

    /// Review of #278, round 1 (security L4): a shared batch tells every member it sends alone
    /// before it forwards any member's held log, so that no wait on a forward delays a mark.
    #[tokio::test]
    async fn a_batch_tells_who_runs_alone_before_it_forwards_any_log() {
        let inner = Faulty::default();
        let told = Told::default();
        let group =
            PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED).telling(&told);
        let (a, b) = (group.member(0), group.member(1));
        // Member 0 is first in the batch, and nothing reads its log: its forward waits for ever.
        let (stuck, _never_read) = tokio::sync::mpsc::channel(1);
        stuck.send(vec![]).await.unwrap();
        let run = async {
            tokio::join!(
                a.run(cmd("a", Stage::Build), stuck),
                try_send(&b, "no-outcome", Stage::Build)
            )
        };
        assert!(
            tokio::time::timeout(Duration::from_secs(2), run)
                .await
                .is_err(),
            "member 0's forward did not wait"
        );
        let told: Vec<usize> = told.0.lock().unwrap().iter().map(|(k, _, _)| *k).collect();
        assert_eq!(told, [1]);
    }

    async fn try_send(
        m: &GroupMember<'_, '_>,
        name: &str,
        stage: Stage,
    ) -> anyhow::Result<Outcome> {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        m.run(cmd(name, stage), tx).await
    }

    fn batches(hold: Duration) -> Batches {
        Batches {
            hold,
            seen: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn a_batch_starts_once_every_member_has_a_command_in_it() {
        let inner = batches(Duration::ZERO);
        let group = PairGroup::new(&inner, 3, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let (a, b, c) = (group.member(0), group.member(1), group.member(2));
        let started = Instant::now();
        let (x, y, z) = tokio::join!(
            send(&a, "a", Stage::Build),
            send(&b, "b", Stage::Build),
            send(&c, "c", Stage::Build)
        );
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "it waited for the window"
        );
        let seen = inner.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].len(), 3);
        let placements: Vec<_> = [x, y, z].map(|o| o.batch.unwrap()).into_iter().collect();
        assert!(
            placements
                .iter()
                .all(|p| p.id == placements[0].id && p.members == 3)
        );
        let mut positions: Vec<_> = placements.iter().map(|p| p.position).collect();
        positions.sort();
        assert_eq!(positions, [0, 1, 2]);
    }

    #[tokio::test]
    async fn a_member_never_has_two_commands_in_one_batch_and_stages_stay_apart() {
        let inner = batches(Duration::ZERO);
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let (a, b) = (group.member(0), group.member(1));
        tokio::join!(
            send(&a, "a-kernel-1", Stage::Replay),
            send(&a, "a-kernel-2", Stage::Replay),
            send(&a, "a-build", Stage::Build),
            send(&b, "b-kernel-1", Stage::Replay),
            send(&b, "b-kernel-2", Stage::Replay),
            send(&b, "b-build", Stage::Build),
        );
        let seen = inner.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3, "{seen:?}");
        for batch in &seen {
            assert_eq!(
                batch.len(),
                2,
                "a batch started before the group settled: {batch:?}"
            );
            let members: Vec<char> = batch
                .iter()
                .map(|(n, _)| n.chars().next().unwrap())
                .collect();
            let mut unique = members.clone();
            unique.dedup();
            assert_eq!(unique.len(), members.len(), "{batch:?}");
            assert!(batch.iter().all(|(_, s)| *s == batch[0].1), "{batch:?}");
        }
    }

    #[tokio::test]
    async fn a_member_that_leaves_does_not_hold_a_batch_back() {
        let inner = batches(Duration::ZERO);
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let a = group.member(0);
        let started = Instant::now();
        tokio::join!(send(&a, "a", Stage::Build), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            group.leave(1).await;
        });
        assert!(started.elapsed() < Duration::from_secs(60));
        assert_eq!(inner.seen.lock().unwrap().len(), 1);
    }

    /// Member 0 waits in a build batch that member 1 will never join, and member 1 in a replay
    /// batch that member 0 will never join. Both start, by the second rule.
    #[tokio::test]
    async fn members_waiting_in_different_batches_do_not_wait_for_each_other() {
        let inner = batches(Duration::ZERO);
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE, UNBOUNDED);
        let (a, b) = (group.member(0), group.member(1));
        let started = Instant::now();
        tokio::join!(send(&a, "a", Stage::Build), send(&b, "b", Stage::Replay));
        assert!(started.elapsed() < Duration::from_secs(60));
        assert_eq!(inner.seen.lock().unwrap().len(), 2);
    }

    /// Member 1 is busy with trusted work and sends nothing: member 0's batch starts after the
    /// window.
    #[tokio::test]
    async fn no_batch_waits_longer_than_the_window() {
        let inner = batches(Duration::ZERO);
        let window = Duration::from_millis(200);
        let group = PairGroup::new(&inner, 2, window, SETTLE, UNBOUNDED);
        let a = group.member(0);
        let started = Instant::now();
        let (sent, ()) = tokio::join!(
            async {
                send(&a, "a", Stage::Build).await;
                started.elapsed()
            },
            tokio::time::sleep(Duration::from_secs(2))
        );
        assert!(sent >= window && sent < Duration::from_secs(2), "{sent:?}");
        let seen = inner.seen.lock().unwrap().clone();
        assert_eq!(seen, [vec![("a".to_string(), Stage::Build)]]);
    }
}
