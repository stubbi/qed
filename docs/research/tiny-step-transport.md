# Tiny step transport (held research)

Status: held. No dispatch, admission, storage, quota or verification changes. This note evaluates
the worker at `5684554` and the Cloud proposed placement canary at `937ba8de`. It is not a
qualification of that canary.

## Why measure it

The hosted generic dependency policy replay (run 48091249204, research only) measured two
matched fresh C projects after the immutable base was qualified. The per-module policy pipeline
took 4.959 s and 4.888 s, against 120.853 s and 119.438 s for full replay. Every kernel in the
profile ran. The build, module check, export, analysis and seal ran. The two counted native
module kernels and the five advisory export kernels passed. Each variant in a matched pair
had the same fresh module inventory and export digest. These are hosted runsc results, with
ready dependencies, not Kubernetes queue-to-seal times or public verdicts.

Both fresh Proof.olean files have measured length 4,576 bytes. Both project exports have measured
length 11,576 bytes (13 declarations; the two different statements have different hashes).
Those measurements make a tiny artifact transport worth investigating. They do not measure
the full build tree, describe output, generated configuration, dependency closure, or input
archive. The first collector and volume attachment remain material costs in production.

A separate clean production source-matched sample (observer
`canary-scale-overlap-off-a2-20261208T145647Z`, pr-219681) took 147.681 s execution and
149.615 s total, against GitHub's 121 s execution and 125 s total. It compiled the
solution afresh, reused all challenge modules, and completed in one attempt. It is a
different workload and check policy from the hosted fixture. Subtracting the two timings would not measure Kubernetes
overhead. Nor does the hosted result establish that a different transport will reach 5 s in
production.

## Existing constraints

- `crates/qed-worker/src/kube/spec.rs` constructs one Job per command. Its common pod spec
  currently always includes a run PVC and a temporary emptyDir. Each step mounts only the
  named read and write paths; standard output intended as a file is redirected to its own
  output directory. The admitted library image is mounted read-only, by digest.
- `kube/mod.rs::run_measured` obtains the run volume before staging. It takes memory and
  path claims before dispatch, and stages declared outputs back only through the trusted
  collector. `stage_out` checks an independent archive index, exact chunk lengths, digest,
  bounds and allowed paths before returning files. A successful command with failed output
  collection faults; the command's output does not establish its verdict.
- The Cloud role in `deploy/apps/qed/verify.yaml` has Jobs and PVC create/get/list/watch/delete;
  Pods get/list/watch and pods/log get. It has no exec, Pod creation or Secret access.
  Its Pod admission permits emptyDir, PVC and admitted digest-pinned environment image
  volumes. It requires the pinned verifier image, gvisor-qed runtime, priority, no tokens
  or Secrets. The namespace has restricted Pod Security. The network policies deny
  ingress and egress for build/replay/warm. An emptyDir-only command Job is compatible
  with these volume and permission constraints in principle. This is a manifest reading,
  not an admission or runtime test.
- The existing quota, run-memory reservation, deadlines, concurrency and node pool stay
  unchanged. `run_need` reserves a PVC for every run. Removing a physical PVC would not
  justify changing any of those reservations during a first experiment.
- No checked-in QED pool setting establishes a supported aggregate env/argument payload
  size, API request size or retained log size. An API object size limit alone would not
  establish that the same bytes can reach the container process under k3s, containerd and
  runsc. The QED Pod admission policy does not enforce a tiny payload or log budget.
  The exact limits and their effect on latency need separate measurement.

## Why the existing log path cannot replace collection

The current `kube/cluster.rs::the_pod` selects the first Pod from a Job-name label list.
The ordinary wait path reads the Pod log by name and later obtains terminal status by name.
The first placement trial has an ownership check for its own scheduling cause. It does not
bind the ordinary artifact or log path to the exact created Job and owned Pod UIDs.

`wait_observed` explicitly documents that even clean EOF does not certify stdout before
rotation. `outcome_of` sets `log_incomplete` for every Kubernetes outcome. The pipeline's
ordinary log capture is diagnostic: it retains the first 4 MiB and last 1 MiB in final
storage and can truncate live delivery. Its observed digest does not establish complete
stream capture. Logs never make a passing verdict.

A bounded checksum of returned bytes could establish transfer integrity of those bytes.
It would not establish that they came from the declared output files. Candidate code can
write files and print arbitrary output. The current trust boundary treats those inputs as
untrusted and uses a separate trusted collector to enumerate actual files before preserving
them for independent checking. A framing marker in the same command's stdout, or a digest
made by the command, does not establish equivalent file-inventory provenance. Process
separation inside the current gVisor sandbox is not a demonstrated trusted collection
boundary. Do not route candidate diagnostic output into the worker's artifact tree.

Even an input-only reader needs an independently verified materialization path and the
same read-only/writable path scope as now. A writable emptyDir mounted over a broader tree
does not preserve that scope. No change to the logical paths, ownership, artifact inventory
or immutable dependency checks is justified by the transport size.

The available Pod read permissions are sufficient to investigate stricter identity
binding without requesting new privileges. They do not establish that a complete,
attributable artifact stream exists. A separately qualified channel is necessary before
removing output collection. Do not implement a production decoder or a new verdict path
until this is resolved.

## Bounded offline qualification, if pursued

The first test can use only a fixed public research fixture, not submission traffic.
The production path stays unchanged. Keep every command in a fresh gVisor sandbox.
Do not add a standing holder, a network destination, a token, a credential, pod exec,
or a new RBAC rule.

An input-only reader with no returned files is a smaller independent experiment. Its
trusted worker can already compute the exact expected input hashes before dispatch.
It needs qualified immutable materialization and exact Job/Pod/container readback.
Its result still comes from the corresponding terminal container state. The ordinary log
remains optional diagnostic data. This partial experiment would leave the first PVC and
producer collectors intact; it is not yet the proposed full-run transport.

Any future artifact transport needs all of the following evidence before it can be
considered for a trial:

1. Preflight the full immutable input inventory from the worker, the exact signed
   verifier and admitted dependency closure, and the declared output path set.
   Use a conservative fixed cap over the serialized object and decoded input,
   rather than an API maximum. The actual cap must be measured on the exact
   runtime and include all overhead. Bound the archive, each file, aggregate
   output, stream, memory and deadline independently.
2. Establish exact identity of the created Job, its sole owned Pod and the checked
   container across all reads. Refuse missing, ambiguous or changed identity.
   Establish the terminal state independently of the transport. No log line
   substitutes for an exit code, signal, timeout, module check or kernel result.
3. Demonstrate a trusted collection boundary that can establish correspondence
   between bytes and the exact expected output files. Validate complete framing,
   length, independent hash, inventory and terminal completion before materializing
   files. A clean log EOF alone is insufficient. Publish no partial tree.
   Preserve exact path claims and file limits.
4. Re-run the original module inventory, export, statement and axiom checks, all
   counted and advisory kernel steps, comparator where required, and attestation
   sealing on the same bytes, with no change to their decision rules. Compare
   theorem, export, module inventory and declaration hashes across matched runs.
   Require clean, complete evidence, and repeated fresh runs.
5. Choose the entire experimental route before the first dispatch. Ineligible or
   uncertain preflight selects the existing route. A transport fault after dispatch
   ends that attempt as a fault. There is no silent fallback in a running attempt,
   no shared process between steps and no reuse across submissions.

A later trial needs a new trust-boundary review and two clean independent review
rounds. The experiment is unsuitable for private submissions until a separate data
retention assessment. Plain Job/Pod environment values and arguments are stored by
the control plane and may be retained in backups, audit and diagnostic records. The
Cloud infrastructure configures six-hourly etcd snapshots with retention 28.
Transport bytes cannot be added to recorded command lines, visible logs, metrics or
sealed evidence. No secret, credential or private source should enter this experiment.

## Measurement and decision

Use the same signed runtime, profile, source and ready dependency bytes for the
existing and any experimental route. First establish sizes and timing without changing
the verifier. Record enqueue-to-seal, execution-to-seal and actual fresh sandbox counts.
Measure first Job creation, scheduling, image availability, input materialization,
command runtime, terminal readback, artifact validation and seal. Report the full
setup-inclusive measurement separately from ready-dependency execution. Do not add
overlapping timing intervals or subtract setup from a real user's experience.

A successful tiny trial would remove CSI attachment and collection from its eligible
steps. It would still pay for the individual Kubernetes Jobs, scheduling and fresh
sandbox startup. The 4.9 s hosted result is evidence of the ready policy's compute cost,
not a Kubernetes latency target that this transport is known to meet. A small public
fixture result would say nothing about a large proof, a private source or arbitrary
dependency delivery from the registry.

Decision: no PVC-free output path under the present transport contract. Measure the
actual artifact inventory and the bounded input-only reader first if useful. Prioritize
the full verification policy and the version-fenced immutable dependency registry.
