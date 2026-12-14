# 0050: lean4lean's fuel, and a kernel that stops without a verdict

Status: proposed, 13 Dec 2026. Amends `docs/verification.md`, "Step verdicts and the run's result"
and the counted kernels of v4.33.1.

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
(or Lean's message for deep recursion) and exits 1. The fuel never makes lean4lean accept: it
throws. Lean's own kernel replays with no such bound (`addDeclCore 0 0`, `Lean/Replay.lean`).

Runs c845ac36 and 91b191fc, two Left to Solve items, ended `fail` on 13 Dec 2026 on
`kernel:lean4lean-4.33.1`. Their solutions decide a search with `decide +kernel`, written in
continuation-passing style, so the whole search is one `whnf` call that unfolds more than 100,000
definitions. Lean's kernel and the three advisory v4.36 kernels accepted them. `classify_kernel`
read every exit 1 as a rejection, and its reason was a line of the log that was not the error (a
timing line, `checked 25 declarations`). 287 queued items of the same batch need the same search.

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

1. **The fuel is a resource bound,** like the step's time and memory limits. The counted
   qed-lean4lean runs with `--config:whnf=1000000000` in `env-v4.33.1-core.json`; the library
   profile keeps the flag. The other fields keep their defaults: no measurement needed more.
2. **A kernel that stops without a verdict is a fault.** A kernel step that exits 1 is a fault when
   QED read its whole log, a line of it is a stop, and every other line is one the kernels print
   without a verdict. A stop is one of Lean's whole messages for a kernel out of time, memory or
   recursion depth, lean4lean's for its fuel of nested inductive types, or lean4lean's
   `does not support 'reduceBool …' reduction` (or `reduceNat`), on its own line, after
   `uncaught exception: ` or after `at <declaration>: `. The other lines are lean4lean's timing
   lines, its count of checked declarations, a kernel's header before a module's error, and Lean's
   note of the declaration it was replaying (`pipeline::kernel_log`). Any other line keeps the
   rejection. So does a log that was cut at 256 KiB or arrived incomplete.
3. **The reason names the error,** the first line that is none of those, or the stop.

## Consequences

- Raising the fuel cannot make lean4lean accept a wrong proof. It lets lean4lean finish a
  computation that Lean's kernel finishes. A computation that needs more than 10^9 unfoldings in
  one `whnf` call takes longer than the step's 30 minutes at the measured rate, and ends as a time
  limit.
- Running out is no verdict. The step is a fault, which is retried and never passes.
- The attestation records each kernel's command, so a run names the fuel it ran with.
- `kernels_sha256` covers each counted module kernel's command, so it changes. The library replay
  of `v4.33.1-fc-9097e2f9` starts again under the new key. Earlier runs and replay rows keep their
  records and the command they ran with.
- A declaration's name can hold any text, newlines included, so a submission can print any line
  in the log. It can only add lines. A rejection's own line is never one of the lines above, so a
  printed line can turn a stop into a rejection of the submitter's own run, never a rejection into
  a fault.
- The library replay judges roots with its own classifier, unchanged here. It knows only lines
  that start with `(kernel) `, and lean4lean writes `at <declaration>: (kernel) …`, so in a root
  every lean4lean exit 1 is a fault, a rejection included. Changing that changes
  `library_replay::RULES` and is a change of its own.
