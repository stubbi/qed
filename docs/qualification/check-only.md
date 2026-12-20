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
| `corpus/refusal-codes.json` | Each reason a check may be refused for, with the codes that stand for it and where they are named |
| `corpus/not-expressible.json` | The attacks of `attacks.rs` that cannot be sent as an export, each with the message that shows it and why |
| `corpus/attacks-rs.json` | Every other test of `attacks.rs`, with the cases that cover it or why it does not apply |
| `corpus.py` | Makes every case's delta export |
| `gate.py` | Draws the cohort, reads the compile path's verdicts, runs the checks and judges them |
| `local-steps.json` | What local mode can run now, and the branch each part waits for |
| `.github/workflows/check-only-gate.yaml` | The workflow that runs it |

## The corpus

Every class of the ADR's Qualification has cases, each named `<class>/<what>`, with the result it
expects: `pass`, `fail`, `refused` or `fault`, a code where the ADR names one
(`export_checks_off`, `in_flight_cap`, `kernel_time_limit`, `environment_defect`,
`entry_not_counted`), the constants a refusal must name, and checks on what the result carries
(an entry marked as a copy, a printed statement, a reused kernel result). A case that may end
refused names the reasons it may be refused for (`refusal`), and `refusal-codes.json` gives the
codes of each reason: the reader's (`docs/export-format.md` on feat/export-delta) and the
intake's (feat/check-intake). A refusal counts only with one of those codes. A refusal of the
request itself (no token, the path off, a malformed request, the in-flight cap) answers no attack.
The attacks translated from `attacks.rs` may end refused for any reason of the reader or a limit
(`any_check_refusal`), or fail, since `attacks.rs` asserts only that they do not pass. A fault
answers no attack: it has no code and no record. A case has a role:
`attack` (must end as expected, never as a pass unless it says so), `control` (a well-formed
submission that must pass) or `setup` (a registry module or statement entry another case imports).

`compile-path-attacks` holds every attack of `crates/qed-verify/tests/attacks.rs`, read from its
table when the corpus is made, and the good pairs of `crates/qed-verify/tests/fixtures`. Each pair
is a challenge module `QedStatement`, sent with its statement entry `QED.Statement.main`, and a
solution `QedSubmission` that imports it. The ADR asks for the attacks "whose solution can be
written as an export". An attack whose solution Lean refuses or does not finish within 120 s, or
whose module `qed-export` refuses, cannot be sent by a client, and the corpus records it as not
expressible. Only the 12 attacks in `not-expressible.json` may be: each entry names the step
that refuses it (`compile`, `export` or `timeout`), a part of the message that shows it, and why.
An attack that is not listed and does not build, or a listed one whose step or message differs,
or a listed one that builds, is an error. The n20 fixture explicitly exits 139. When this leaves no diagnostic, the harness compiles
the same proof without its final exit command in a fresh directory. It requires exit 1 and
the listed failed tactic. A silent exit alone remains an error. A container that Docker could not run (exit 125 to 127),
a time limit (124) and a kill (137) are never taken for Lean's refusal. Only
`a13_never_terminates`, which never finishes by design, may end at a limit: the time limit, or the
container's memory limit when that comes first (its entry lists the second under `also`). A
challenge module or a good pair that does not build is an error as well. Every other attack must
end non-pass, and every good pair must pass with the polarity its test in `attacks.rs` asserts.

`attacks.rs` has tests that are not entries of its `attack!` table: the native attacks (`n08`,
`n10` to `n19`, `n25`, `n26`), the library tests (`l01` to `l19`), comparisons with the project
path and its own controls. `attacks-rs.json` maps each of them to the cases of this corpus that
cover it, or gives why it does not apply to a check of an export (no library replay, no project
path). The tests read `attacks.rs` itself and fail on any test function or `attack!` entry that
neither runs here nor is listed.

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

The pinned workflow and cohort preparation require native `qed-export --delta`
(`qed.delta-export/v1`, `docs/export-format.md`). For exploratory runs on older images,
`corpus.py` without `--require-delta` can still derive a delta from a closure export.
`index.json` records which way the corpus was made, each export's SHA-256 and size, and every case
it could not make with the reason.

```console
$ python3 scripts/qualification/check-only/corpus.py build --require-delta --image "$VERIFY" \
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
`cpu`, `timing`, the fields the case's checks read, and for a check that ran, the run's record:
`attestation` and `attestation_sha256`, as the verifier writes them. A result without a field that
a check reads leaves the case incomplete. It is never a pass.

The judge takes nothing the harness says about itself as evidence of a verdict:

- A pass or a fail is the attestation's `claim.result`, after its digest is computed again. A
  status of pass or fail without the attestation leaves the case incomplete; a status that differs
  from `claim.result`, or a refusal or fault that comes with a record that passed, is a miss.
- The attestation must be the run of the check the gate sent. The gate keeps with each result
  what it sent (`sent`: the export's SHA-256, the path, whether the run is fresh), and the check's
  answer gives its run and check IDs. The record must be QED's own run (`run.runner` is `qed`)
  with that run ID, of an export (`subject.kind`) whose `submitted.sha256` is the export sent,
  with `export_check.check` the check's ID; its first attempt is a batch item exactly when the gate
  sent it to the batch path, where every attempt runs on the batch path; and a fresh check reuses
  no entry (`export_check.reused`). A local step command's result carries `run_id` for this.
  An empty list of attempts requires a counted analysis rejection or a non-fresh check whose
  reused entries name the counted kernel binaries and prior verifications. Neither counts as a
  timing sample.
- A pass, and a fail that a case says every kernel must reject, need each counted kernel of the
  environment's profile, by name (`kernel:lean-4.33.1` and `kernel:lean4lean-4.33.1` for
  `v4.33.1-fc-9097e2f9`), with its verdict in `claim.kernels` and its counted step with an exit
  code. The counted names must match the profile exactly, each once, and the step verdicts must
  match the claim. A pass requires exit 0 and `ok`. A rejection requires a non-zero exit and
  `rejected`. A signal is neither. Polarity and target come from `claim`.
- A forged kernel request (`kernels-accept`, `kernels-reject`) is judged from `kernels`: each
  counted kernel by name with its exit code.
- `round-trip` needs `roundtrip`: per counted kernel, how many mutations it tried, read and
  reproduced, and every one it read must be reproduced. `taken-back` needs `before` and `after`,
  each with `counts`, `listed` and `in_search`. `queued-then-pass` needs `states` and the pass's
  record. `one-starts` needs `items`, each with `started`. `enabled` needs `environment` with
  `serves_export_checks` and `held_for_library_replay`.

The default local configuration has no enabled commands. To exercise the two parser cases,
set `QED_GATE_TABLE` to the independently reproduced FC name-table file on a Linux host with
Docker and Python 3.11 or later. Pull the verifier digest recorded by the corpus in advance.
The adapter verifies the table digest, verifier pin and fixture hashes. It starts networkless
containers with read-only inputs. Use `--timeout 4200` for the local run.

The adapter sends 2,000 distinct seeded mutations of six fixtures through the real reader.
For every accepted mutation it checks the reader's input digest and compares both writers'
output to the complete framed canonical bytes. The separate key-order case requires both
kernels to accept the original. It tests a reordered line against the same kernels.
Lean reports a rule 1 byte mismatch. Lean4Lean can reject the ordering during parsing.
An unrelated error, signal or timeout supplies no rejection evidence. Neither case measures
proof latency or substitutes for the remaining classes or private API runs.

The default availability flags in `local-steps.json` apply without the table. The branch names identify
the components that each adapter needs. Several components have merged, including the slot
manager, registry entries, worker and intake. Their local adapters still need commands that
implement the protocol above. Until a command is configured, the local run records the
affected cases as unavailable. Production qualification also requires the sealed record
endpoint for private checks (PR #375).

```console
$ python3 scripts/qualification/check-only/gate.py run --mode local --corpus /tmp/corpus --out /tmp/gate
$ python3 scripts/qualification/check-only/gate.py report --corpus /tmp/corpus --results /tmp/gate --out /tmp/gate
```

### Production qualification

API mode runs the corpus and the cohort with the account token in `QED_GATE_TOKEN`.
For each check it uploads the export with
`PUT /api/v1/exports/{sha256}`, the bytes as `qed-export` wrote them; asks for the check with
`POST /api/v1/checks` (`environment`, `export_sha256`, `module`, the Lean `source` for display,
`namespace`, registry `imports` by hash, and for a pair `target` with `expected_names`, or for a
challenge `statements`), with an `Idempotency-Key`; follows it on its event stream, or by polling,
to `state: ended` and its `outcome`; and reads the sealed record from
`GET /api/v1/checks/{id}/verification` using the check ID from its status. The batch path uses the
same route for its evidence. It uploads the export and reads the evidence with the `qedv_` credential in
`QED_GATE_VERIFICATION_TOKEN` and sends the same check as an item of `kind: "export"` of
`POST /api/v1/verification-batches`, then reads the item's check from the batch's `checks`. Each
measurement gets a new request ID, which stays the same on retries of that submission. The gate
never has more checks in flight than `--in-flight` (4, the default cap per account), and waits out
every 429 as its `Retry-After` says. Before it sends anything, it reads the deployment's OpenAPI
document and stops unless it has the upload, check and verification endpoints. Every check is private, in the
namespace `--namespace ACCOUNT/RUN` (the account's name first, as the intake requires), with
`fresh: true`, unless the case says otherwise (the `reuse` cases).

The gate matches the check and verification IDs and checks the attestation against the submission,
including the source's UTF-8 byte count and hash and the requested kernel time.
It recomputes the digests of the attestation and its log entry. The report then verifies inclusion
under a signed head, after the timing measurements.
When the check registers a module, its `registry_module.module_sha256` must match every counted
kernel's output. Registration can follow the seal. The gate retries the same check up to six
times without extending the measured seal time. A batch status may list only the first 256 entries.
The gate reads the complete list at `GET /api/v1/checks/{id}` when needed. It resolves a challenge
theorem by its exact name in that module's `entries` and sends its `entry_sha256` as the solution's
target. Missing or ambiguous evidence leaves the case incomplete.

Cases that need the test harness (planted entries, successor environments, defect records,
budgets, forged kernel requests) run in local mode only. The cases of a second account need
`QED_GATE_TOKEN_OTHER` and its own `QED_GATE_NAMESPACE_OTHER` (`ACCOUNT/RUN`). For a private
module imported by hash, the gate repeats the request with an unknown hash and compares the HTTP
status and error body, allowing the echoed hash to differ. This checks response equality. It does
not measure timing differences. Named imports require the local harness because the API only
accepts hashes.
Cases that make a public listing run only with `QED_GATE_ALLOW_PUBLIC=1`.

### Signed log evidence

Pin the deployment's Ed25519 public key independently before qualification. Set
`QED_GATE_LOG_PUBLIC_KEY_FILE` to a local file containing the base64 encoding of the 32 public
key bytes. Compare the full public key with a trusted operator record. A short key ID or a key
fetched alongside the proof cannot establish trust. The report ignores the server's
`signature_valid` and key URL.

The report uses the public endpoints at `--api` (default `https://qedsquare.com`) without
credentials. It reads `/api/v1/log/head` once and pages through `/api/v1/log/entries` from the
earliest check through that head. The `check_log_inclusion` example uses
`qed_core::log::verify_inclusion` once to check the signature and every intervening link.
It checks each expected position, predecessor and digest against those authenticated entries.
The report includes the signed position, digest, key ID and full public key hash. Inclusion
alone cannot rule out a fork or establish that a head is the newest one.

For each API cohort check the report reads the proof or challenge source again from the pinned
checkout and verifies both files in the original `--prepared` directory. The trusted compiler
links the source to the declaration export. QED checks the export and stores the source for display.
The report checks both digests, the module, namespace, direct imports, kernel time, requested claim,
resolved target on a pass, and the path the gate sent it through. A fresh check must have
no reused entries. API corpus checks must match their indexed exports and requested claims.
Every row names its run, whose metadata must be beside the results and agree on the mode.
Regenerate older result files without these run IDs. Keep the original artifacts from the
trusted runner. Log signatures cover attestations, while timing observations, local harness
results and refusals before a run still depend on that runner.

Run the report after a signed head covers the final check. If signing is pending, rerun
the report with the saved results. Missing evidence, a gap, a different key, an unavailable
verifier or a suffix longer than the verifier's 4,096-entry limit prevents qualification.
Keep the resulting `log-proof.json` with the run files. To replay offline, give the report
`--log-proof PATH/log-proof.json` with the same independent key pin. It recomputes the expected
entries from the checks and verifies the proof again.

Production qualification is not a job of the workflow. The repository's policy tests
(`test_pipeline.Secrets`) let secrets reach only the jobs of `images.yaml` and the merge train, on
main; a job that holds the gate account's token needs that policy changed first, which is the
owner's decision. Until then it runs from a machine with Docker, the tokens in its environment,
and the `check-only-corpus` and `check-only-gate-local` artifacts of a dispatch of the workflow
with `library: true` on the commit under qualification:

```console
$ gate=scripts/qualification/check-only/gate.py
$ cargo build --locked --target-dir target -p qed-core --example check_log_inclusion
$ export QED_GATE_LOG_PUBLIC_KEY_FILE=~/.config/qed/trusted-log-public-key.b64
$ VERIFY=ghcr.io/stubbi/qed-verify@sha256:daebbc88276eb7ba85f46fa8c3080ddc2d3c2d1156d653d0f7b057cbdfc9628d
$ export QED_VERIFICATION_TOKEN_FILE=~/.config/qed/compile-path-qedv QED_GATE_TOKEN_FILE=~/.config/qed/gate \
    QED_GATE_TOKEN_OTHER_FILE=~/.config/qed/gate-other QED_GATE_VERIFICATION_TOKEN_FILE=~/.config/qed/gate-qedv
$ python3 $gate baseline --batch BATCH_ID [--batch ...] --out baseline.jsonl
$ git clone https://github.com/lefttosolve2/open-math-agents oma
$ git -C oma checkout 44812125158ab5f428fa97e5b8f7c693a711495a
$ python3 $gate cohort --oma oma --commit 44812125158ab5f428fa97e5b8f7c693a711495a \
    --baseline baseline.jsonl --out cohort.json
$ python3 $gate prepare --cohort cohort.json --oma oma --image "$VERIFY" \
    --env-dir env/v4.33.1-fc-9097e2f9 --out prepared [--shard 0/4]
$ python3 $gate run --mode api --namespace ACCOUNT/gate-1 --hardware cpx52 --corpus corpus \
    --cohort cohort.json --prepared prepared --out api
$ python3 $gate report --strict --corpus corpus --cohort cohort.json --oma oma --prepared prepared \
    --results local --results api --out api
```

1. `gate.py baseline` reads the compile path's verdicts for the environment from the batches named,
   with the `qedv_` credential in `QED_VERIFICATION_TOKEN`. It reads each item's sealed
   attestation, computes its digest again and leaves out an item whose digest differs.
2. `gate.py cohort` draws the pairs from Left to Solve's repository at the cohort's commit, the one
   of the 66,260-pair batch of ADR 0045: the first 1,000 pairs, in the order of the SHA-256 of the
   salt `adr-0056-qualification`, a newline and the proof's path, among the pairs whose compile
   path verdict is a pass or a fail. A pair whose verdict was a fault has nothing to compare with
   and is skipped, and counted. `cohort.json` records the salt, the commit, how many pairs were
   asked for, the drawn pairs with their compile path verdicts, and the walk: every pair looked
   at, in order, with its key and whether it was taken or why it was skipped.
3. `gate.py prepare` builds each pair's challenge modules and solution against the library image
   (its `/opt/env/v4.33.1-fc-9097e2f9` copied out to `env/`) and exports them, as Left to Solve's
   CI would. It stores the exact Lean source beside each export, records both hashes and byte counts
   and names each challenge theorem whose body mentions `sorryAx`. Regenerate older prepared files
   before running the gate. `--shard i/n` splits the work.
4. `gate.py run --mode api` sends the corpus, then each challenge module once with its statement
   entries, then each solution importing them, in the lane and then on the batch path. The gate
   checks both files against the prepared hashes before submission. A missing or changed file or
   a source larger than 256 KiB leaves the pair unqualified and records why. A request
   that fails (a connection error after three tries, a body that is not JSON, a rate limit past
   the deadline) is that check's error, recorded as incomplete; the run goes on.
5. `gate.py report --strict --cohort cohort.json` judges the local and the API results together
   and exits 1 unless the gate passed.

The tokens are read from the environment, or from the file named by the variable with `_FILE`
added (`QED_GATE_TOKEN_FILE`), never from the command line. The client sends them only to the
origin of `--api`, over HTTPS unless it is localhost, and follows no redirect.

## What counts as a pass

The report passes the gate only when all of these hold:

- **Every class passes.** A class passes when each of its cases ran and was judged as expected,
  in local mode or in API mode; a case that ran in both must pass in both. The cases that need the
  test harness run only in local mode, so the production report takes in the local job's results.
  A case that could not run, or whose result lacks what a check reads, leaves its class
  incomplete. The one case that applies only from v4.36, pinned with its condition in `gate.py`'s
  `APPLIES` and left out only while the environment is older, and the attacks that are not
  expressible, are listed and not counted.
- **Cohort parity on both paths.** The report reads `cohort.json` and checks it first: the salt and
  the commit are the ADR's, it asked for at least 1,000 pairs, no drawn pair lacks a compile path
  verdict, and the walk, its keys computed again, is in order and takes exactly the drawn pairs.
  With `--oma`, a checkout of Left to Solve's repository at the cohort's commit with no change to
  its files, the report computes the candidates again as `gate.py cohort` does, and the walk must be
  the first of them in the order of their keys, none left out and none made up. Without it the
  cohort is not judged. `--pairs` can raise the floor of 1,000, never lower it. Then on every drawn
  pair, in the lane and on the batch path each, counted once however many results it has: every pair
  the compile path passed passes here, by the counted kernels of its record, with the same polarity
  (proof or disproof) against the same target, and every pair it failed fails here, or is refused
  for a reason of the export (`any_check_refusal`): a refusal of the request, the account or a limit
  is a miss. A result for a proof that was not drawn keeps parity shut. A pass whose polarity or
  target either path does not record is incomplete. Parity is judged over the API runs' pairs, or
  the local runs' when there are none. A fault here on a pair the compile path judged is a miss;
  those that are `kernel_time_limit` are listed apart, since the gate does not lift the limit. A
  pair whose challenge module did not pass here, or that the client could not build, is incomplete.
- **Decision 10's bars**, judged over the API runs' cohort checks of drawn pairs in the lane, and
  only when every API run says its deployment checks on cpx52 (`--hardware cpx52`) and every
  check's attestation names the host it ran on. Each drawn proof needs one distinct check with
  one fresh attempt in the lane. Each counted kernel must name its slot. A fallback to the
  batch path, a retry or a duplicate measurement leaves the bars unjudged. The report lists the
  hosts alongside the declared hardware. Local runs record the machine they ran on.
  - the p50 time from request to counted result at most 0.97 s. Timing starts at
    `POST /api/v1/checks`, after upload. The check's event stream gives the counted result.
    Until the journal is available, this is the time to the seal. Without an event stream the
    gate polls, every 250 ms by default; a polled time is an upper bound, so a polled p50 over the
    bar is reported as not judged;
  - the CPU per check at most 8 s: the counted kernels' and the reader's CPU as the attestation
    records them, plus 0.3 s for each pod they used, one per kernel slot. The report computes CPU
    from the sealed steps and checks each kernel's CPU against its attempt. Missing or zero CPU
    leaves this bar unjudged. Advisory kernels are reported apart. The gate judges the mean, since the
    capacity it protects is a sum over checks. It reports the p50, the p95 and the maximum too.

The report keeps the available measurements even when a bar is unjudged. See `bars.incomplete`
in `report.json` for the reasons by proof and `results.jsonl` for each check's observations.
The report also gives the p95 time to the counted result and the p50 and p95 time to the seal,
which Work 10 records while the answer waits for the seal. Next to the bars it gives how many
pairs of the walk were left out because their compile path verdict was a fault, and which: the
bars do not cover them.

`gate.py baseline` checks that each attestation's digest matches the attestation it came with.
That shows the item was not changed after it was sealed, not who sealed it: the gate takes the
compile path's verdicts from the deployment it reads them from.

A miss keeps the environment out of `QED_EXPORT_CHECKS` (ADR 0056, Work 10).

## Where the results go

Each run writes `results.jsonl` (one line per check, with the request's case and the result as the
pipeline or the API gave it), `run-<part>-<id>.json` (mode, deployment, environment, hardware, in-flight
cap, the corpus index's SHA-256 and the commit), and the report as `report.json` and `report.md`.

The workflow uploads `check-only-corpus` (the exports and `index.json`, 30 days) and
`check-only-gate-local` (90 days), and writes the report to the run's summary. A production run
keeps its directory (`api` above) with the cohort, the baseline and the prepared exports. The pull
request that adds `v4.33.1-fc-9097e2f9` to `QED_EXPORT_CHECKS` attaches that run's `report.json`
and `run-<part>-<id>.json`, names the workflow run whose artifacts it used, and quotes its `report.md`.
