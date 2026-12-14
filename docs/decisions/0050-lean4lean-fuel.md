# 0050: lean4lean's fuel

Status: proposed, 13 Dec 2026. Amends the counted kernels of v4.33.1 in `docs/verification.md`.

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
defaults: no measurement needed more.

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
