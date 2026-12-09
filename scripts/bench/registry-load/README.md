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

The plan does not contain an uploader, a ramp, credentials, or a loop that submits or retries
requests. A production measurement needs a separate approved execution plan, qualified current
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
