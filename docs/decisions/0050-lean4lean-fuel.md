# 0050: lean4lean's fuel

Status: proposed, 13 Dec 2026. Amends the counted kernels of v4.33.1 in `docs/verification.md`.
Amended 14 Dec 2026: the counted lean4lean gets lazy delta fuel too (last section).

## Context

lean4lean bounds its work with fuel (`Lean4Lean/FuelConfig.lean` at 61ff34d, the commit QED builds
for v4.33.1):

| Field | Bounds | Default | When it runs out |
| --- | --- | --- | --- |
| `whnf` | definitions one `whnf` call unfolds at its head | 100,000 | `deterministicTimeout` |
| `whnfEager` | the same, under `eagerReduce` | 1,000,000 | `deterministicTimeout` |
| `lazyDelta` | steps of lazy delta reduction | 1,000 | `deterministicTimeout` |
| `recDepth` | nested `whnf`, `isDefEq` and `inferType` calls | 50,000 | `deepRecursion` |
| `etaExpand`, `inductiveFuel` | structural loops | 1,000 | `deepRecursion` |

When a counter runs out, qed-lean4lean prints `at <declaration>: (kernel) deterministic timeout`
(or Lean's message for deep recursion) and exits 1. Lean's own kernel replays with no such bound
(`addDeclCore 0 0`, `Lean/Replay.lean`).

Runs c845ac36 and 91b191fc, two Left to Solve items, ended `fail` on 13 Dec 2026 on
`kernel:lean4lean-4.33.1`. Their solutions decide a search with `decide +kernel`, written in
continuation-passing style, so the whole search is one `whnf` call that unfolds more than 100,000
definitions. Lean's kernel and the three advisory v4.36 kernels accepted them. QED reads every
kernel exit 1 as a rejection. 287 queued items of the same batch need the same search.

Measured with the production `qed-lean4lean` (sha256 `6ef5e1c9…fb82ca`, layer 11 of
`ghcr.io/stubbi/qed-verify@sha256:b0acbcbd…e9a6`), as QED runs it, on core-Lean copies of the
proofs:

| Input | Default fuel | `--config:whnf=1000000000` |
| --- | --- | --- |
| `WalkDefault`: 1,000,000 head unfoldings, which Lean accepts at its default options | deterministic timeout | accepted, 10.2 s |
| One solution's 67 search leaves | deterministic timeout | accepted, 167 declarations, 130 s, 722 MiB |
| The other's 313 search leaves | deterministic timeout | accepted, 659 declarations, 572 s, 721 MiB |
| Erdős 231's loop over the 3^8 words of length 8 | accepted, 44 s, 4,945 MiB | accepted, 48 s, 4,943 MiB |
| Erdős 1's `key` over the 792 5-subsets of `Icc 1 12` | accepted, 10 s, 1,919 MiB | accepted, 10 s, 1,920 MiB |

lean4lean unfolds about 100,000 definitions per second on `WalkDefault`. The Erdős 231 copy needs
a `recDepth` between 12,000 and 15,000, under the default of 50,000.

## Decision

lean4lean's `whnf` fuel is a resource bound, like the step's time and memory limits, and Lean's
own kernel has no such bound. The counted qed-lean4lean runs with `--config:whnf=1000000000` in
`env-v4.33.1-core.json`, and the library profile keeps the flag. The other fields keep their
defaults: no measurement needed more. The amendment of 14 Dec 2026 raises `lazyDelta` as well.

## Consequences

- Raising the fuel cannot make lean4lean accept a wrong proof. Running out only throws, and the
  type checker catches nothing, so the fuel never decides which way a check goes. It lets
  lean4lean finish a computation that Lean's kernel finishes. A computation that needs more than
  10^9 unfoldings in one `whnf` call takes longer than the step's 30 minutes at the measured rate.
  A step past its time limit is a fault, where lean4lean used to stop within seconds: the job is
  tried 5 times, and then the fault sweep runs it every 6 hours, except for candidates from
  `verification-requests`.
- `whnfEager`, the fuel of arguments wrapped in `eagerReduce`, stays at 1,000,000. No measurement
  needed more.
- The attestation records each kernel's command, so a run names the fuel it ran with.
- `kernels_sha256` covers each counted module kernel's command, so it changes. The library replay
  of `v4.33.1-fc-9097e2f9` starts again from its first root under the new key, and the verify jobs
  of that environment wait for it (stubbi/qed#270 estimates 16 to 38 hours). That is intended: a run
  recorded before a replay set is sealed lists nothing (ADR 0048). Earlier runs and replay rows keep
  their records and the command they ran with.
- A known gap remains. A kernel that stops without a verdict, out of fuel or recursion depth, still
  exits 1. A run's kernel step records that as a rejection. A library replay root records it as a
  fault: since ADR 0048's amendment of 14 Dec 2026 it reads lean4lean's
  `at <declaration>: (kernel) …` lines, a stop as a fault and any other kernel error as a
  rejection. Reading a run's kernel log to tell the two apart is unsafe: that log
  is the submission's to shape, through its declarations' names. The follow-up has QED's patched
  kernel mains decide from the exception's constructor (`deterministicTimeout`, `excessiveMemory`,
  `deepRecursion`, `interrupted`, or anything else) and report no verdict with an exit code of its
  own, so the trusted side again reads only an exit code. It must also count as no verdict
  lean4lean's own stops that it throws as `.other` with fixed text: `deep recursion: …`
  (`Inductive/Add.lean`) and `lean4lean does not support … reduction`.

## Lazy delta fuel, 14 Dec 2026

Item arxiv-2201.08908 ended `fail` on `kernel:lean4lean-4.33.1` with `at OMA.disproof: (kernel)
deterministic timeout`. Lean's kernel and the five advisory kernels accepted it. The proof has
`have ab : g 23 ≠ g 41 := proper 138`. Checking it comes down to `(ends 138).1 =?= 23`, entry 138
of a 171-entry `![…]` vector, and lazy delta reduction unfolds `Matrix.vecCons` and `Fin.cons` 138
levels deep to get there. lean4lean counts each step of one lazy delta reduction against
`lazyDelta`, 1,000 by default (`Lean4Lean/FuelConfig.lean:24` at 61ff34d). Lean's kernel runs the same loop with no
count (`type_checker::lazy_delta_reduction`, `src/kernel/type_checker.cpp:1088-1114` at v4.33.1).

Measured with the production `qed-lean4lean` (sha256 `6ef5e1c9…fb82ca`) on the item's two
modules, built again with the production commands, their `.olean` files byte for byte those of
production's run:

| Extra flag | Result |
| --- | --- |
| none | `at OMA.disproof: (kernel) deterministic timeout`, exit 1 |
| `--config:whnfEager=1000000000` | the same |
| `--config:lazyDelta=1250`, `1500` | the same |
| `--config:lazyDelta=2000`, `4000`, `8000`, `16000`, `1000000` | `checked 174 declarations`, exit 0 |
| `--config:lazyDelta=1000000000`, in the run's chain of challenge then solution | `checked 5`, `checked 174`, exit 0, 30 s wall, 18.6 s user, 1,363 MiB anonymous memory at its peak |

The smallest trigger is `theorem ends_138_fst : (ends 138).1 = 23 := rfl`. lean4lean stops on it at
the default and accepts it with `--config:lazyDelta=2000`; `qed-leanchecker` accepts it.

Decision: the counted qed-lean4lean also runs with `--config:lazyDelta=1000000000`, after
`--config:whnf=1000000000`, and the library profile keeps both. `whnfEager` stays at 1,000,000:
raising it changed nothing here. `recDepth`, `etaExpand` and `inductiveFuel` keep their defaults.

Consequences:

- The argument for `whnf` holds for `lazyDelta`. In `Lean4Lean/TypeChecker.lean` at 61ff34d,
  `lazyDeltaReduction` (lines 774-794) and `lazyDeltaProjReduction` (lines 798-812) count
  `fuel.lazyDelta` down and throw `.deterministicTimeout` at 0 (lines 778 and 807). The count only
  decides whether the loop throws. A step does the same with any amount of fuel left. The type
  checker runs in `Except Exception` (line 36) and nothing in it catches the exception. The one
  `try … catch` of the replay (`Lean4Lean/Replay.lean:186`) throws it again as
  `at <declaration>: …`, and QED's main reports it and exits 1. More fuel only lets the loop reach
  the answer where it used to stop. It cannot turn a rejection into an acceptance.
- The passing run took 30 s of the step's 30 minutes. Each step that continues unfolds a
  definition or a projection and puts the result in weak head normal form
  (`lazyDeltaReductionStep`, lines 709-746), the work of one turn of `whnf`'s loop (lines
  531-539). At the 100,000 unfoldings per second measured above, 10^9 steps outlast the time
  limit, so a runaway reduction ends as a fault, as under `whnf`. The rate of lazy delta steps
  itself was not measured.
- `kernels_sha256` changes again, from `c1561f1f…0395d108` to `b5ce57ce…0bbe19e`. Both come from
  QED's `ReplayKernels` and canonical hash, run in a test that was not kept, on the library
  profile, the hashes in `deploy/verify/keyed-binaries.sha256` and Lean's githash `819816b2…`. The
  worker's `library image listed for its replay` line shows the key it uses. The library replay of
  `v4.33.1-fc-9097e2f9` starts again from its first root under the new key, and that environment's
  verify jobs wait for it, as above.
- `deploy/verify/keyed-binaries.sha256` does not change. It keys the binaries, and the binary is
  the same.
