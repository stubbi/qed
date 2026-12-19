# Private pair dependency byte materialization (held)

This is a concrete prerequisite for the narrow private immutable-pair
pilot in #221. It adds the worker's byte-copy adapter and a reserved mount
guard. No selector, replay-profile change, job submission, provider
operation outside the existing blob reads, new credential, public API,
publication or verdict path is enabled. The worker does not yet call
the materializer in a run.

## Inputs and scope

A trusted future pilot selector resolves a specific verification-client
owner, current private pair run, exact base verification and attestation
digest, each v1 module key, module name, expected compiled SHA-256 and
byte count, the actual reserved module roots of the environment and
fresh challenge, and an independently pinned QED log public key.
These are operator/worker inputs, not client options. The worker wrapper
derives the existing `qed-run-<uuid>` directory from its configured work
root. It applies the verifier's existing challenge-module path rules.

The destination is checked against the actual running QED pair run,
private candidate, same private batch owner and exact candidate/job
pairing, enabled client, and running job. The run must have no previous
steps or verification. Any populated run owner must match. The
destination is checked both before copying and before handoff. This
does not acquire or replace the worker's job lease. The caller must
already hold that lease, run the approved exact selector before starting
any step, and preserve the independent record fence.

For the initial pilot every part names the same earlier verification
and attestation. The adapter uses `Lookup::KeyVerification` scoped to
the owner, never a preferred/latest record. It independently uses
`authorized_log_evidence` to check the exact sealed passing QED
attestation and its signed log inclusion. Only the same owner's private
base is eligible. A public or different owner's record is refused
even if its bytes or key match. The base and destination environment
IDs must agree. The actual expected key includes the sealed Lean
binary and environment identity; further profile equivalence is a
separate qualification.

The ordinary build's SHA-256, module, key and step are recomputed from
the actual sealed attestation via `module::recordable`, which excludes
reused, unsealed/split or non-Job builds. The inputs and compiled
digest must agree with the scoped artifact row. The row's byte count
must agree with the expected count. The old sealed v3 build output
records a digest but does not record a separate trusted compiled
length or effective import view. The expected count comes from the
trusted pilot plan. Its matching bytes are verified to EOF.
`recordable` and `kernels_accepted` are coarse v1 predicates, not
measured independent checker coverage. Neither a registry row nor a
successful copy implies dependency admission.

## The local copy

At most 16 ordinary parts and 64 MiB combined are read within a
60-second total budget; no retry or alternate locator is used.
These are initial pilot bounds, not general package limits. The path
is derived from the no-traversal ordinary module name and ends in
`.olean`. Toolchain, synthetic root, fixed solution and caller's
actual environment/fresh module roots cannot be shadowed. Duplicate
paths, keys and differently spelled case-folded aliases are refused.

Create `work/verified-deps` exclusively in the canonical worker-owned
run directory. A pre-existing path is refused and never adopted.
Create the private directories and files with owner-only permissions.
For each existing content-addressed blob, consume the bounded checked
stream to EOF with the exact length and SHA-256; write only a freshly,
exclusively created regular file. Re-open it without following links,
check it has one name and the exact length, independently hash its
complete bytes to EOF, then set it to mode 0444. Directories become
0555 after the complete copy. A failure or canceled copy removes the
entire incomplete root. The successful value owns this directory
until all readers finish, with each exact part pin, path, scope,
sealed attestation and verified log inclusion still attached. Dropping
it removes the tree.

The configured work root and its owner are trusted. No other host
writer or subprocess has access to this private staging directory
during materialization. File modes alone do not make data immutable
to the trusted host owner. The copy is never placed in a shared or
pre-existing tenant volume. The content-addressed blob stream is
byte transport only: its complete observed contents are hashed. It
does not authenticate a provider-version receipt or ensure retention
of immutable provider object versions.

## Mount boundary

A reader must name the exact `verified-deps` root as its single
read-only dependency mount. The Kubernetes mount renderer also
checks every command while this reserved directory exists. It
rejects writable, scratch or stdout mounts overlapping that root
or a resolved alias, and additional ancestor, nested or alternate
read mounts. It fails if the root is a symlink or is not a sealed plain
directory. Commands without this reserved root retain the ordinary
mount path, and naming the absent reserved root is refused.

The existing trusted Kubernetes stage collector scans the selected
path, hashes the file contents, and checks its archive. The archive
format preserves size, content digest and executable bit, not the
local 0444/0555 modes. The step's exact read-only PVC subpath mount
protects the collected copy from a step writing it. The worker must
keep the bundle alive for all readers. The pilot is not qualified for
the local executor.

Tests exercise the actual PostgreSQL scoped reader, locally signed
chain, existing CAS stream, checked A/B copy, local mount pathname
guard and partial-bundle cleanup in isolated scratch fixtures. Worker
tests also name the actual rendered read-only subpath and existing
archive round trip. A native macOS worker build remains blocked by the
pre-existing Linux-specific `libc::pipe2` in the verifier crate;
hosted Linux worker tests and the actual gVisor stage/read path remain
required.

## Remaining gate

Before any reduced replay, the approved same-owner trial still needs
an actual qualified effective import-view and check report over these
exact bytes and tool identities, bound to the sealed base run, plus
the independently approved trial record fence. A trusted selector
must recheck the configured profile and exact inputs and ensure every
reader uses the approved mount. Do not infer coverage from file
names, byte identity, v1 metadata, or the existence of a passing
attestation. The materialized object grants no proof pass, dependency
admission, public listing or permission to change which kernels run.
