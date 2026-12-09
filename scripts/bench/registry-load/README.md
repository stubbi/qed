# Bounded diverse client workload

This prepares local artifacts for #234. It sends no requests, reads no credentials, and does not
start a worker or change QED. A plan contains 24 items in seven batch files. The three waves
model 1, 2 and 4 distinct logical clients, with eight items and evenly divided batches in each
wave. The client labels do not create or authorize any account.

## Prepare

Give the script a new local directory. A fresh plan UUID produces new source revision and request
identities; passing the same UUID reproduces the same batch bytes. Existing output directories
are refused, including symlinks. Output contains `plan.json` and one batch JSON per logical
client in each wave. Each file uses QED's existing `qed.verification-batch/v1` API schema and
standalone `qed.source/v1` revision identity.

```sh
python3 scripts/bench/registry-load/prepare.py --out /tmp/qed-load-plan
```

A wave has six ordinary valid proof cases (arithmetic, logic, a binary tree induction, list
induction, a structured data record, and a recursive list algorithm), one intentional type
mismatch, and one exact duplicate of its arithmetic source. Each case has a description, source
revision and expected native result in the plan. The 21 distinct revisions across the three waves
are generated from the exact plan UUID, wave and case. The duplicate has the same source revision
as arithmetic in that wave, with a different item key. It is a duplicate-input control, not an
assumed result-cache hit. An ordinary type error is deliberately included for each matched wave;
it is neither a sandbox fault nor an attack fixture.

## Native compiler preflight

The optional compiler preflight accepts only the exact native Lean 4.36.0 release, commit
`611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`. It starts once per distinct revision, compiles the
fixed sources with no package dependencies, checks for the expected ordinary type mismatch
on the rejected cases, and records actual compiler version and SHA-256, return code, elapsed time
and compiled OLean SHA-256 for passing cases. It writes `native-preflight.json`, input files and
compiler diagnostics under the requested directory. The exact duplicates share their native
preflight result. A mismatched or incomplete preflight fails without writing a success report.

```sh
python3 scripts/bench/registry-load/prepare.py \
  --out /tmp/qed-load-native \
  --lean /path/to/lean-4.36.0/bin/lean
```

The local preflight currently requires macOS `sandbox-exec`; it denies network access and writes
outside the run's own native scratch directory. It uses a fresh HOME and TMPDIR and does not
inherit user configuration, proxy settings or Lean paths. A local regression test exercises the
write and network denial with a harmless file and local socket. Preparation without `--lean`
works independently of the native compiler and sandbox.

```sh
QED_REGISTRY_LOAD_LEAN=/path/to/lean-4.36.0/bin/lean \
  python3 -m unittest discover -s scripts/bench/registry-load -v
```

On 8 December 2026, the exact native release compiled all 18 distinct valid sources and rejected
all three expected type mismatches. The 21 individual compiler calls took a total of 11.029 s
(median 0.314 s) on the local Apple Silicon host. A separate check using the actual Rust
`qed_source::verification::Batch::read` accepted all seven generated batches, 24 items and 21
unique source revisions. These are local correctness and workload bounds, not service timings.

A native compile is not QED verification. It measures neither QED processing nor a kernel-check
profile, and a native pass does not promise that QED will accept or list the source. The actual
QED project pipeline must handle generated unchecked declarations correctly before these
examples can be used to interpret performance. The planned compiler rejection tests the ordinary
build-rejection path; a QED fault, timeout or queue refusal remains a different outcome.

## A later authorized measurement

Preparation never sends requests. The separate measurement command below requires a reviewed
execution and existing credentials. A production measurement needs a separate approved execution plan, qualified current
verifier release, available existing capacity and individual authorized client identities. Review
the wave bounds against each client's existing grant before submitting anything. Wait for the
previous wave to finish before starting the next and stop on an unexpected mistake, capacity
refusal, fault or policy mismatch. Do not convert an error into a larger batch or retry it as a new
request. Retain the exact receipts and signed attestation evidence of any later measurement.

A result report should keep the six fresh proof cases, the ordinary rejection and duplicate
control distinct. Replaying an identical request ID and body tests API idempotency, independently
of the duplicate-input control; neither is a fresh-proof speed measurement. Compare matched
case types across each level with the same image, policy and bounds. Record receipt, queue,
execution, seal and signed-head-ready times separately, actual concurrency, accepted versus
finished counts, resource/placement observations and unexpected outcomes. Eight items per level
are too few to establish a stable p95 or general production capacity claim.

The manifest also names two held, unscheduled workloads: a public Batteries package at an exact
source commit and a future advanced-mathematics cohort. They are not among the 24 items. Qualify
source revision, dependency graph, checker profile and resource budget separately before planning
any such run. No Mathlib package or environment is assumed for the core workload.


## Execute a reviewed production measurement

The separate `measure.py` runner is available for a later approved execution. Its offline
tests do not use the service. Do not run it until the exact production verifier release is
qualified and ordinary capacity is idle. Review the actual grants for **four distinct existing
owners**; four token files alone do not prove owner independence. Client 01 submits 14 items
across all waves, client 02 submits six, and clients 03 and 04 submit two each. The first
wave needs eight allowed in-flight items for client 01. The script does not issue credentials,
change grants, increase capacity, publish proofs or provision infrastructure.

The operator supplies an exact image map from the reviewed deployed release
(`{"web":"…@sha256:…","worker":"…@sha256:…","verify":"…@sha256:…"}`), the independently pinned
32-byte Ed25519 public key as 64 lowercase hexadecimal digits, an absolute trusted OpenSSL
binary and four private regular token files in client-01 through client-04 order. The files
must have no group or world access. Do not copy credentials into command-line arguments,
source control or the evidence directory.

After explicit review, the command is:

```sh
python3 scripts/bench/registry-load/measure.py \
  --plan /path/to/new-prepared-plan \
  --out /path/to/new-private-result-directory \
  --pins /path/to/reviewed-image-pins.json \
  --log-key-hex "$PINNED_ED25519_PUBLIC_KEY" \
  --openssl /absolute/path/to/openssl \
  --token-file /private/client-01.token \
  --token-file /private/client-02.token \
  --token-file /private/client-03.token \
  --token-file /private/client-04.token \
  --confirm-reviewed-24-private-jobs
```

The runner regenerates the entire plan and verifies the exact bytes of every batch before
the first call. It uses the fixed HTTPS origin `qedsquare.com`, no proxy, no redirects and
no retries. Only the existing private verification-batch API calls carry a token. There are
exactly seven fresh POSTs (expect 202), at most four in one wave, and seven deliberate
byte-identical idempotency controls (expect 200 and the same accepted batch and item
identities). This is never a retry of an ambiguous request. Each wave checks the current
deployment image pins, idle queue and signed checkpoint before starting. It waits for all
terminal receipts and validates one exact sealed attestation per item before the next wave.
It does not wait for a new signature between waves. After the three waves, one bounded
signing phase waits for a signed head covering all 24 digests. The initial signed head,
every subsequently observed signed checkpoint, the complete bounded suffix and final
signed head must agree with the independently pinned key. If an earlier head already
covers a measured digest, the runner records its first validated observation. It never
claims inclusion before an observed signed head. The hourly signing cadence is separate
from verification latency.

Polling uses a five-second interval and a 20-minute per-wave submission/poll budget;
the final signed-head phase polls every 30 seconds with one 65-minute budget for all waves. Suffixes are limited
to 4,096 entries in pages of at most 256. Every observed signed checkpoint must agree with
all later suffixes, including between waves. Network operations use a 15-second socket
timeout, a 30-second elapsed check between response chunks, no retry, and response caps (256 KiB for ordinary status/receipt/head responses,
1 MiB for log pages, 4 MiB for attestation responses). The socket and elapsed response
checks are not a process-level hard deadline on DNS or a blocked socket call. The runner
checks the wave deadlines before dispatching subsequent requests. It stops without starting
another wave on an unexpected response, refusal, observed room wait, attempt count,
verdict, identity, policy, timeout or evidence mismatch. Active calls already issued in
the same wave may have been accepted. No new request ID is generated and no server-side
work is cancelled. Preserve partial receipts and reconcile ambiguous requests manually
using the original identities; do not launch a new plan to hide a failed measurement.

Expected passes require the ordinary source subject and exact input bytes, generated
standalone Lake files, pinned core profile and release, QED-operated v3 sealed record,
sandboxed build/export and all six counted kernels, trusted analysis and seal. The
intentional type error must be an ordinary build rejection, with skipped export, analysis
and all six kernels. The exact source was preflighted locally as a type mismatch.
QED's trusted summary for the rejection may name only Lake's final build failure; the
runner does not infer an exact compiler diagnostic from that summary. The empty Lean commit field is permitted only on that pre-export
rejection under the exact pinned image and profile; an accepted run must report the
pinned Lean commit. The owner-scoped evidence binds the exact verification ID and result. The independent
log check reconstructs each entry hash, requires the matching private attestation digest
with a redacted verification ID and result, and verifies Ed25519 signatures with the
operator-supplied key. A service
claim such as `signature_valid` alone does not suffice.

The new private output directory retains receipts, status observations, exact attempt
attestations, checked log evidence, pins and timestamps. It does not contain token
values. `sealed-summary.json` records each wave's completed exact attestation validation.
`complete.json` is written only after all 24 terminal items and the single final signed
inclusion gate pass. Descriptive metrics exclude the type rejection and exact duplicate from
the six fresh successful proof timings in each level. Queue, job, receipt and signed-ready
times remain separate, and the timestamp-derived maximum job overlap is not a measure
of simultaneous sandbox execution. There is no claim of a stable p95 or general capacity
from this small cohort.

Run the offline tests with:

```sh
python3 -m unittest discover -s scripts/bench/registry-load -v
```

The fake service checks the 1/2/4 wave progression, exact idempotency, early stops,
and chain binding without sending requests. A delayed-signer fixture requires all three
waves to complete before the single signing wait. A generated local Ed25519 fixture exercises
signature and key verification. No production measurement has been run by these tests.


## Resume only the observed interrupted first wave

The first actual execution on 9 December 2026 accepted all eight items of wave 1. All
ended in their expected ordinary verdicts (seven passes, one build rejection), each in
one attempt. The measurement stopped during evidence collection because the trusted
build rejection summary was generic rather than the local compiler diagnostic text.
Seven exact sealed attestations were already saved. No second-wave request was issued.
The four original temporary credentials were revoked.

A separately reviewed and authorized resume may use replacement credentials for the
same four already scoped owners. Do not run a new 24-item execution. It accepts only
this interrupted-prefix shape: the exact original plan/pins/key, a prior directory
containing only wave 1, an authentic original signed starting anchor, exact 202 and
200 receipts, a complete bounded terminal poll history, and exactly the seven
originally captured attestations (the duplicate control's attestation is the missing
one). The old evidence directory is read-only and remains unchanged.

Use a **new** output directory, the same plan directory and reviewed image/key pins,
and supply the previous measurement results directory via `--resume-from`, replacing
the normal execution confirmation with `--confirm-reviewed-resume-remaining-16`.
This opt-in first reads the same owner-authorized wave-1 batch for exact identity and
terminal status, then reads all eight exact attempt attestations. The prior seven must
match their original contents and independently recomputed seals. It never issues
a wave-1 POST, including an idempotency POST. Only after those checks does it send the
six original, previously unissued batch identities for waves 2 and 4 (16 new items).
Any later wave directory in the previous measurement, a different receipt or
unverifiable old evidence refuses resume before submitting additional work. This
is not a generic automatic retry or restart mechanism.

The combined report retains the original receipt and terminal times for wave 1.
Its fresh private evidence readback time is recorded as such, and the earlier seven
captured records are marked separately. It binds the original files by SHA-256 and
uses the original signed anchor for the final chain proof of all 24 digests. The script
does not issue or extend credentials; explicit owner authorization and revocation
remain the operator's responsibility.

If the resume stops, preserve both output directories and the exact accepted
receipt identities. Reconcile the server's actual terminal or in-flight work
before deciding what remains; do not repeat the original wave, submit a new
plan or automatically resume again. Revoke the temporary credentials after the
runner has stopped.
