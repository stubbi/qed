# 0046: Verify compatible pairs in groups

Status: accepted, 13 Dec 2026, for groups of one account's private batch items. The owner approved
the threat-model change below for such groups only, and the direction toward several members at
once in a pod (case C below), which needs an amendment of its own before it ships. Public
candidates are never grouped. Builds on ADR 0017 ("group work by compatible qualified
environment behind the queue"), ADR 0018 (changes behind the executor port), ADR 0023, ADR 0024,
ADR 0026 and ADR 0029. Amends ADR 0006 and ADR 0024 ("every step keeps a pod of its own") for the
members of a pair group, and ADR 0018, decision 2, for the batch pod below. A change to the trust
boundary: two reviewers per round.

## Context

An observer is sending 66,260 statement pairs in environment `v4.33.1-fc-9097e2f9` through the
private verification-batch API (ADR 0017). Each pair has 1 to 16 small challenge modules and one
solution file that declares `OMA.solution` (or `OMA.disproof`). Every solution declares the same
name, so two solutions cannot share one Lean environment. The owner's goal is the whole cohort
within about 10 days and EUR 500 of compute beyond today's, with every kernel of the profile
(counted-kernels-only is not approved).

Today's throughput, measured on 13 Dec 2026: 12 pairs an hour on up to 4 `cpx52` nodes, about
430 s of container time and 960 s of step elapsed time a pair. Counting node-hours with idle time,
that is 1,200 node-s and EUR 0.054 a pair, EUR 3,578 for the cohort.

The cohort's challenges (from the import data): 156,270 challenge module builds without reuse
(2.36 a pair), 61,844 distinct ADR 0023 keys (0.93 a pair, so 60.4% of builds can reuse a module),
56,365 distinct challenge sets and 66,260 distinct targets, so no pair can reuse another's whole
result.

The production pilot, three runs at a time, gave per step the container's own wall
time and the step's elapsed time (scheduling, container start, collector Jobs and copies included).
Pair A, two challenge modules:

| Step | Container | Step elapsed |
| --- | --- | --- |
| `build:challenge`, two modules | 56 s, 22 s | 134.4 s, 49.3 s |
| `export:challenge` | 23 s | 49.7 s |
| `build:solution` | 21 s | 46.3 s |
| `check:modules` | 0 s | 14.3 s |
| `export:solution` | 32 s | 65.3 s |
| `kernel:lean-4.33.1`, `kernel:lean4lean-4.33.1` | 52 s, 50 s | 63.5 s, 105.5 s |
| five advisory v4.36 export kernels | 59 s | 132.4 s |
| **13 steps** | **315 s** | **660.9 s** |

Pair B (three challenge modules) had one container that waited 226 s to start and a build that
waited 31 s to be scheduled. Both pairs together: 868 s of container time, 1,921 s of step
elapsed time. About half of every pair is waiting for a pod. The comparator's step is not in the
list; this record takes it as 40 s of work (ADR 0024 estimated 54 s, #190 measured 10.5 s on a
small pair).

Inside the containers most of the time is the import. Under runsc one `import Mathlib` makes about
364,000 system calls and takes 18.4 s of CPU against 0.6 s natively (#173). On #190's hosted
runsc runs, a solution build took 6.34 s against 6.16 s for importing alone, and the export and
both counted replays were within 0.3 s of their import-only controls. The mapped `.olean` pages
come from the node's page cache; the sandbox's own memory file peaked at 77 MiB (#173).

Production nodes (`cpx52`, EUR 0.161 an hour) have 12 vCPU and 22.3 GiB a pod can request
(ADR 0024). A step that imports the library requests `QED_STEP_MEMORY`, 10 GiB, and one CPU, so
two of them fill a node's memory while ten of its CPUs stay idle.

## Decision

### 1. A group is formed behind the queue

The worker groups queued verify jobs; the API and the client do not change. Jobs may share a
group when all of these hold:

- each is a pair (`Spec::Pair`, style `statement`) and the first attempt of its job;
- all run in the same environment (its id fixes the toolchain, the libraries, the kernel profile
  and the verifier and library image digests the worker records);
- all are private items of one account's verification batches (ADR 0017; the account is ADR
  0013's owner). Public candidates are never grouped. Items of different accounts never share a
  group, so nothing one client sent is ever on a volume or in a pod with another client's inputs;
- none re-checks a verdict (ADR 0023: such runs build every module), and none is selected for a
  canary, a dependency capture or a dependency trial;
- all have the lead's priority, so a group never mixes items an operator moved ahead with the
  backlog behind them;
- none has left a group before (`jobs.alone_only`).

A group has at most `QED_PAIR_GROUP_SIZE` members (default 1: no groups). The worker never waits
for more items: it groups what is ready when it claims. When a batch with a statement pair is
accepted, each such job records its group key (`jobs.group_owner`, `jobs.group_environment`).
The follower claim reads the partial index `jobs_groupable` in claim order and stops at the
group's size. It checks each candidate again as it reads it. Its cost under the claim lock does
not grow with an account's backlog: 444 blocks with 60,000 ready items of one account, against
362,357 blocks for a join over them (`claiming_followers_reads_only_the_groups_size`).

The schema change keeps `jobs` readable while it applies. Times are measured with 366,260 jobs,
66,260 of them queued private statement pairs with 13 kB payloads:
- Migration 0417 only adds the columns: its exclusive lock lasts 1.4 ms. Before the split, the
  backfill and both indexes ran under that lock for 4.4 to 4.8 s.
- 0418 backfills the keys of the jobs queued before it, reading each payload once. It takes
  3.3 s and locks only those rows, which claims skip.
- 0419 and 0420 build the indexes. Writes wait 71 ms for the first and about 0.3 s for the
  second; reads do not wait. They are plain builds: `create index concurrently` waits for every
  transaction with an older snapshot, and a second `qed-worker migrate` waiting for the
  migrator's advisory lock is one, so the two deadlock. The test harness, which migrates many
  schemas at once, showed this.

Every run counts as the run it is against the room of ADR 0029 and a worker's slots:
- The worker checks the lead's own exclusions before it claims any follower; a lead that cannot
  group runs alone and claims none.
- A follower that cannot group goes back to the queue (`jobs::requeue_alone`). It does not use
  its attempt, it never joins a group again, and the normal claim then runs it alone.
- A lead left without followers leaves its group before it runs.

Each member keeps its own job, lease, run row, observer, attestation and log entry, recorded in
its own transaction as today. Each member's lease is renewed until its own record is written,
and every member's verdict is recorded before any member's compiled modules. A member whose lease
is lost records nothing; the others go on.

### 2. Each member runs the pair pipeline unchanged

`qed_verify::group::run_pair_group` runs `run_pair` for every member at once, each with its own
`Context`: its own work directory, run id, observer and module registry. The only thing members
share is the executor. Each member's executor is a handle of one `PairGroup`, which collects the
commands members send and passes them to the real executor in batches
(`Executor::run_batch`). Every check, every step, every command line and every verdict rule is
the one a pair alone gets, because it is the same code.

A batch holds at most one command of each member, and only commands with the same `Stage` (the
pod's network and admission class) and the same memory class (the full step limit, or a measured
request). So a member's two counted kernels never share a batch, and ADR 0024's rule that no two
kernels of one run share a pod still holds. A batch starts when:

1. every member still running has a command waiting for it; or
2. every member still running has a command waiting for some batch, and no member has sent a
   command for `QED_PAIR_GROUP_SETTLE_MS` (2,000 by default), so none is about to add one; or
3. `QED_PAIR_GROUP_WINDOW_SECS` (30 by default) has passed since its first command.

The third rule bounds every wait, so a member that takes another branch of the step graph only
makes batches smaller. Members move through the graph in step with each other because each batch
ends for all its members at once.

### 3. A batch pod runs its members one after another, each in a sandbox of its own

In Kubernetes a batch is one Job, made like a step's Job today (RuntimeClass `gvisor-qed`, no
service account token, no Secret, read-only root, uid 65534, the step's network policy), whose
container runs the trusted supervisor `qed-verify batch`. The pod mounts every member's paths for
the batch, the plan and a report directory. The supervisor:

1. reads the plan, a versioned JSON file (`qed.batch-plan/v1`) the worker wrote and staged, and
   runs nothing unless its bytes have the SHA-256 the worker named, every member hides the
   report directory and the plan, no member's own paths contain a directory it hides, every
   member hides what each other member writes or binds back from under a hidden directory, and
   no member binds into what another writes;
2. for each member in turn, checks that every filesystem the member writes has the free space
   (bytes and inodes) the plan reserves for it and that the pod has the member's time limit
   left; otherwise it does
   not start the member and says why, which is a fault of that member;
3. runs the member's command in a sandbox of its own (`Sandbox::Nested`: bubblewrap with new
   user, pid, ipc, uts, network and cgroup namespaces, user and group 65534 inside, no further
   user namespaces, the pod's root read-only, empty tmpfs over `/tmp`, the home directories,
   the group's work directory, the plan and the report directory, and then only that member's
   own read-only, writable and scratch paths bound back, at the paths a step pod of its own
   mounts). Hiding fails closed: a path to hide that is not a real directory stops the member's
   sandbox, a fault. So does a bind under a hidden directory that is not its own canonical path:
   bubblewrap follows links when it opens a bind's source, and a link one member left in the
   group's volume must never lead a later member's bind into another member's tree. Members run
   one after another, so no member can change a path between this check and the bind;
4. waits for it within its time limit. When the member's first process ends, or the limit
   passes, every process of the member's pid namespace ends with it before the next member
   starts. A member that ends without success while a filesystem it writes is below its reserve
   of bytes or inodes faults: Lean exits 1 on a full volume, and a full volume is no verdict;
5. writes one entry per member to `qed.batch-report/v1` in the report directory: exit code or
   signal, whether the limit passed, wall time, why it did not start or its sandbox did not run,
   and the size and SHA-256 of the member's log, which it writes beside the report with the
   first 4 MiB and the last 1 MiB of the member's output, as a step's log keeps them. A member it
   did not start gets an empty log. The report names the members' sandbox.

Only one member runs at a time, so a member has the pod's whole memory and CPU, as a step pod of
its own has. Memory does not grow with the group's size. This amends ADR 0018, decision 2: the
batch pod's gVisor sandbox serves several commands, all of one account, and each command still gets
a fresh sandbox of its own inside it, which ends with the command.

**What the trusted side reads.** The batch pod's own exit code comes from the API server, as for
every step. When it is not 0, or the report is missing, larger than 1 MiB, does not echo the
plan's SHA-256, names another sandbox than `bwrap-userns` or does not name every member of the
plan exactly once, every member of the batch gets no outcome from it. Otherwise each member's
outcome is its entry in the report, read as the Kubernetes executor reads a step of its own (a
log read back from a pod is never known to be complete), and its log is its log file, whose
size and SHA-256 must match the report, stored and shown as today (untrusted, as every log is).
The worker then copies each member's outputs back and hashes them itself, as for a step of its
own.

### 4. Records

Each member's attestation has the existing format and schema. Each step a batch ran records
`outputs.batch`: `{"id": <random batch id>, "members": <n>, "position": <k>}`, and the step's
`sandbox` names the batch sandbox (`batch:gvisor-qed+bwrap-userns` in Kubernetes). The id lets an auditor see which steps shared a pod. Nothing in
a member's record names another member's inputs, candidate or account. A member whose pair ran
again alone (decision 5) has the record of a pair alone; its group run is abandoned and never
sealed.

### 5. Faults, limits and retries

- **A fault the batch caused runs the pair again alone.** When a batch whose commands share a
  sandbox gives a member's command no outcome of its own (the batch pod failed or its report was
  refused, the member did not start, its sandbox did not run, it reached the batch's time limit,
  which is shorter than its own, or the batch ran out of memory), the member's run in the group
  counts for nothing. That command and every later command of the member fail at once and reach no
  batch, its commands waiting in a batch leave it, and the other members stop waiting for it. The
  group tells the worker before it answers the command and before it forwards any log of the batch
  (`group::SentAlone`), and the worker puts the member back in the queue at once, while the other
  members go on (`jobs::requeue_alone`): its group run is abandoned, its attempt is not used, it
  leaves its group and never joins one again (`jobs.alone_only`), and its lease is no longer
  renewed. It keeps its place in the queue (`run_after` is not moved later), so it waits neither for
  the group run to end nor behind the items of its account accepted after it. The normal claim then
  runs it alone, in a run and a work directory of its own, within the room and a slot of the worker
  that claims it. The run alone starts from nothing the batch left, so it gets exactly what a pair
  alone gets, and no executor has to reset anything. Nothing at the group run's end touches such a
  member's job again, since it may be running alone by then, even on the same worker: a put-back
  matches only the job's claim in its group (`run_group`), so a second try after a write whose reply
  was lost never takes the run alone. The mark holds on every way back to the queue. A room refusal
  later in the group run sends the other members to wait for room and this member back to run alone.
  A worker that stops notes the member when its group sends it alone, before anything is awaited,
  and `jobs::release_held` puts it back marked even when the stop cut its put-back short. A wait for
  room, a lease that ran out and a retried fault keep the mark too. A room refusal says nothing
  about a member: a member whose batch the cluster refused waits for room with the others when the
  group run ends, as every member of a refused run does, unless another batch failed it too. So a
  member that made a batch fail costs each other member of that batch at most one run alone, once.
  This holds for advisory steps too: a fault there does not fault the run, so a retry of the job
  would never come, and the kernel strip would show "no verdict" where the pair alone has one. A
  group therefore never leaves a member a fault, counted or advisory, that the pair alone would not
  have. It costs a whole pair per member a batch failed. `qed_pair_group_reruns_alone_total` over
  `qed_pair_group_members_total` gives the share, and step 3's measurements weigh it. The member's
  held log is dropped, so the abandoned run gets no step log from the batch, and neither does a
  batch that ran beside the one that failed it. Held logs wait in unnamed temporary files, so a
  batch of many members holds little memory; a log that cannot be held makes the outcome not the
  member's own. An executor whose batches share no sandbox (the default `run_batch`) has run each
  command alone already, and its outcomes stand. Decided 13 Dec 2026, in review of step 2.
- **Held logs are bounded per worker.** A worker holds at most 1 GiB of members' logs from shared
  batches (`pair_group::HELD_LOGS_PER_WORKER`), in its `/tmp`. stubbi/cloud
  `deploy/apps/qed/worker.yaml` gives that `/tmp` an emptyDir of 2 GiB, past which the kubelet
  evicts the pod and every run on it is lost; the bound depends on it. A worker runs at most one
  group run per slot, so each group run holds at most 1 GiB over the worker's slots: 128 MiB with
  production's eight (`QED_CLASSES`). Each member of a group run holds at most an equal slice of
  that share across its shared batches in flight: 2.56 MiB at N = 50. A held log is at most twice
  `batch::MAX_MEMBER_LOG_BYTES`, about 10 MiB, one per member per shared batch in flight; at
  N = 50 with six batches at once that would be up to 3 GiB for one group without the share. A
  log that would pass its member's slice cannot be held, so that member runs alone, and the bytes
  a batch held come back when it ends. Build output is the submitter's (`#eval`), so one
  account's logs could otherwise get the worker evicted. With a share per group run they cannot
  make another group's member run alone, and with a slice per member a loud member sends only
  itself alone: it carries the mark and shares no later batch, and the quiet members beside it
  keep their group run. A pool shared by the members would have sent alone whichever member's
  chunk came when it was full. Honest logs are small: a slice of 2.56 MiB is about 440 KiB per
  log with six batches in flight. Rejected: forwarding each member's log from the
  report directory's copy instead of holding a second one. That copy comes from step 3's batch
  Job, which does not exist yet; it would change the executor port from a stream of log chunks to
  files for every executor; and the copy on the worker would need a bound of its own. The share
  is a change inside `PairGroup` that holds for every executor. Decided 14 Dec 2026, step 3
  precondition.
- **Rejected: running only the failed step again alone, inside the member's run.** That is what
  step 1 (#268) did. The step ran again on the paths the batch attempt had written: its standard
  output file, which the local sandbox opens with `create_new`, and its writable directories.
  Those directories hold the step's inputs as well as its outputs (a build's project directory
  holds the sources, its `.lake` the package links), so emptying them would break the step and
  could turn a pass into a failed build. Restoring them to their state before the batch would
  have to happen on the executor's volume, which is the truth in Kubernetes, not on the worker's
  copy: a contract on every executor that shares a sandbox, which no test of the worker could
  check. It would cost one step instead of one pair per member a batch failed.
- A fault of the member's own ends its run as a fault and queues its job again, as today. The
  next attempt is not the first, so it runs alone, with the full limits. A member can therefore
  cost the other members of its batch a pair run again alone (by crashing the sandbox, filling
  the pod's deadline or the volume), never change their verdicts.
- A batch pod gives each member's command `QED_PAIR_GROUP_STEP_SECS` (600 s by default, below
  the step's 1,800 s). A member that reaches it runs its pair again alone with the full limits,
  so its attestation's limits are those of a pair alone. The batch pod's deadline is the sum of
  its members' limits plus the startup margin.
- A shared replay that runs out of memory gets a per-module retry with the step's limit less the
  time already spent (ADR 0026). In a batch, the time spent is the member's own wall time in the
  report. Its wait for the batch to start never counts, so a member waiting behind others does
  not lose the retry a pair alone would get.
- A crashed compiler is a fault. The pilot recorded two `build:solution` crashes (exit codes 139
  and 128, no output) as failed proofs; #267 makes them faults in every run. Groups use the
  pipeline's classification unchanged, so a member gets #267's rule as a pair alone does.

### 6. Group size

Memory does not depend on N (one member at a time). N is bounded by:

- time: a batch takes about N times one member's command, so `N × QED_PAIR_GROUP_STEP_SECS` plus
  the margin must fit a Job's deadline the worker accepts, and the group's latency grows with N.
  The first qualification uses N = 10; N = 50 after the measurements below;
- the run's volume: each member keeps two exports (70 to 83 MB each) and its compiled modules, so
  `QED_VERIFY_VOLUME_SIZE` needs about 200 MB per member: 10 GiB for N = 50;
- staging: a batch's input and output archives grow with N; each member still moves its own
  exports, about 5 s each (ADR 0024);
- the batch's one copy back: `QED_VERIFY_MAX_OUTPUT_BYTES` (4 GiB) bounds what all members wrote
  together. A member's largest step writes an export of up to 83 MB (79 MiB) for
  `v4.33.1-fc-9097e2f9`; the worker counts 128 MiB a member, so 32 members fit 4 GiB;
- the worker's work directory, an emptyDir of 20 GiB whose overflow evicts the worker and every run
  on it: each member's files stay until its group run ends, and at the copy back of its solution
  export the worker holds the challenge export and the solution export twice (archive and
  extraction), about 250 MB. Beside the group runs, one run alone may be copying back a step's
  outputs, which the work directory also holds twice: up to 2 × `QED_VERIFY_MAX_OUTPUT_BYTES`,
  8 GiB for a project's build. The worker counts that one copy back, 256 MiB a member and a group
  run per slot: with `QED_CLASSES` `S=1,M=6,L=1` (8 slots), (20 GiB − 8 GiB) / (8 × 256 MiB) = 6
  members fit.

The worker refuses at start a size above either bound (`Settings::check_batch_pods`), with the
size that fits. The first qualification's N = 10 needs a work directory of 28 GiB
(8 × 10 × 256 MiB + 8 GiB, the emptyDir in stubbi/cloud and `pair_group::settings::WORK_BYTES`
raised together), or a worker with at most 4 slots. N = 50 needs a larger output limit and a larger
work directory, or fewer slots.

Small groups cost nothing in correctness. A lone ready item runs as a group of one, which is a
run of its own.

The pool grows in steps (5 nodes first, because the Hetzner API limit is shared), so the plan is
few runs with large groups. One volume per group run also keeps volume calls to the API low: one
claim and one attach for N pairs instead of N.

### 7. Settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `QED_PAIR_GROUP_SIZE` | 1 | Members of a group; 1 is off |
| `QED_PAIR_GROUP_ENVIRONMENTS` | empty | Environments whose pairs may be grouped |
| `QED_PAIR_GROUP_WINDOW_SECS` | 30 | Longest wait of a batch for more members (1 to 600) |
| `QED_PAIR_GROUP_SETTLE_MS` | 2000 | Quiet time after which waiting batches start (at most the window) |
| `QED_PAIR_GROUP_STEP_SECS` | 600 | A member command's limit in a batch pod (step 3) |

stubbi/cloud turns groups on for `v4.33.1-fc-9097e2f9` after the qualification below. Turning
them off is setting the size back to 1; runs in flight finish as they started.

## Solutions with the same names

Each member has a work directory of its own inside the group's volume, with the paths a pair alone
has: `in/solution/QedSubmission.lean`, `build/solution/out.olean`,
`sealed/solution/QedSubmission.olean`, `exports/solution.ndjson`. Each member's solution is built,
sealed and exported as the module `QedSubmission` in its own tree, against its own sealed
challenge modules, with a `LEAN_PATH` that names only that tree. No process sees two members'
trees, so two `OMA.solution` declarations never meet in one environment. Challenge modules are
built per member as today; a module that an earlier run recorded is reused through ADR 0023, so
pairs that share statements build them once across the cohort.

## What one pod shared by N members changes in the threat model

Today every command is the only workload of its pod's gVisor sandbox. In a batch pod:

1. **Isolation between members rests on gVisor's namespaces as well as on gVisor.** A member's
   code (its macros and `initialize` blocks, which run while Lean elaborates it) runs in a user, pid, mount, ipc and
   network namespace that gVisor implements inside the pod. It sees only its own paths, cannot see
   or signal the supervisor or another member, and has ended, with every process it started,
   before the next member starts. ADR 0006 measured that bubblewrap's user, pid, ipc, uts, cgroup
   and mount namespaces work under runsc and that `--unshare-net` failed there; qualification
   must show the network namespace works with the pinned runsc, or this record needs an amendment
   before production.
2. **A member's exit code comes from QED's supervisor, inside the pod.** The supervisor runs no
   submitted code and holds no credential. A member cannot write the report (no member binds its
   directory) or reach the supervisor's memory (another pid and user namespace). The API server
   still reports the pod's exit code, and a pod that did not end cleanly faults every member.
3. **The blast radius of a sandbox compromise grows from one command to one batch.** Code that
   takes over the Sentry of a batch pod, or gets out of its member's bubblewrap sandbox, can change
   every member's files and report in that pod. Today the same compromise reaches one step of one
   pair. A host escape already reached every pod on its node. Groups hold one account's items, so
   a compromise reaches only inputs that account sent. Records reach further than inputs: a
   challenge module recorded for reuse is reused by every account's runs of its source (ADR 0023).
   So no module built in a batch pod is recorded: its steps record the sandbox
   `batch:gvisor-qed+bwrap-userns`, which ADR 0023 does not count as isolated. Group members still
   reuse modules that runs alone recorded.
4. **Members share the pod's resources, and the group's volume, over time.** One member at a time
   removes contention: the next starts after the last process of the one before has ended. A member
   can leave files only in its own writable paths, and the supervisor checks the volume's free
   space before each member and after one that ends without success; a member below its reserve
   then faults. That check holds only while no other submitted code writes the volume, so a
   group's batch pods take turns on it: at most one runs at a time, while the copies to and from
   the volume, which are QED's own, may run beside it. Otherwise a member of one pod could fill the
   volume while a member of another wrote, free it before that one's check, and turn its full
   volume into a failed build. A turn ends when the worker has seen the pod's container end. A pod
   whose end it did not see (an error from the API server, its own wait running out) may run until
   its deadline, so no later batch pod of the group starts at all: their members run alone, or
   wait for room after a refusal for room. Anything a member does to the pod as a whole (a crash of the
   sandbox, its deadline) is a fault of every member, retried alone.
5. **Nothing a member writes is read as a verdict.** The trusted side reads, per member, the same
   three things as today: its exports, its exit code (now from the report) and the hashes it
   computes over files it copied back itself.

Cross-member attacks the corpus adds (`crates/qed-verify/tests/batch.rs`, in real nested
sandboxes): a member that reads or lists another member's tree; writes another's outputs or
source, directly or through a link of its own; writes the report or another member's log; leaves
a process behind, in its session or a new one, to write after it ended; signals the supervisor;
fills `/tmp`; makes a user namespace of its own; runs past its limit; and hides a path that is a
file. Each fails to reach the other members, and an honest member after it ends as it does in a
batch of its own, with its own output.

## Where the time goes

A model from pair A, per pair, in node-seconds reserved: a pod's share of a node is the larger of
its memory request over 22.3 GiB and its CPU request over 12, times its duration. The 8 steps that
import the library (two challenge builds, both exports, the module check, both counted kernels)
request 10 GiB, a share of 0.448; their container time is 256 s and their overhead 272 s
(34 s a step, of which about 10 s per pair is the two exports' copies, which grow with N). The 5
advisory readers and the comparator request about 1.3 GiB and one CPU, a share of 0.083; their
container time is 99 s (59 s plus 40 s) and their overhead 88 s.

With N members per batch, one at a time (P = 1):

    node-s per pair = h × (262/N + 10 + 256) + 0.083 × (88/N + 99)

| Case | N = 1 | N = 10 | N = 50 |
| --- | --- | --- | --- |
| A. Batches, steps request 10 GiB (h = 0.448) | 252 | 140 | 130 |
| B. Batches, a batch pod requests 6 GiB (h = 0.269) | 158 | 88 | 81 |
| C. B, and 8 members at once in a 10 GiB, 8 CPU pod | 158 | 54 | 35 |
| C, with ADR 0023 reuse and one import per batch pod | | | 23 |

Case C at N = 10: 17.5 + 22.2 + 5.9 + 8.3. Its last row replaces pair A's two challenge builds
(78 s) with the cohort's 0.93 builds a pair after reuse (36 s at 39 s a module) and takes about
20 s of import from each of the five other import-bearing processes.

Case A at N = 1 is today's run: 252 node-s reserved, against the 1,200 node-s a pair that today's
node-hours cost. So 21% of the node time paid for today is reserved by a pod; the rest is nodes
up while their runs wait. Two bounds follow for the cohort: the upper keeps that 21% share, the
lower assumes a queue of large groups keeps the nodes full (reserved time only).

What follows from it:

- Batches alone (case A) cut the cost by 1.8 to 1.9 times: the pod overhead goes, the work stays,
  and the 10 GiB request per step keeps ten of a node's twelve CPUs idle.
- A batch pod's memory can be sized for one member (case B, 2.9 to 3.1 times) because one member
  runs at a time. 6 GiB holds the closure an import maps (#173: a limit below what an import reads
  makes it read again). #195 measured the counted kernels on one ordinary pair
  ([run 48000618986](https://github.com/stubbi/qed/actions/runs/48000618986)): all ten attempts
  passed at 5, 8 and 10 GiB, with cgroup peaks of 606 to 790 MB. ADR 0026 ("Proposed memory
  tier for the exact canary") takes this as evidence on that workload only. It sets no limit for
  other imports, so the batch pod keeps 10 GiB.
- The owner's 7 to 10 times needs several members at once in a pod (case C, 4.7 to 7.2 times),
  sharing the library's page cache and the node's CPUs, and then reuse and one import per pod.

| Cohort at EUR 0.161 a node-hour | Node-s a pair, lower to upper | EUR, lower to upper |
| --- | --- | --- |
| Today | 1,200 | 3,578 |
| A, N = 50 | 130 to 619 | 385 to 1,833 |
| B, N = 50 | 81 to 386 | 240 to 1,144 |
| C, N = 50 | 35 to 167 | 104 to 495 |
| C, N = 50, with reuse and one import | 23 to 110 | 68 to 326 |

Ten days for 66,260 pairs is 276 pairs an hour. The pool grows in steps, 5 nodes first, so 10 days
needs at most 5 × 3,600 / 276 = 65 node-s a pair with idle time: case C at N = 50 with at least
54% of node time reserved, or its reuse row with at least 35%. Few runs with large groups keep
nodes full and queues short, which is what the lower bound needs.

## Order of work

1. **The verifier side** (#268). `PairGroup`, `run_pair_group`, `Executor::run_batch`,
   `outputs.batch`, the supervisor `qed-verify batch` with `Sandbox::Nested`, and the tests
   below. Nothing in the worker calls it, so production does not change.
2. **The worker.** Claiming a group (`jobs.run_group`: a group counts as one run against the
   room of ADR 0029, and its volume as a running run's), the group's volume (one work directory,
   `qed-run-<group>`, with a directory per member), the size, environments, window and settling
   settings, recording each member in its own transaction, running a member a shared batch
   failed back to the queue to run alone, and retrying a faulted member alone. A pending library replay
   (ADR 0048) holds the members of a group as it holds a run alone, and each member names the
   replay set as a run alone does.
   A worker with the Kubernetes executor refuses a size above 1 until step 3, since without the
   batch Job every member's command would run as a Job of its own. Saves nothing until step 3.
3. **The batch Job.** `KubeExecutor::run_batch` as in decision 3: one collect Job in and one out
   for the batch, bubblewrap in the verifier image (ADR 0007), the report read back. Before it,
   CI installs a pinned bubblewrap and runs `tests/batch.rs` as a user other than root with
   `QED_REQUIRE_SANDBOX_TESTS` set. #280 does this with Debian's `bubblewrap` 0.8.0-2+deb12u1 from
   the image's snapshot: the same file, checked by SHA-256, in the image's final stage and in CI.
   Its CVE-2026-87766 is not reachable in a batch pod (ADR 0007, decision 1); bubblewrap 0.12 or
   later comes before step 4.
   Qualify under the pinned runsc: the namespaces,
   `--unshare-net`, the attack tests, then the same 100 pairs alone and in groups of 10 in
   production, and record that runsc reports `f_favail` for the volume. Saves case A. Case B
   waits for a memory measurement beyond one pair: #195 found 5 GiB enough for one pair's
   counted kernels (run 48000618986, peaks 606 to 790 MB), which ADR 0026 does not take as a
   limit for other imports. #195's review adds that the result does not clear #184's
   requirements for independent closures and benchmarks. Before any executor shares a
   sandbox, step 3 needed these (review of
   #274, round 2). #278 does both:
   - **Mark a member alone when the group sends it alone.** The worker writes `alone_only` and
     puts the member back as soon as `PairGroup` marks it, while the other members go on. A room
     refusal in the group run and the release on shutdown (`release_held`) keep the mark
     (decision 5). A member that made a batch fail costs each other member of that batch at most
     one run alone, once, and waits no hours for its run alone to start.
   - **Bound the held logs per worker.** At most 1 GiB per worker, an equal share per group run
     (decision 5, "Held logs are bounded per worker").

   The batch Job (#281, `crates/qed-worker/src/kube/batch.rs`) settles what decision 3 left open. A
   member keeps 1 GiB and 10,000 inodes free on each filesystem it writes. The supervisor may take
   each member's limit and 15 s more (its sandbox's start, the end of its output, its log), and the
   pod 300 s more than the supervisor (its start, the report). The pod requests the largest
   member's memory. A prepared copy-in is dropped: the batch copies every member's inputs at once.
   The supervisor leaves every member's standard output file, empty when the member did not run,
   so that the one copy back never fails for one member's fault. The pod's ephemeral storage is one
   step's 8 GiB and 1 GiB for each member's scratch directory, which it keeps until it ends. A
   group's batch pods take turns on its volume (threat model, item 4); the batches' copies run
   beside them. This costs latency: a group's batches of different classes (the counted kernels,
   the advisory readers) no longer run their pods at once. Each pod still reserves only its own
   share of a node for its own time, so the node-seconds of "Where the time goes" do not change,
   but a group run holds its slot and its volume longer, and more group runs at once keep the
   nodes full. A step a batch pod ran records `batch:gvisor-qed+bwrap-userns`, and no module built
   there is recorded for reuse (threat model, item 3); grouped pairs still reuse modules that runs
   alone recorded. A batch that gives its members no outcome counts in
   `qed_pair_group_batch_failures_total` by cause; `outputs` is the one copy back refusing what the
   members wrote together. The worker refuses a group size above 1 with a Kubernetes executor
   whose batches do not share a pod, and a size its batch pods' copy back or its work directory
   cannot hold (decision 6). Before stubbi/cloud sets a size above 1:
   - Under the runsc stubbi/cloud pins, with a verifier image that has bubblewrap, on a machine
     that is thrown away: `QED_FAKE_CLUSTER_RUNSC=<runsc> QED_FAKE_CLUSTER_ROOTFS=<the unpacked
     image> cargo test -p qed-worker --lib kube::tests::batch` (the batch pod with real nested
     sandboxes), and `tests/batch.rs` run inside a runsc sandbox as uid 65534 with
     `QED_REQUIRE_SANDBOX_TESTS` set (each namespace, `--unshare-net`, `--disable-userns` and every
     attack). ADR 0006 saw `--unshare-net` fail under runsc with bubblewrap 0.9.0; if it still
     fails, every member's sandbox fails, every pair runs alone, and this record needs an
     amendment before production.
   - The nested sandbox needs runsc to leave the pod's seccomp profile unapplied, as stubbi/cloud
     runs it today: containerd's `RuntimeDefault` refuses `unshare`, `mount` and the namespace
     flags of `clone` without `CAP_SYS_ADMIN`, which the pod drops. With `--oci-seccomp`
     (stubbi/cloud#157) every member's sandbox would fail and every pair would run alone; that
     change needs a profile for batch pods first.
   - In one batch pod in the cluster: what `statvfs` reports for the volume and the scratch
     directories (`f_favail`, `f_files`), the pod's peak memory with bubblewrap's `/tmp`, and each
     member's use of its scratch directory against the pod's ephemeral storage.
   - On the worker, per group run: the peak of its work directory (the 20 GiB emptyDir) at the
     copy back of the solution exports, against decision 6's 256 MiB a member, and the alert on
     `qed_pair_group_batch_failures_total` that stubbi/cloud adds before it raises the size.
   - In production: the same 100 pairs alone and in groups of 10 (`QED_PAIR_GROUP_SIZE=10`,
     `QED_PAIR_GROUP_ENVIRONMENTS=v4.33.1-fc-9097e2f9`), compared and measured as "What will be
     measured" says.
4. **Members at once.** P members of a batch at once, P at most the pod's CPUs, after measuring
   whether an import's mapped pages count once in the pod's memory. Concurrent members contend for
   memory and the volume, so only a pass from such a batch is recorded; any other result is checked
   again in a batch with P = 1, and a fault there runs alone. Needs its own amendment. Saves case C.
5. **One import per batch pod**, if the measurements still show import time dominating: a trusted
   process that imports the library modules and forks a fresh process per member before any
   member file is read (ADR 0018's trusted import snapshot). Needs Lean-side changes to the build,
   the exporter and both counted kernels, and its own record. ADR 0026 does not apply across
   members: a process that read one member's unvalidated compiled module must never check
   another's.

## What will be measured

On the same pinned inputs, alone and in groups of 10 and 50: per batch, the Job's scheduling,
container start and collector intervals; per member, its command's wall time from the report, the
nested sandbox's start, and staged bytes; the batch pod's peak cgroup memory; node-seconds per pair
from requests and durations; and the verdict, statement hash, axioms and every kernel's verdict of
each pair alone and in a group, which must be equal. Also the share of members whose pair ran
again alone, and why. A fault rate in groups above the rate alone, or one differing verdict,
stops the rollout.

## Tests

- `pipeline/group_tests.rs`: six members with different outcomes (a pass, a rejected proof, a
  rejected module check, a faulted challenge export, a rejecting counted kernel, an advisory
  kernel out of memory) run in one group; each member's attestation equals its attestation alone,
  apart from times, logs and `outputs.batch`, with one place and with eight, and in a group of
  one. Every command step records its batch, and each member's commands name only its own tree.
  Giving members each other's outcomes fails the test.
- `group.rs`: the batch rules (one command per member, a batch per stage, the three starting rules,
  a member that leaves), that no batch waits longer than the window, and that a member a shared
  batch gave no outcome of its own sends nothing more to batches and must run alone, while an
  outcome of its own stands. The group tells the caller of each such command before it answers it,
  and a log that would pass its member's slice of the group's held bytes sends that member alone and
  gives every byte back. The group tells the member, never its place in the batch, and tells it
  before it forwards any log. A member's slice counts its logs in every batch in flight, and a loud
  member does not send a quiet one alone. The worker's tests run such a member's pair again alone,
  in a run of its own, and abandon its group run; put it back while the other members still run;
  keep its mark through a room refusal in the group run and a worker that stops; and send a loud
  member alone while a quiet one keeps its group run. The core tests keep a member's place in the
  fixed and the elastic claim, and a second put-back leaves alone the run alone that followed the
  first.
- `batch.rs`: the plan's and the report's formats and bounds, a report read back against its
  plan and sandbox, a member without its time or space that does not start, an unsuccessful end
  on a full volume that faults, a member's outcome read as a step of its own with its log's end
  kept, a plan whose member binds what it hides, the report or plan in a member's sight, what is
  never planned, and a report or log that does not match. `local.rs`: hiding fails closed.
- `tests/batch.rs`: the cross-member attacks above. They never run as root, and
  `QED_REQUIRE_SANDBOX_TESTS` turns a skip into a failure.

## Related work

- Depends on ADR 0023 (merged) for challenge reuse across groups, and on #195 (run 48000618986)
  and #190 for the batch pod's memory and the import measurements of step 5. #195 measured one
  pair's counted kernels, so case B also waits for a memory measurement beyond one pair (step 3).
- ADR 0025 (#171): groups keep its decision 4 for each member command (a sandbox per command, the
  same network and admission rules, files moved under gVisor). Its pair p50 under 120 s is a
  latency budget for one pair; groups trade a pair's latency for cost and form only from a queue
  with a backlog.
- ADR 0040 (#203, #209, #216, #219): a group run reserves placement as one run; fewer, longer runs
  need fewer reservations. Groups do not depend on it.
- #222 (pod-free tiny steps), #212 (pod watch wake), #198 (gzip collectors), #244 (export input
  prestage), #173 (exclusive file access): each saves time per Job. Groups pay a Job once per
  batch, so these matter N times less for grouped pairs and as much as before for pairs alone.
- ADR 0028, 0030, 0031 (#172, #179, #180) and #205, #210: independent. Runs with a dependency
  capture or trial are never grouped.
- #150 (non-retryable input-policy faults): a member that faults on its input in a group is
  retried alone only when its fault is retryable.

## Consequences

- A grouped pair waits for its group: its latency grows with N. Single submissions without a
  backlog run as today.
- The supervisor and the nested sandbox become part of the trust boundary and of
  `docs/verification.md`; the verifier image gains bubblewrap in step 3.
- A member can cost the other members of its batch a run of their own. It cannot change their
  verdicts, and it only shares batches with its own account's items.
- The step records of grouped runs carry `outputs.batch`; their `sandbox` names the batch sandbox.
