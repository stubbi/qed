//! Pairs verified in a group (ADR 0046). Each member runs the pair pipeline unchanged, with its own
//! context, record and attestation; the members' commands reach the real executor in batches.
//!
//! A batch holds at most one command of each member, all of one [`Stage`] and one memory class, so
//! a member's two counted kernels never share one. A batch starts when every member still running
//! has a command in it; when every member still running waits for some batch and no member has
//! sent a command for the group's settling time, so that none is about to add one; or when the
//! group's window has passed since its first command. The window bounds every wait: a member that
//! takes another branch of the step graph only makes batches smaller.

use std::sync::Mutex;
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
    /// Why the batch gave the command no outcome of its own, when it then ran alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ran_alone_after: Option<String>,
}

/// The first bytes of a step run again alone, which its verdict reads (`Outcome::retry_log_head`).
const RETRY_HEAD_BYTES: usize = 256 * 1024;

/// Why a member's outcome from a batch is not its own doing: the batch gave it none, it did not
/// start, its sandbox could not run, it reached a limit shorter than its own, or the pod's memory
/// ran out. The step then runs again alone at its full limits, so that a group never leaves a
/// member a fault, counted or advisory, that the pair alone would not have (ADR 0046).
fn not_its_own(cmd: &Command, outcome: &anyhow::Result<Outcome>) -> Option<String> {
    match outcome {
        Err(e) => Some(format!("the batch gave no outcome: {e}")),
        Ok(o) => {
            if let Some(why) = &o.sandbox_error {
                Some(format!("its sandbox in the batch did not run: {why}"))
            } else if o.timed_out && Duration::from_millis(o.wall_ms) < cmd.timeout {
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
}

/// The executor the members of one group share.
pub struct PairGroup<'a> {
    inner: &'a dyn Executor,
    window: Duration,
    settle: Duration,
    state: Mutex<State>,
}

impl<'a> PairGroup<'a> {
    /// A group of `members` members, at least one. A batch waits at most `window` for more
    /// members, and starts early once every member waits and none has sent a command for
    /// `settle`.
    pub fn new(
        inner: &'a dyn Executor,
        members: usize,
        window: Duration,
        settle: Duration,
    ) -> PairGroup<'a> {
        PairGroup {
            inner,
            window,
            settle,
            state: Mutex::new(State {
                active: vec![true; members.max(1)],
                pending: vec![],
                next: 0,
                last_event: Instant::now(),
            }),
        }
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
            match tokio::time::timeout_at(wake.into(), &mut answer).await {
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
        let mut members = Vec::with_capacity(size);
        let mut commands = Vec::with_capacity(size);
        for e in batch.entries {
            members.push((e.cmd.clone(), e.log.clone(), e.reply));
            commands.push(BatchCommand {
                cmd: e.cmd,
                log: e.log,
            });
        }
        let mut outcomes = self.inner.run_batch(commands).await.into_iter();
        let mut again = Vec::new();
        for (position, (cmd, log, reply)) in members.into_iter().enumerate() {
            let outcome = outcomes.next().unwrap_or_else(|| {
                Err(anyhow::anyhow!(
                    "the executor returned fewer outcomes than the batch had commands"
                ))
            });
            let placement = |ran_alone_after| BatchPlacement {
                id: id.clone(),
                members: size,
                position,
                ran_alone_after,
            };
            let shared = self.inner.batches_share_a_sandbox();
            match not_its_own(&cmd, &outcome).filter(|_| shared) {
                Some(why) => again.push((cmd, log, reply, placement(Some(why)))),
                None => {
                    let _ = reply.send(outcome.map(|mut o| {
                        o.batch = Some(placement(None));
                        o
                    }));
                }
            }
        }
        futures::future::join_all(again.into_iter().map(
            |(cmd, log, reply, placement)| async move {
                let outcome = self.alone(cmd, log, &placement).await;
                let _ = reply.send(outcome.map(|mut o| {
                    o.batch = Some(placement);
                    o
                }));
            },
        ))
        .await;
    }

    /// Run a member's command again alone, after a batch gave it no outcome of its own. Its log
    /// keeps both attempts; its verdict reads this attempt's first bytes.
    async fn alone(
        &self,
        cmd: Command,
        log: Sender<Vec<u8>>,
        placement: &BatchPlacement,
    ) -> anyhow::Result<Outcome> {
        let why = placement.ran_alone_after.as_deref().unwrap_or_default();
        let note = format!(
            "\n[qed: the batch gave this step no outcome of its own ({why}); it runs again alone]\n"
        );
        let _ = log.send(note.into_bytes()).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(crate::local::LOG_QUEUE_CHUNKS);
        let forward = async {
            let mut head = Vec::new();
            while let Some(chunk) = rx.recv().await {
                if head.len() < RETRY_HEAD_BYTES {
                    let take = chunk.len().min(RETRY_HEAD_BYTES - head.len());
                    head.extend_from_slice(&chunk[..take]);
                }
                let _ = log.send(chunk).await;
            }
            head
        };
        let (outcome, head) = tokio::join!(self.inner.run(cmd, tx), forward);
        outcome.map(|mut o| {
            o.retry_log_head = Some(head);
            o
        })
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
/// `group.member(k)`, and its pair. Each member's result is what `run_pair` gives it.
pub async fn run_pair_group(
    group: &PairGroup<'_>,
    members: &[(&Context<'_>, &PairSpec)],
) -> Vec<anyhow::Result<RunOutput>> {
    let runs = members
        .iter()
        .enumerate()
        .map(|(position, (ctx, spec))| async move {
            let out = run_pair(ctx, spec).await;
            group.leave(position).await;
            out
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

    /// Ends each command of a batch as its name says; alone, every command exits 0.
    #[derive(Default)]
    struct Faulty {
        alone: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Executor for Faulty {
        async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            self.alone.lock().unwrap().push(cmd.argv[0].clone());
            let _ = log.send(b"alone\n".to_vec()).await;
            Ok(Outcome {
                exit_code: Some(0),
                ..Default::default()
            })
        }
        fn batches_share_a_sandbox(&self) -> bool {
            true
        }
        async fn run_batch(&self, batch: Vec<BatchCommand>) -> Vec<anyhow::Result<Outcome>> {
            let mut out = Vec::new();
            for c in batch {
                let _ = c.log.send(b"in the batch\n".to_vec()).await;
                let o = |f: fn(&mut Outcome)| {
                    let mut o = Outcome::default();
                    f(&mut o);
                    Ok(o)
                };
                out.push(match c.cmd.argv[0].as_str() {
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
                    _ => o(|o| o.exit_code = Some(1)),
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

    /// A fault the batch caused runs the step again alone at its full limits, with the reason in
    /// its record; an outcome of the member's own doing stands.
    #[tokio::test]
    async fn a_step_the_batch_gave_no_outcome_of_its_own_runs_again_alone() {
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
        let group = PairGroup::new(&inner, names.len(), Duration::from_secs(600), SETTLE);
        let members: Vec<_> = (0..names.len()).map(|k| group.member(k)).collect();
        let runs = members.iter().zip(names).map(|(m, name)| async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let mut c = cmd(name, Stage::Replay);
            c.timeout = Duration::from_secs(60);
            let outcome = m.run(c, tx).await.unwrap();
            let mut log = Vec::new();
            while let Ok(chunk) = rx.try_recv() {
                log.extend(chunk);
            }
            (name, outcome, String::from_utf8(log).unwrap())
        });
        for (name, outcome, log) in futures::future::join_all(runs).await {
            let batch = outcome.batch.clone().unwrap();
            let again = matches!(
                name,
                "no-outcome" | "not-started" | "group-limit" | "memory"
            );
            assert_eq!(
                batch.ran_alone_after.is_some(),
                again,
                "{name}: {outcome:?}"
            );
            if again {
                assert_eq!(outcome.exit_code, Some(0), "{name}");
                assert!(
                    log.contains("runs again alone") && log.ends_with("alone\n"),
                    "{log}"
                );
                assert_eq!(outcome.retry_log_head.as_deref(), Some(&b"alone\n"[..]));
            } else {
                assert_ne!(outcome.exit_code, Some(0), "{name}");
                assert!(!log.contains("alone"), "{log}");
            }
        }
        let mut alone = inner.alone.lock().unwrap().clone();
        alone.sort();
        assert_eq!(
            alone,
            ["group-limit", "memory", "no-outcome", "not-started"]
        );
    }

    fn cmd(name: &str, stage: Stage) -> Command {
        Command {
            argv: vec![name.into()],
            stage,
            ..Default::default()
        }
    }

    async fn send(m: &GroupMember<'_, '_>, name: &str, stage: Stage) -> Outcome {
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        m.run(cmd(name, stage), tx).await.unwrap()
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
        let group = PairGroup::new(&inner, 3, Duration::from_secs(600), SETTLE);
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
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE);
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
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE);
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
        let group = PairGroup::new(&inner, 2, Duration::from_secs(600), SETTLE);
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
        let group = PairGroup::new(&inner, 2, window, SETTLE);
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
