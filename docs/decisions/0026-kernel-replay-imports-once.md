# 0026: A counted kernel step imports a run's dependencies once

Status: accepted, 7 Dec 2026. Amends ADR 0021, decision 1 (one process per module), and ADR 0022,
decision 1 (the one change to each program). It is item 3 of stubbi/qed#163, and the decision on the
counted kernels' binaries that ADR 0025 (draft, stubbi/qed#171, decision 4) leaves to its own record.
In ADR 0025's order of work it follows item 1 (#164). The shared replay path uses the same
kernel steps and sealed inputs as ADR 0024's parallel graph (#169). ADR 0047 adds stages
between the exact pair and `all`: a list of exact pairs, and every pair of one library image. The
5 GiB tier follows the selector from the first run it selects, so ADR 0047's cohort runs with the
tier and decides whether it stays.

## Context

ADR 0021 runs each counted v4.33.1 kernel of a library environment once for each run module, one
process after another (`qed-leanchecker M`, `qed-lean4lean M`). Given several modules, both
upstream programs replay them in tasks of one process, and each task imports its module's imports
again. A compiled file that is already mapped cannot be mapped again at its address, so every
import after the first reads its files into memory: two modules that import Formal Conjectures took
more than 5.8 GiB and were killed.

Each process imports the module's Mathlib closure again. After ADR 0022 removed the search-path
scan, the counted kernel steps in production on 7 Dec 2026 (`v4.33.1-fc-9097e2f9`, gVisor) took:

| Run modules | Kernel step wall time |
| --- | --- |
| 1 | 39 s |
| 2 | 57 to 134 s |
| 3 to 4 | 178 to 214 s |
| 5 to 6 | 156 to 372 s |

Each import costs 25 to 30 s under gVisor. Over a batch of 12 pairs, the counted kernels were about
40% of all work. Before ADR 0022, #163 measured the same steps outside gVisor at 14 to 22 s a module
for `leanchecker` and 4 to 6 s for lean4lean, against about 2 minutes each inside.

## Decision

1. **One process for all of a run's modules when qualified and enabled.** The verifier image's
   core descriptor marks each capable binary with `shared_module_imports: true`. In its library
   profile the kernel command uses `{modules}` (`Environment::library_profile`). Capability
   alone does not enable shared replay. The trusted worker's `QED_SHARED_MODULE_REPLAY` policy
   defaults to `off`: the same new binary receives one module at a time, in its own process.
   Only the explicit qualification selector or later `all` policy gives the capable binary every
   run module in one process (`qed-leanchecker M1 … Mn`, `qed-lean4lean M1 … Mn`).
   Local verification and environment replay keep the process-per-module mode by default.
   The worker and verifier images can roll out independently. If the mounted descriptor has no
   capability, every worker policy still uses one process per module (`{module}`, ADR 0021).
   An older worker ignores the new capability and continues to give the newer binary one module
   at a time. A module kernel's command must name the placeholder for its capability once, and
   neither form can appear in an export or fresh kernel's command
   (`KernelSpec::check_placeholders`). The step records the actual selected `module_replay_mode`.
2. **One import, an environment per module.** The programs replay the modules one after another.
   For each module, `QedModules.Imports.state` (deploy/lean/replay/QedModules.lean) runs Lean's
   `importModulesCore` on top of every module the process has read already, so only files new to
   the process are read. It then hands `finalizeImport` a state that lists exactly the module's
   import closure, in the order a process of its own would list it. Nothing read is freed until the
   process ends. Each module is replayed against that environment by the programs' own code
   (`Lean.Environment.replay`, `Lean4Lean.Replay.replay`). The kernels, the flags, the output and
   the exit codes stay. `leanchecker` stops at the first module that fails, as the loop of processes
   did. lean4lean goes on to the next module and reports each failure, as upstream does. Both exit
   1 when any module fails.
3. **The change is a patch per program, as in ADR 0022.** `leanchecker.patch` changes the copy of
   the toolchain's `LeanChecker.lean` in place. lean4lean's `replayFromImports` is in its library,
   which the upstream `lean4lean` the build compares against also uses, so `lean4lean.patch` adds
   `replayShared`, a copy of it with the shared import, to the copy of `Main.lean`. The build checks
   the SHA-256 of `Lean4Lean/Replay.lean` (`lean4lean-replay.sha256`) before it applies the patch,
   so a lean4lean commit that changes the copied function stops the build until someone reads it.
4. **The build compares verdicts.** After `same-modules.sh`, the build runs `same-verdicts.sh` for
   each program. It compiles the modules in `deploy/lean/replay/fixtures`, forges four of them with
   `Forge.lean`, and runs 19 cases through the upstream program with a process per module and
   through QED's build with one process. The exit codes must be equal and must be what the case
   expects. A passing case must replay the same modules, and lean4lean must count the same
   declarations. Both programs replay a process's modules in the reverse of the order given
   (`targetModules` is built with `List.insert`, which puts each new module first), and a module's
   environment could only take something from a module replayed before it, so every case of
   several modules runs in both orders: 18 cases, 35 runs. The cases: chains of 1 to 6 modules; a
   diamond; three unconnected modules with different imports; one name in two unconnected modules;
   a run module that declares a name of a library module it does not import; a proof the kernel
   must reject, alone, in the middle of a chain and under a module that imports it; a theorem whose
   name and type another run module declares, with a wrong proof, both when that module stands
   alone and when a third imports it; a module whose constant refers to a library constant it does
   not import, while another run module imports it; a module whose imports declare one name twice;
   and a module with no imports, on which the two programs disagree as they did before. A build
   whose `Imports.state` gives each module every module read before it, except the module itself,
   passes the 19 cases of the first version, which ran each case in one order, and fails
   `QedO1 QedU3` and `QedT1 QedOnT2`: it accepts both. `scripts/tests/test_replay_verdicts.py`
   runs the comparison with stand-in programs, and `scripts/tests/mutate.py` checks that each
   weakening of the comparison, its wiring or the driver fails a test.
5. **The profile keeps its name.** `v4.33-module-replay+v4.36-advisory` checks the same thing.
   The binaries change, so their hashes in the attestation change, and each kernel's `from` and
   `note` say that one process replays the run's modules.

## Why each module's replay is the one a process of its own gives

A process of its own replays module M against `finalizeImport` of `importModulesCore M.imports`. The
shared state differs from that one only in what it holds besides M's closure, and
`Imports.state` leaves that out:

- **The modules.** `importModulesCore` visits the imports depth first, in the order of each import
  list, and lists each module once, after the modules it imports. `QedModules.closure` follows the
  same imports (each module's main data, `ImportedModule.mainModule?`) in the same order. On top of
  the shared state, `importModulesCore` reads every module of M's closure that is not there yet, so
  every module `closure` names is there.
- **Each module's entry.** QED calls `importModulesCore` without a `globalLevel`, so it loads every
  module at the private level: all parts, `import all`, not exported, IR loaded. Those flags do not
  depend on the path that reached a module. Two fields may: `needsIRTrans`, and the `isMeta` of the
  import that first reached the module. `finalizeImport` reads neither, except to copy `isMeta` into
  the header's module list, which name resolution and the compiler read. Neither replay reads it,
  and neither kernel does.
- **The data.** Each module's entry holds the parts read from its file. Where the address of a file
  was taken by another file first, Lean reads it into memory instead of mapping it: the same bytes.
- **What `finalizeImport` reads.** Only the listed modules. So the constant map, `const2ModIdx`,
  `quotInit` (set when M has imports), the module data and the trust level are those of a process
  of its own, and the kernel decides every declaration as that process would.

The likely design in the brief imported the union of the run modules' imports once and replayed
every module into that one environment. The questions it raises, and the answers here:

- **A superset of a module's imports.** Lean's elaborator never refers to a constant outside a
  module's imports, but a build that runs hostile code can write such a module. A process of its
  own rejects it: the constant is unknown. In one environment for all modules the constant would be
  there whenever another run module imports it, and the module would pass (case `QedO1 QedU3`).
  Here each module's environment holds its own closure and nothing else, and the module is rejected
  as before.
- **Name clashes.** `Lean.Environment.replay` skips a theorem whose name, type and universe
  parameters are already in the environment. In one environment, a run module's theorem with a
  wrong proof would be skipped when another run module declared the same theorem (cases
  `QedT2 QedT1` and `QedT1 QedOnT2`). Two run modules that declare one name, or a run module that declares a name of a
  library module it does not import, would be rejected there and pass alone (cases `QedK1 QedK2`,
  `QedU2 QedL1`). Here every case gets the verdict of a process per module.
- **Run modules not connected by imports.** Each gets its own environment. Nothing one module
  declares reaches another unless it imports it, and then as its compiled module, as before.
- **Checks a process of its own made.** `finalizeImport` still refuses a module whose imports
  declare one name twice (case `QedR`). `quotInit` still follows the module's own imports, and
  lean4lean still refuses a module with none that does not declare the quotient (case `QedP0`). A
  module file that is missing or unreadable still fails the step.

No case was found in which the shared import gives a module another environment. A resource
fault in a shared replay can trigger the bounded per-module fallback below. What changes:

- **Memory.** A process keeps every file it read. If a pair's solution imports all its challenge
  modules, the union of their import closures is the solution's closure. That is not a requirement
  for a pair, and same-name comparator modules are evaluated separately. A project need not
  have a root that imports every module, including fetched packages. Modules with disjoint
  closures retain the union of those closures, as well as the data of every replayed module.
  Their peak memory can exceed that of the largest process in a legacy module replay.
- **A run module that another run module imports** is read twice, once to replay it and once as an
  import, the second time into memory. lean4lean frees no module data in this mode: the shared
  import keeps the import names of the module that named them, which live in that module's data.
- **Failures.** A file that cannot be imported ends the process at that module, and the step is
  rejected, as the loop rejected it. A cycle of imports, which only a forged header can make,
  makes `importModulesCore` read the cycle's files again at every level until memory runs out, in
  both. Under `ulimit -v 6000000` upstream `leanchecker`, lean4lean and both QED builds exit 1 with
  `failed to read file`, a rejection. Under a pod's memory limit the process is killed, a fault.
  The loop could have reported an earlier module's rejection before it reached the cycle. Neither
  accepts.

## Measurements

Native: a 2 vCPU VM, warm page cache. Under runsc: release-20261012.0, all processes of a step in
one sandbox, as in a step pod, with the toolchain, the modules and the binaries as read-only bind
mounts. The VM's limit of 20,000 open files does not fit `import Lean` under runsc, so the modules
(`scripts/bench/kernel-replay/modules`) import `Lean.Meta`, 1,520 modules: `QedB1` to `QedB5` with
four declarations each, `QedS3` importing `QedB1` and `QedB2`, and `QedS6` importing all five. 1
module is `QedB1`; 3 are `QedB1 QedB2 QedS3`; 6 are `QedB1` to `QedB5` and `QedS6`. Before: one
process per module, with `qed-leanchecker` and `qed-lean4lean` built at 2125eba, the commit before
this change. After: one process, with both built at this change. The median of three runs, of the
step's wall time and of the peak RSS of its largest process:

| Where | Kernel | Modules | Before | After | Peak RSS before | Peak RSS after |
| --- | --- | --- | --- | --- | --- | --- |
| native | `qed-leanchecker` | 1 | 0.6 s | 0.5 s | 998 MiB | 974 MiB |
| native | `qed-leanchecker` | 3 | 2.0 s | 1.2 s | 998 MiB | 974 MiB |
| native | `qed-leanchecker` | 6 | 2.7 s | 1.0 s | 998 MiB | 975 MiB |
| native | `qed-lean4lean` | 1 | 0.6 s | 0.6 s | 860 MiB | 848 MiB |
| native | `qed-lean4lean` | 3 | 1.6 s | 0.8 s | 861 MiB | 849 MiB |
| native | `qed-lean4lean` | 6 | 2.2 s | 1.1 s | 861 MiB | 849 MiB |
| runsc | `qed-leanchecker` | 1 | 7.1 s | 6.0 s | 1,553 MiB | 1,549 MiB |
| runsc | `qed-leanchecker` | 3 | 22.2 s | 5.7 s | 1,554 MiB | 1,549 MiB |
| runsc | `qed-leanchecker` | 6 | 34.3 s | 8.0 s | 1,554 MiB | 1,548 MiB |
| runsc | `qed-lean4lean` | 1 | 5.9 s | 5.0 s | 1,543 MiB | 1,539 MiB |
| runsc | `qed-lean4lean` | 3 | 17.2 s | 6.4 s | 1,544 MiB | 1,540 MiB |
| runsc | `qed-lean4lean` | 6 | 31.7 s | 5.7 s | 1,545 MiB | 1,541 MiB |

With one module both builds do the same work; the differences there are noise. Under runsc each
module after the first cost 5.2 to 7.6 s before and under 0.8 s after. Commands, with the toolchain
in `/opt/lean/v4.33.1`:

```sh
sh deploy/lean/build.sh leanprover/lean4:v4.33.1 <out> <lean4export at 15f6055>   # qed-leanchecker
# qed-lean4lean: the lean4lean steps of deploy/verify/Dockerfile, at lean4lean 61ff34d
python3 scripts/bench/kernel-replay/measure.py --toolchain /opt/lean/v4.33.1 \
  --before-leanchecker <2125eba>/qed-leanchecker --after-leanchecker <this>/qed-leanchecker \
  --before-lean4lean <2125eba>/qed-lean4lean --after-lean4lean <this>/qed-lean4lean \
  --runsc <runsc> --out results.jsonl
```

Formal Conjectures was not measured with this change. Its library image (2.8 GB compressed, about
5 GB of compiled modules) did not fit the disk budget of the machine the change was made on.
ADR 0021 measured one process of the pair `mo-327780` at 5.3 GiB. The hypothesis for these pairs
is that the shared import will stay near that peak, under production's `QED_STEP_MEMORY`
(10 GiB). Run both kernels on `mo-327780` and the 8-module Erdős 142 pair natively with the
library image on 2 CPU and under the actual gVisor step limits. Record before and after wall
time and peak RSS. The hosted harness records the peak from the enforcing cgroup and the
actual limits. A missing or exceeded bound is a failed hosted qualification. In production,
record the actual enforced cap, termination status, replay coverage and timings from the
sealed run. Where the runtime does not supply a trusted peak cgroup or RSS sample, mark
it unavailable. A successful bounded pod proves the run fit its cap, not what peak it
reached. Never estimate these samples from a log or treat a legacy zero as a measurement.

### Rollout gates

Normal image publication from main automatically sends the verifier to the deployment
repository. The feature therefore ships in stages:

- Require the hosted qualification and the existing verdict and coverage tests before merging.
  Both counted kernels must pass their measured overlapping and independent ordinary
  workloads under the hosted limits, with measured cgroup peaks. This includes the
  actual candidate binaries invoked as singleton processes on the same compiled fixtures,
  under the same 2 CPU / 10 GiB limits, in both native and gVisor containers. The legacy and
  candidate singleton modes must accept with exact replay order and identical lean4lean
  per-module counts; shared mode must accept with complete reverse replay order and the
  same total count. A missing mode or unmeasured bound fails qualification.
- Publish with `QED_SHARED_MODULE_REPLAY=off` (also the default when unset). Production still
  runs the new binary one module at a time. No public request can select shared replay.
- For real production qualification, the operator may set
  `canary:<environment-id>:<library-image-sha256>:<pair-input-sha256>`. The selector matches
  only a pair with the exact deterministic fingerprint in that exact pinned environment.
  The worker computes it itself; it is not accepted from a request. Every other run stays
  per-module. The operator can change the selector for each approved workload and return
  to `off` at any time.
- Record comparable process-per-module and canary runs using the exact required pair inputs,
  actual production gVisor caps and both counted kernels. Confirm verdicts, complete replay
  coverage, fault handling, sealed inputs and times. Qualify ordinary independent and
  bounded-memory workloads below, including the complete fallback. Keep unavailable
  resource measurements explicitly unavailable.
- Do not set `all` until the hosted and actual production gates above and the bounded-memory
  qualification have passed and been recorded. `all` is a further reviewed operator
  configuration change, never part of the automatic image rollout.

The pair input fingerprint is SHA-256 of RFC 8785 canonical JSON with schema
`qed.pair-replay-input/v1` and fields `challenge`, `solution` (each file includes
`module`, `path`, `text`), `target`, `target_module`, `candidates`, `style` and
`theorem_names`. The lists retain their order, with default `statement` style and empty
optional lists as in the verifier spec. Request identity and origin/provenance are not
inputs to the Lean replay and do not enter the fingerprint. The operator can compute it
with `qed-verify pair-fingerprint pair-spec.json` on the normalized `kind: pair` verifier
spec, without running it. The selector binds the environment ID and immutable admitted
library image digest separately.

### Bounded memory for independent closures

The previous command never retained the memory of more than one module replay at a time.
A list of target names is not enough to tell how much memory the shared import will retain,
and parsing untrusted compiled modules on the worker is outside the trust boundary.
Before enabling shared replay for general runs, qualify an ordinary workload with independent
import closures in the actual sandbox. Preserve the legacy behavior for inputs whose individual
module replays fit but whose combined replay would exhaust memory.

On an executor-reported memory-limit fault, the capable module kernel runs the whole ordered
module list again, one process per module, using the same binary, sealed files, read-only
mounts and memory limit. It retries once only when enough time remains for the executor to enforce the original
budget. The Kubernetes executor cannot enforce a pod deadline below 60 seconds; the
fallback observes that minimum instead of letting the executor extend its remaining time.
The step holds its graph place until both attempts end. No partial success from the first
attempt satisfies a check. A kernel rejection, timeout or unrelated fault is final.

The step's command records the first attempt. Its outputs record `module_replay_mode` and,
where a memory-limit fault triggered the fallback, `shared_module_fallback`: the first attempt's
result and resource use, the fallback command and remaining whole-second budget, and the
second attempt's result and resource use when it ran. The modes are explicitly named
`shared` and `per-module`. Kubernetes phase evidence lists all of the initial invocation's
attempts, followed by all of the fallback invocation's attempts, even when the latter
cannot return a process outcome. The fallback evidence records the corresponding attempt
counts in `kubernetes_attempt_counts` (`shared`, `per_module`), with null for unavailable
timings or an invocation that did not run. Partial phase evidence does not establish an
aggregate CPU or peak memory sample. The log contains the output of both attempts in order. When the fallback
runs, its result or executor fault determines the step verdict. The legacy usage fields
sum CPU and wall time and keep the maximum peak memory when both invocations return
an outcome. On a fallback executor error they retain the first invocation's usage.
Use the optional Kubernetes samples to distinguish unavailable resource measurements
from actual zero values. If the executor
refuses an attempt for lack of room, ADR 0029 defers the whole run without sealing or
registering a verdict. The older descriptor never retries a per-module replay in this way.

The fake executor tests cover this path in both sequential and concurrent graphs. They do
not establish real gVisor memory use; that qualification below remains required.

The remaining qualification uses ordinary compiled modules with overlapping and disjoint
dependencies. Compare both kernels' verdicts and replay coverage with a process per module.
Measure a bounded-memory run where the complete shared replay does not fit but each
individual replay does; the complete second attempt must pass without dropping a module.
Record resource use under the production limits. An executor-reported second fault must
stay a fault, as the graph tests assert.

### Proposed memory tier for the exact canary

Hosted run [48000618986](https://github.com/stubbi/qed/actions/runs/48000618986) ran both counted
shared replay kernels at 5, 10, 8, 5 and 10 GiB on the same sealed modules. All ten runs accepted.
The reported peak at 5 GiB was about 0.79 GB, with similar wall time at both limits. This is hosted
evidence on that workload, not a production pod measurement or a limit for arbitrary imports.

Leave `QED_REPLAY_MEMORY_CANARY` unset in production. The proposed `5Gi` setting is accepted only
with the Kubernetes executor, its actual 10 GiB full step limit, and the exact environment,
library digest and pair input fingerprint selected by `QED_SHARED_MODULE_REPLAY=canary:...`.
It sizes only counted module commands that actually use shared import. Ordinary runs, counted
non-module steps and the process-per-module fallback retain their original limits. Other replay
and memory policies do not enable it.

A successful 5 GiB invocation checks the same sealed inputs with the same counted kernel. Any
unsuccessful returned outcome requires one complete invocation of the same command at 10 GiB;
only that result may decide the check. An actual API-reported memory kill is recorded separately
from another failure. Typed executor errors, including refusals for room, propagate. Deduct elapsed
work from the original command budget, round down, and observe the 60 s enforceable pod floor.
Carry an absolute deadline into each full-limit retry, including singleton replay. Recheck the
remaining budget after staging, memory, placement and the final volume lock immediately before
submitting the retry Job. Existing pod and Job deadlines and the Job's startup margin still apply. Insufficient
retry budget is a fault, never a rejection or a reason to try singleton replay at 5 GiB.
If the full shared attempt runs out of memory, its complete per-module fallback uses 10 GiB as
before and takes the remaining budget. Keep all attempt timings and status in order. The
`replay_memory_canary` evidence on the low attempt records its failure category, whether full
retry was elected, and the remaining whole seconds. The full retry records its recomputed
`full_retry_timeout_remaining_secs` before submission if that point is reached. The tier canary's
final diagnostic uses only the last invocation's bounded prefix; the captured log keeps the
observed bytes of all attempts.

Before setting 5 GiB, verify this exact code, images and sealed pair in the production gVisor
pool after a matched full-limit baseline. Check verdict, complete coverage, limits, fault
handling and combined elapsed time, with fallback evidence for any unsuccessful trial. Leave
unmeasured runtime resource values unavailable. Do not generalize the tier from this canary;
revert the setting to return to full-limit replay.

## Consequences

- A shared counted kernel step in a library environment costs one import of the run's closure,
  a `finalizeImport` per module, and the replay of the run's own declarations. Removing the
  per-module import reduces one of the costs behind ADR 0021's estimate of about 80 modules
  within the 30-minute step. The new limit has not been measured.
- When one run module imports the others, the import closure stays bounded by that module's
  closure. The other target module data also stays resident, so peak memory must be measured.
- A capable binary supports passing all roots to one process per kernel. Local environment
  replay remains one process per root by default.
- The core environment's `fresh` kernels run the same binaries with `--fresh`, whose path this
  change leaves as it was. Its attestations name the new binaries and `from`.
- The image build runs `same-verdicts.sh` twice, about 30 s each on 2 vCPU.
- Not verified: the step times and peak memory with Formal Conjectures, natively and under gVisor
  on a Lean node, and the memory of a run whose modules have large disjoint closures.
