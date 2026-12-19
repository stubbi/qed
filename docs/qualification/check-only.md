# Qualification of checks of submitted declarations

ADR 0056 (`docs/decisions/0056-check-submitted-declarations.md`) adds the `export` kind: a client
compiles its module, runs `qed-export --delta` and sends the export, and QED checks it without
compiling. The kind stays off until `QED_EXPORT_CHECKS` names an environment. Work step 10 names
`v4.33.1-fc-9097e2f9` there only when its Qualification gate and both bars of decision 10 pass.
This page says how that gate is run, what counts as a pass and where the results go.

The tool is in `scripts/qualification/check-only/`:

| File | What |
| --- | --- |
| `corpus/classes.json` | The 20 classes of the ADR's Qualification, each with the Work steps that add its cases, plus `controls` and `compile-path-attacks` |
| `corpus/cases/*.json` | The cases: what each submits, the result it expects, and what it needs from the pipeline |
| `corpus/lean/QedGate/*.lean` | The Lean modules the client-side exports are made from |
| `corpus/lean/world/` | The libraries and entries of the cases that need a successor environment (Work 8) |
| `corpus.py` | Makes every case's delta export |
| `gate.py` | Draws the cohort, reads the compile path's verdicts, runs the checks and judges them |
| `local-steps.json` | What local mode can run now, and the branch each part waits for |
| `.github/workflows/check-only-gate.yaml` | The workflow that runs it |

## The corpus

Every class of the ADR's Qualification has cases, each named `<class>/<what>`, with the result it
expects: `pass`, `fail`, `refused` or `fault`, a code where the ADR names one
(`export_checks_off`, `in_flight_cap`, `kernel_time_limit`, `environment_defect`,
`entry_not_counted`), the constants a refusal must name, and checks on what the result carries
(an entry marked as a copy, a printed statement, a reused kernel result). A case has a role:
`attack` (must end as expected, never as a pass unless it says so), `control` (a well-formed
submission that must pass) or `setup` (a registry module or statement entry another case imports).

`compile-path-attacks` holds every attack of `crates/qed-verify/tests/attacks.rs`, read from its
table when the corpus is made, and the good pairs of `crates/qed-verify/tests/fixtures`. Each pair
is a challenge module `QedStatement`, sent with its statement entry `QED.Statement.main`, and a
solution `QedSubmission` that imports it. The ADR asks for the attacks "whose solution can be
written as an export". An attack whose solution Lean refuses or does not finish within 120 s, or
whose module `qed-export` refuses, cannot be sent by a client, and the corpus records it as not
expressible, with Lean's or qed-export's message; the report lists it as not applicable. Any other
failure is an error that keeps the gate shut: a container that did not run, a challenge module or
a good pair that did not build. Every other attack must end non-pass, and every good pair must
pass with the polarity its test in `attacks.rs` asserts.

### How the exports are made

`corpus.py build` makes each case's export:

- **core** (needs Docker and the pinned verifier image): each module of `corpus/lean/QedGate` is
  compiled with the image's Lean v4.33.1 in a container with no network, a read-only root and the
  user nobody, as a step pod runs, and exported with the image's `qed-export`. Only the unit's own
  directory is mounted, writable and the working directory, so that a module that writes files as
  it compiles, as a client's machine would let it, can. The case's
  `mutate` list then changes the export as an attacker would: a declaration renamed to a library
  name, a recursor rule swapped, a binder kind changed in an `extern` line, a `quot` line added,
  and so on. The attacks of `attacks.rs` are made the same way, each pair in a directory of its
  own that no other build can write to.
- **synthetic** (no Lean): the malformed and oversized exports. They are built from the image's
  Lean commit, so that a header is refused only where a case means it to be.
- **library** (needs the library image as well, with `--env-dir`): the one case that uses a
  library theorem resting on `sorryAx` as a lemma. `corpus/lean/tools/FindNames.lean` takes the
  first Formal Conjectures module, in the order of its path, that has such a theorem without
  universe parameters, and a module of the client's uses it. The workflow makes it when dispatched
  with `library: true`.
- **world** and **pending**: not made by `corpus.py`. `world` cases need a successor environment,
  a kernel defect record or a second account, which local mode will set up once Work 8 lands. The
  one `pending` case, lean4lean `ba5cc53`'s recursor, needs its Lean source reviewed into
  `corpus/lean` first. Until it is, the class `others` cannot pass, and so neither can the gate.

Exports are in the delta format of `qed-export --delta` (`qed.delta-export/v1`,
`docs/export-format.md` once feat/export-delta merges). Until the pinned image's `qed-export` has
`--delta`, `corpus.py` cuts the delta from `qed-export`'s whole export of the module, as Work 1
measured it: the module's own declarations, and an `extern` line for each constant they name.
`index.json` records which way the corpus was made, each export's SHA-256 and size, and every case
it could not make with the reason.

```console
$ python3 scripts/qualification/check-only/corpus.py build --image "$VERIFY" \
    --tiers synthetic,core --out /tmp/corpus
```

## Running the gate

`gate.py classes` lists every class, how many of its cases can run now and what the rest wait for.

### Local mode

Local mode runs each case through one-shot step commands, as the batch path runs a check
(decision 12). `local-steps.json` names the command for each kind of case:

| Command | Reads | Used by |
| --- | --- | --- |
| `check` | a check request: the export, the module name, imports, target, statements, namespace, visibility, kernel time, path | most cases |
| `kernel_request` | a framed kernel request built from the case's exports, changed as the case's `forge` says | `slot-forgery`, the entry cases of `forged-inductive`, `ahead-of-release` |
| `roundtrip` | the parser cases' exports and a seed | `parser/differential-fuzz` |
| `world` | a case that sets up environments, defect records, accounts or load | `kernel-change`, `library-value-changed`, `cascade`, `account-limits` |

Each command reads one request (`qed.gate-check-request/v1`) as JSON on standard input and writes
one result as JSON on standard output: `outcome`, `code`, `message`, `names`, `registry_module`,
`kernels` (each with `name`, `exit`, `cpu_ms` and `counts`), `cpu`, `timing`, and the fields the
case's checks read. A result without a field that a check reads leaves the case incomplete. It is
never a pass.

Today every capability in `local-steps.json` is `ready: false` and no command is set, because the
work they need is on branches that have not merged: the reader's delta mode (feat/export-delta),
the kernels' export input (feat/kernel-export-input), slots (feat/kernel-slots), registry entries
(feat/registry-entries), the run kind (feat/check-run) and the intake (feat/check-intake). As each
merges, its pull request or the next sets `ready` and the command. Until then the local run
records every case as not runnable, with what it waits for.

```console
$ python3 scripts/qualification/check-only/gate.py run --mode local --corpus /tmp/corpus --out /tmp/gate
$ python3 scripts/qualification/check-only/gate.py report --corpus /tmp/corpus --results /tmp/gate --out /tmp/gate
```

### Production qualification

API mode runs the corpus and the cohort through a deployed environment's public API, the way a
client would. It uses only the public API, with an account token from `QED_GATE_TOKEN`. It sends a
draft of kind `export` to `POST /api/v1/native/projects/{project}/drafts` and follows it to its
counted result and its seal, and sends the same item to `POST /api/v1/verification-batches` for
the batch path, with the `qedv_` credential in `QED_GATE_VERIFICATION_TOKEN`. It never has more
checks in flight than `--in-flight` (4, the default cap per account), and waits out every 429 as
its `Retry-After` says. Before it sends anything, it reads the deployment's OpenAPI document and
stops if the draft endpoint has no `export` kind. Every check is private, in a namespace of its
own for the run, with `fresh: true`, unless the case says otherwise (the `reuse` cases).

Cases that need the test harness (planted entries, successor environments, defect records,
budgets, forged kernel requests) run in local mode only. The cases of a second account need
`QED_GATE_TOKEN_OTHER`. Cases that make a public listing run only with `QED_GATE_ALLOW_PUBLIC=1`.

Production qualification is not a job of the workflow. The repository's policy tests
(`test_pipeline.Secrets`) let secrets reach only the jobs of `images.yaml` and the merge train, on
main; a job that holds the gate account's token needs that policy changed first, which is the
owner's decision. Until then it runs from a machine with Docker, the tokens in its environment,
and the `check-only-corpus` and `check-only-gate-local` artifacts of a dispatch of the workflow
with `library: true` on the commit under qualification:

```console
$ gate=scripts/qualification/check-only/gate.py
$ VERIFY=ghcr.io/stubbi/qed-verify@sha256:daebbc88276eb7ba85f46fa8c3080ddc2d3c2d1156d653d0f7b057cbdfc9628d
$ QED_VERIFICATION_TOKEN=qedv_... python3 $gate baseline --batch BATCH_ID [--batch ...] --out baseline.jsonl
$ git clone https://github.com/lefttosolve2/open-math-agents oma
$ git -C oma checkout 44812125158ab5f428fa97e5b8f7c693a711495a
$ python3 $gate cohort --oma oma --commit 44812125158ab5f428fa97e5b8f7c693a711495a \
    --baseline baseline.jsonl --out cohort.json
$ python3 $gate prepare --cohort cohort.json --oma oma --image "$VERIFY" \
    --env-dir env/v4.33.1-fc-9097e2f9 --out prepared [--shard 0/4]
$ QED_GATE_TOKEN=... QED_GATE_TOKEN_OTHER=... QED_GATE_VERIFICATION_TOKEN=qedv_... \
    python3 $gate run --mode api --project PROJECT --hardware cpx52 --corpus corpus \
    --cohort cohort.json --prepared prepared --out api
$ python3 $gate report --strict --corpus corpus --results local --results api --out api
```

1. `gate.py baseline` reads the compile path's verdicts for the environment from the batches named,
   with the `qedv_` credential in `QED_VERIFICATION_TOKEN`. It reads each item's sealed
   attestation, computes its digest again and leaves out an item whose digest differs.
2. `gate.py cohort` draws the pairs from Left to Solve's repository at the cohort's commit, the one
   of the 66,260-pair batch of ADR 0045: the first 1,000 pairs, in the order of the SHA-256 of the
   salt `adr-0056-qualification`, a newline and the proof's path, among the pairs whose compile
   path verdict is a pass or a fail. A pair whose verdict was a fault has nothing to compare with
   and is skipped, and counted.
3. `gate.py prepare` builds each pair's challenge modules and solution against the library image
   (its `/opt/env/v4.33.1-fc-9097e2f9` copied out to `env/`) and exports them, as Left to Solve's
   CI would. `--shard i/n` splits the work.
4. `gate.py run --mode api` sends the corpus, then each challenge module once with its statement
   entries, then each solution importing them, in the lane and then on the batch path. A request
   that fails (a connection error after three tries, a body that is not JSON, a rate limit past
   the deadline) is that check's error, recorded as incomplete; the run goes on.
5. `gate.py report --strict` judges the local and the API results together and exits 1 unless the
   gate passed.

## What counts as a pass

The report passes the gate only when all of these hold:

- **Every class passes.** A class passes when each of its cases ran and was judged as expected,
  in local mode or in API mode; a case that ran in both must pass in both. The cases that need the
  test harness run only in local mode, so the production report takes in the local job's results.
  A case that could not run, or whose result lacks what a check reads, leaves its class
  incomplete. The one case that applies only from v4.36, and the attacks that are not expressible,
  are listed and not counted.
- **Cohort parity on both paths.** On at least 1,000 drawn pairs, in the lane and on the batch path
  each: every pair the compile path passed passes here, with the same polarity (proof or disproof)
  against the same target, and every pair it failed fails or is refused here. A pass whose
  polarity either path does not record is incomplete. Parity is judged over the API runs' pairs,
  or the local runs' when there are none. A fault here on a pair the compile path judged is a
  miss; those that are
  `kernel_time_limit` are listed apart, since the gate does not lift the limit. A pair whose
  challenge module did not pass here, or that the client could not build, is incomplete.
- **Decision 10's bars**, judged over the API runs' cohort checks in the lane, and only when every
  API run says its deployment checks on cpx52 (`--hardware cpx52`):
  - the p50 time from request to counted result at most 0.97 s. It is timed from the request to
    the counted result on the draft's event stream. Where the deployment gives no event stream the
    gate polls, every 250 ms by default; a polled time is an upper bound, so a polled p50 over the
    bar is reported as not judged;
  - the CPU per check at most 8 s: the counted kernels' and the reader's CPU as the attestation
    records them, plus 0.3 s for each pod they used, as decision 10's model adds. Advisory kernels
    are reported apart. The ADR names no statistic, and the gate judges the mean, since the
    capacity it protects is a sum over checks. It reports the p50, the p95 and the maximum too.

The report also gives the p95 time to the counted result and the p50 and p95 time to the seal,
which Work 10 records while the answer waits for the seal.

A miss keeps the environment out of `QED_EXPORT_CHECKS` (ADR 0056, Work 10).

## Where the results go

Each run writes `results.jsonl` (one line per check, with the request's case and the result as the
pipeline or the API gave it), `run-<part>.json` (mode, deployment, environment, hardware, in-flight
cap, the corpus index's SHA-256 and the commit), and the report as `report.json` and `report.md`.

The workflow uploads `check-only-corpus` (the exports and `index.json`, 30 days) and
`check-only-gate-local` (90 days), and writes the report to the run's summary. A production run
keeps its directory (`api` above) with the cohort, the baseline and the prepared exports. The pull
request that adds `v4.33.1-fc-9097e2f9` to `QED_EXPORT_CHECKS` attaches that run's `report.json`
and `run-<part>.json`, names the workflow run whose artifacts it used, and quotes its `report.md`.
