# 0031: Delivering library modules to steps and to users

Status: proposed, 7 Dec 2026; revised for #181. Delivers the files ADR 0028 records and ADR 0030's
runs build. Takes ADR 0032's layout (#178) for registry environments. Amends ADR 0008, section 3
(the worker's library mounts), ADR 0019 (library images) and ADR 0025, items 8 and 11 of its order of
work, which assume today's library image. Builds on ADR 0025 (decisions 2 and 6) and the page
cache measurement of #173, a pull request closed unmerged. The order of work is #175.

## Context

- **Arbitrary packages.** Mathlib and Formal Conjectures are the first large workloads (#181).
  They have no special place in the proposed resolver. A proof using a different library or
  only the toolchain takes the same path. At present an operator chooses and admits an environment
  image for each closure. Rebuilding or admitting an entire image for every dependency combination
  would put the number of supported environments behind both a storage limit and a human queue.
- **Image volumes.** Today a library image is mounted read-only in each step and the worker
  (ADR 0008, section 3). Pod Security `restricted` allows `image` and `csi` volumes and refuses
  `hostPath` (Kubernetes v1.36.0 `check_restrictedVolumes.go:94-109`). The admission policy in
  `qed-verify` admits only the library digests in its parameter (stubbi/cloud
  `deploy/apps/qed/verify.yaml:33-34, 135-143`); `qed-library-warm` reads `library.json`
  (`warm.yaml:102`).
- **Lookups.** Lean finds a module in the first search-path entry that holds a directory `<Root>`
  or a file `<Root>.olean` (v4.33.1 `src/Lean/Util/Path.lean:61-65`). ADR 0032's native trace
  of `import Mathlib` counted 269,316 failed `statx` calls with one directory per package, 7,232
  with one directory for the whole library placed first. The proposed delivery must retain that
  layout. Its own timing and disk cost have yet to be measured.
- **Page cache.** A read under gVisor fills the node's page cache, and the pages outlive the
  sandbox. Under a 64 MiB limit the reader's cgroup reclaimed its own pages as it read; under
  2 GiB it left the whole measured closure. Measured in #173 (closed unmerged, head 745395f):
  after a read of the 1.46 GiB Ring closure, the next import filled 454 and 656 MiB of page cache
  under 64 MiB and none under 2 GiB. The commands are in `scripts/bench/gvisor-imports/README.md`
  ("Page cache warm-up").
- **Lake's cache** at v4.33.1 and v4.36.0 checks a download only against a 64-bit hash
  (`src/lake/Lake/Build/Trace.lean:100-101`, `Config/Cache.lean:553-559`). v4.33.1's
  `lake cache get <mappings>` writes the mappings into the root package's scope (`CLI/Main.lean:497`)
  before it downloads (`:499`), and refuses `--mappings-only` with a file (`:478-479`).

## Decision

### 1. Resolve a pinned closure from the registry

A submission names a Lean toolchain and its dependencies, explicitly for a standalone proof or
from a native project's source and Lake manifest. The resolver pins the full toolchain manifest,
its SHA-256, Lean Git hash and platform, including the Lean and Lake binaries, toolchain modules
and parts, libraries and other build artifacts. It also pins the build profile: the toolchain
and build tools, build image digest, flags and configuration that may change the output bytes.
Both manifests use canonical JSON and exact SHA-256s. It resolves
each repository, commit, package name and subdirectory against immutable source and dependency
pins; a tag or branch is resolved to a commit before any build is queued. Every transitive
dependency has an immutable identity. No implicit package is
added. The resolver never executes a lakefile on the worker.

The resolver uses Lake inside an isolated resolution step when discovery needs to run package
configuration. That step has no network or credentials. Fetches needed during resolution are new,
bounded fetch Jobs under ADR 0030's source-fetch policy. They return pinned inputs and hashes.
The resolver checks those results against the requested sources and manifests before expanding
the graph. An unsupported fetch scheme, unresolved toolchain or configuration that cannot be
resolved within these rules gives a recorded error and next step, never a substitute dependency.

**Visibility.** The public registry route requires an explicit public visibility and
redistribution entitlement for the closure manifest, toolchain and every package's sources,
metadata and artifacts, including transitive dependencies. A fetchable repository or successful check does
not establish that entitlement. Unknown rights, a private dependency or a nonredistributable
file blocks publication and keeps the request private with a pending or unsupported reason.
A private submission may reuse an independently public closure without publishing the submission
or its association with that closure. A private request never implicitly publishes a new
combination of dependencies.

The initial limits proposed for #175's resolver acceptance test are 256 distinct packages, depth
32, 4,096 dependency edges, 16 MiB of graph metadata, 512 fetch allocations and 30 minutes of
active resolution per request. The source-size, concurrency and retry limits are finite settings
of the fetch and resolution Jobs. Package build hours are bounded separately by ADR 0030. The
resolver stops at exhaustion of any budget and records which one. Cycles, conflicting
package identities, duplicate module roots and path escapes are refused. A repeated identity
shares one build key (ADR 0028, section 1). The limits are policy, not estimates of capacity;
measure them with ordinary mixed dependency graphs before raising them.

Missing build keys queue source builds in dependency order, once per key, under ADR 0030. Each
build is sealed and its modules checked independently under ADR 0028. A user's run waits in
`pending_dependencies` with the missing build or check and its status. The API and MCP expose
that state. A dependency build that did not seal leaves a recorded error and blocks dependent
work. A rejected module keeps its recorded rejection (section 3). A known closure reuses its exact
admitted bytes and current checks. New toolchains need their own measured kernel profile and
checked toolchain records. An unknown toolchain remains pending or
unsupported until that path exists.

The resolved `qed.closure/v1` manifest is canonical RFC 8785 JSON, addressed by SHA-256. It
contains the toolchain manifest and build-profile SHA-256s, exact package manifest SHA-256s in
dependency order, the edge pins, module roots, platform, visibility and layout version. It names the
same build records for the worker, API and
Lake client. Before general resolution, ADR 0028's package build key must bind the canonical
package subdirectory and source tree as well as its repository, commit, full toolchain manifest,
build profile, platform and dependency manifests. Version the key if fields are added; never
reinterpret old keys. A changed input invalidates that package and dependent keys, not unrelated
packages. A new replay kernel can check the same bytes without changing their build identity.

Two builds of one input key may have different manifest digests (ADR 0028). For each visibility
scope and build key, resolution chooses an eligible immutable manifest by the recorded admission
sequence, first admitted first, then by SHA-256 for ties. The selection policy and selected digest
are recorded in the resolved closure. Build/check-only resolution may select a sealed dependency
with a build/check-only admission, under the same recorded order. Retries and adoption use that
exact manifest, even
if another build becomes available. Revocation or rejection of the selected record stops reuse;
a different selection requires a new recorded resolution, never an implicit substitution.

### 2. Reusable package layers and one read-only image volume

The public artifacts bucket and package manifests of ADR 0028 are the source of library bytes.
A trusted assembler replaces the library build workflow after the pilot. It reads only the
public, redistributable records allowed by section 1. It downloads each file by its SHA-256,
checks its size and hash, and runs no package code. It writes an OCI layer once per package
manifest and layout version:

- `packages/<name>/` holds the package's files at the manifest's paths and modes, with Lake's
  derived `.hash` files. The `.lake/packages/<dependency>` entries are relative symbolic links
  to the named dependency within the assembled closure.
- `lib/lean/` holds the package's module parts as hard links to the corresponding package
  files in the same layer. Every layer uses the same parent directory modes. Module roots
  are disjoint across the whole closure and the toolchain (ADR 0032).

Layers are deterministic: sorted paths, manifest modes, fixed owners and mtimes, pinned
compression at a fixed level. No whiteouts or unexpected names are allowed. A new closure
composes existing layers in dependency order (ties by manifest SHA-256), with a small
metadata layer containing `environment.json` (the exact closure manifest). A scratch data
image's concrete OCI leaf manifest names its config and ordered layer digests, including
the uncompressed layer digests in its config. The assembler publishes the leaf by digest in
`ghcr.io/stubbi/qed-library`. The controller signs the delivery reference after checking the
sealed input records. The signature binds that leaf digest, exact config and layers, OCI
platform, closure and package manifest SHA-256s. An OCI index digest is not an admitted volume.
If multiple platforms are published, each leaf is qualified and admitted separately. It is outside
the image it signs and attests assembly only. Admission is a separate check.
A given set of manifests and layout version yields the same digest. Tests enforce this and
show that two closures sharing a package reuse its identical layer. No package code or whole
closure repack runs for an already built package.

The step mounts the image read-only at the fixed path `/opt/env/registry`, independent of the
closure's identity, using the existing Kubernetes image-volume machinery ([Kubernetes image
volumes](https://v1-36.docs.kubernetes.io/docs/tasks/configure-pod-container/image-volumes/)).
New package builds use that same layout and path. A legacy manifest with another path keeps its
original identity; prove relocation or build a new record before using it here.
`pullPolicy: IfNotPresent` uses the node's local image store when the leaf digest is
present. Kubelet and the container runtime pull and verify image digests on cold nodes; no
dependency fetch runs in the step. The admitted platform and runtime/layout fingerprint
(Kubernetes and CRI implementation, snapshotter, runtime class, gVisor release and relevant
mount configuration) determine the eligible node pool. An image for another platform or
runtime cannot be substituted.

The expected view listing is derived from the manifests: path, type, mode, size, SHA-256 and
link target; the `lib/lean` entries share inodes with their package files. An admit Job checks
the complete listing, including derived `.hash` files and allowed links. Unexpected names,
escaping links, missing parts, disagreeing hashes or missing hard links refuse the image.
Inode equality is checked within the view; raw inode numbers are not in its portable listing
digest. The trusted side reads the bounded listing in pages (ADR 0028, section 6). It never
parses a compiled module to discover imports.

**Storage choices.** The OCI content store shares blobs by layer digest. This alone does not
prove that containerd's unpacked snapshots share package bytes across different layer chains.
The first production-representative qualification measures both compressed and unpacked unique
bytes, inodes, pull/unpack and mount times, and supported layer counts. Bound retention with
kubelet image garbage collection and prove it preserves active mounts. Bound concurrent cold
provisioning by room on the node and do not warm every admitted digest.
Capacity exhaustion waits or faults explicitly, without losing an artifact or attestation in
the registry. Set a measured, finite delivery-layer limit as well as the resolver limits. No excess
layer or dependency is dropped.

If chain snapshots duplicate too much storage, next qualify separate read-only package image
volumes at fixed sibling paths plus a small sealed view with one `lib/lean` of symbolic links
to those exact mounts. ADR 0032 measured the same lookup counts for this link layout. Kubernetes
volumes cannot be nested or hard-linked across mounts; the alternative needs its own tested
mount layout, deterministic listing and signature, including the package path and Lake trace
compatibility. Measure startup cost and mount limits as well as storage. It still uses the
existing runtime and signed admission, with every volume digest bound to the grant.

A node-local content-addressed filesystem cache behind an inline read-only CSI driver is an
alternative only if both image-volume layouts fail their measured scale or latency bounds.
It could keep one verified inode per content digest and mode, build bounded hard-link views
for active closures, reserve bytes and inodes before fetching, and reconcile live mount pins
before evicting inactive views. It would require a privileged node component with cache and
kubelet mount access. That increases the trusted code and host privileges. A separate reviewed
ADR must decide its narrowly scoped CSI API, grant and Pod UID validation, immutable mount
receipt, crash recovery and eviction tests before enabling it. This ADR grants no CSI or
hostPath permission.

**Private delivery.** Public OCI, public manifests, the public attestation log and public
artifact lookup never contain a private or nonredistributable closure, package or association.
The resolver and assembler consult public entitlement records before use. Digest possession,
deduplication and an existing cache entry confer no rights. Any later private implementation
must scope manifest and build-key lookup, artifact storage and reuse by owner and entitlement,
with no shared private cache or dedup across owners unless separately reviewed to preserve
that boundary. Neither public nor cross-owner requests reveal private hits or existence. Public
lookup of an unentitled
digest gives the same result as a missing digest; independently public bytes remain public
without revealing a private association.

This ADR enables only the public route. A private closure stays pending or unsupported until
a separate private delivery ADR is reviewed. The proposed alternative uses ADR 0030's trusted
collection Jobs and per-run PVC: authorize every object against the requesting owner's
entitlements, fetch with short-lived scoped GET URLs into a sealed tree, verify the signed
owner-scoped manifest, exact listing and hashes, then mount that tree read-only. Existing
source-fetch and collection boundaries remain; build and replay pods receive no credentials
or dependency network. Private declarations and bytes never enter public images or indexes.
The separate ADR must qualify the authorization, scoped evidence, retention and cold and warm
delivery before enabling it. This is a visibility boundary, not a restriction to Mathlib.

### 3. Admission is automatic, scoped and fail-closed

A trusted `qed-library-controller` in a dedicated infrastructure namespace verifies the
closure, each package's seal and inclusion in the attestation chain under a signed log head.
It checks the full toolchain manifest and build profile, dependency identities and selected
manifests, public redistribution entitlements, root uniqueness, ADR 0028's file rules, the
signed delivery image and the check records required for the requested purpose. A separate
inspection grant permits only a QED `admit` Job in `qed-library` to mount the candidate digest
and check its listing as above; no package code runs and it cannot give a verdict. A matching
listing creates a signed, immutable `qed.library-admission/v1` record binding the closure SHA-256,
concrete OCI leaf, config and exact layer digests, platform, listing digest, verifier image
and tool table, runtime/layout fingerprint, visibility, policy version and package
attestations. Each leaf is inspected in its exact platform and runtime/layout before use;
a new leaf, platform or fingerprint needs its own admission. A new kernel binary needs current
checks before a user
run can list, without rebuilding unchanged package bytes.

For a package build or replay, a separate build/check-only admission may name sealed
dependencies with checks still pending. It never grants a listing. Failed modules stay in
their sealed package so Lake has a whole package; an ordinary run requires recorded current
checks and still lists only if its exact module import closure satisfies ADR 0028, section 4.
A failure or a pending check is never an acceptance.

GitOps pins the controller and assembler images, their public verification keys, namespace
scope and policy. It changes policy when reviewed, not for each digest. The assembler has scoped
artifact read and write access to `ghcr.io/stubbi/qed-library` only; the separate signing key is
available only to the trusted controller. Public entitlement is checked again before an OCI
push, admission or grant. The controller can read package, check and fenced Job records and
write admission records, never verdicts or attestations. The closure, delivery
and grant signatures use Ed25519 over domain-separated canonical JSON with a named key and
schema. Only an admitted closure is served as usable to clients. For each fenced Job
allocation (ADR 0030, decision 6) it issues a signed, expiring mount grant binding the admission
(or inspection) record, closure, exact OCI leaf and layer digests, platform and runtime/layout
fingerprint, run and step, namespace, Job name, immutable allocation token, verifier image,
service account, volume name, read-only flag and fixed mount path. A new allocation needs a new
grant.

The allocation token is immutable for that Job; the run's writer fence changes at adoption.
Only the current writer may allocate another Job or request its grant. The controller validates
the immutable allocation against the current run rather than requiring the grant to carry the
latest writer fence. The successor can adopt the already allocated Job, including a completed
Job whose result was not yet recorded, after checking the actual Job and Pod against that
allocation and the current admission, revocation and grant expiry. The old writer can at most
race creation of that exact previously allocated Job. It cannot obtain a fresh allocation or
persist any result; all writes still require the current writer fence (ADR 0030).

A `ValidatingAdmissionWebhook` calls the controller's TLS endpoint
`/validate-qed-library-mounts`, with `failurePolicy: Fail`, `matchPolicy: Equivalent` and a
bounded timeout. It matches CREATE and UPDATE of `batch/v1` Jobs and `core/v1` Pods in
`qed-verify` and `qed-library`, selected by the immutable namespace name label. Match conditions
inspect the actual volume references in the old and new Job template or Pod spec for the
`ghcr.io/stubbi/qed-library` repository. They never depend on a pod label. The static policy
and webhook predicates must agree; an error fails closed. Core and legacy image Jobs need no
new grant. Only the existing worker identities may create the dynamic Jobs; a Pod must have the
admitted Job's real UID as owner and match its template and grant, including the node selectors
and runtime class for the qualified platform and fingerprint from the trusted node inventory. The
controller checks the
signature, expiry, current admission and immutable allocation.
Unknown or outdated records, mismatches and unavailable validation refuse the request.
The webhook does not admit its own infrastructure or other namespaces.

The existing sandbox policy adds one dynamic route to the legacy digest list: an image volume
reference of `ghcr.io/stubbi/qed-library@sha256:<64 lowercase hex digits>`, mounted read-only
at `/opt/env/registry`, under the webhook's additional validation. Tags, OCI indexes,
unadmitted leaves, other repositories, extra environment mounts, mount propagation, host paths
and arbitrary OCI references are refused. Install the fail-closed webhook before enabling the
dynamic reference policy. The step's
own verifier image,
runtime, Pod Security and network restrictions do not change. No signing key, bucket or
registry credential or service account token enters a build or replay pod. A grant authorizes
only its named immutable data volume, never the running image or a writable path.

A grant's expiry covers the Job's bounded lifetime and recovery/read-back window. Expiry or
revocation bars new Jobs and Pods. A Pod already admitted may start later, so the controller
cancels expired or revoked allocations. The current writer checks the admission and grant
again before accepting a result; a Job with an expired or revoked grant is not adopted as
successful. A new attempt has a new allocation. Revocations are separate records, never edits
to an admission or attestation. The worker records the actual Pod's image volume leaf digest,
mount spec, Job UID and allocation, and its node platform and runtime/layout fingerprint.
A mismatch faults the run; there is no implicit platform substitution. This read-back binds
the kernel's result to the admitted bytes. The kubelet and runtime are the
same trusted components that mount image volumes today. Historical attestations remain
immutable. No validation outage turns a pending dependency into a passed run.

The controller and assembler have scoped identities and network policies. Build/replay steps
perform no dependency fetch; ADR 0030's isolated source-fetch and collection Jobs retain their
existing boundaries. A change to the trust boundary in `docs/verification.md` or to the
cluster's admission policies needs a second reviewer and tests before enabling dynamic admission.

### 4. What a step sees

`LEAN_PATH` is `lib/lean`, the toolchain's library, the packages a project links, then the run's
own libraries (ADR 0032, decision 2). The worker refuses project root collisions before
building and rechecks the built module roots (ADR 0005, ADR 0028). Projects link
`.lake/packages/<name>` to the exact
`packages/<name>/` in the mounted view. Lake counts a module built when its `.trace` holds the
input hash Lake computes and its outputs exist: for a module-system file all five parts, `.ilean`
and `.c` (`src/lake/Lake/Build/Module.lean:812-823, 1068-1078`), with a `.hash` beside each,
which Lake would otherwise write into the read-only mount (`Build/Common.lean:401-409`). Lake
decides up to date by hash and reads mtimes only with `--old` (`Build/Common.lean:213-223`).

The worker mounts no library tree. It learns the roots, package paths and toolchain from the signed
manifest. The run key names the closure manifest SHA-256 instead of `environment_image` for
registry delivery. ADR 0028's module reuse key still binds the precise import closure and
toolchain, so an unrelated dependency does not invalidate that module. Attestations record
the manifest, admission, exact OCI leaf and layer digests, platform and runtime/layout
fingerprint, Pod record, verifier image and the package and kernel checks they relied on. Historic
image-based records keep their original digest
fields and interpretation. No check counts for
different bytes, imports, kernel binary or arguments (ADR 0028).

### 5. For people and agents

- **API and MCP.** The public endpoints consult the public entitlement records of section 2
  before listing, returning a manifest, or issuing a URL. No private manifest, its digest or
  association appears in public lists, counts, search, errors or evidence. A private request's
  state is visible only to its entitled owner. `GET /api/v1/packages/{name}` lists public
  versions QED built and their checks;
  `.../{manifest}` gives the manifest, with `?format=sha256sum` for a build directory (without
  `.trace`, which Lake writes on restore) or Lake's cache directory; `.../closure` names its
  closure, and `GET /api/v1/closures/{sha256}` gives the same immutable manifest and signature
  used by the worker. `.../lake-mappings` gives Lake's mappings,
  generated from the manifests with no `.ltar`. Files come from `GET /api/v2/artifacts/{sha256}`
  (ADR 0025, decision 6, moved earlier), which answers for a public object with a short-lived
  pre-signed GET of that one object. Package bytes never pass through the app nodes. The MCP
  server gets the same records and states within the same visibility scope. Publicly admitted
  data images are public delivery artifacts; they do not carry a verdict.
- **Lake.** The mappings' input hashes come from the build's traces, which nothing checks,
  and Lake runs library code once it elaborates. The client checks the closure signature and the
  package attestations under a signed head, then downloads each artifact by its SHA-256 into
  Lake's cache directory under the name the manifest gives. After checking each with
  `sha256sum -c`, it adds the mappings without a service (`lake cache add`). A Lake build
  before that finds no mappings and restores nothing. Then `lake build --no-build`, which fails
  instead of compiling (`Build/Common.lean:314-318`), restores the packages; the client checks
  the restored build directories by path, and builds.
- **Checking.** Each module record names the steps that checked it, whose commands can be run
  again on the downloaded closure. `.c`, `.ilean`, traces and JS files are served as the build
  wrote them, and say so. A delivery signature does not claim that every file was kernel checked.

### 6. Rollout, page cache and rollback

The initial signed library image and its manual digest admission remain a bridge for the current
pilot and its timings. The general resolver and reusable delivery need not block the reviewed
speed changes or that ingestion. No new arbitrary closure uses the bridge. Keep old mounts and
records readable until in-flight jobs drain and the registry delivers the same bytes. Compare
the pilot's files and verdicts against the ADR 0019 image; retire that recipe's build workflow,
`QED_ENVIRONMENT_IMAGES` and `qed-library-warm` only after the new path qualifies. Guarantee line
55 of stubbi/cloud `docs/guarantees.md` (worker mounts), line 76 (library recipe), and the tests
`qed.test.mjs:731, 1481` change with this rollout.

The node's local image store is separate from page-cache warming. Warm only if the timings
of ADR 0025, decision 2 justify it, using a bounded `qed-library` Job on each node to read the
needed module parts and then exit. Its memory limit covers what it reads; it uses library room
(ADR 0030). Do not preload all closures or claim that a cached artifact implies a resident page.
On rollback, close the dynamic reference policy, stop new grants and drain live mounts before
removing the webhook. Only an already admitted legacy image of the exact requested inputs may take
work; other requests wait. Never
roll a new closure back to unchecked or mismatched bytes. Retain the immutable manifests, files,
checks, signatures and attestations. Re-admission after an image, policy or key change follows
the same checks. Install a new verification key before issuing grants with it; retire the old
key from new grants after its allocations drain. Retain the key identifiers for historical
evidence.

## Acceptance and order of work (#175)

The bridge and package checks can proceed in parallel. These requirements amend steps 40 to 43,
46 to 48 and 54 of #175, with new resolver work before general user-run dispatch:

- Implement reusable package layers and signed closure manifests (step 40), with deterministic
  views, byte and link checks; a tampered object, extra file, duplicate root, wrong toolchain
  manifest or build profile, or mismatched manifest is refused (steps 42, 43). Test an OCI index
  with distinct leaves: the selected qualified leaf works, the index, unqualified leaf, wrong
  platform and mismatched runtime fingerprint are refused at admission and read-back.
- Review the controller, webhook and static cloud policy (step 41). Test grants for the wrong
  namespace, service account, Job, allocation, Pod UID, digest or mount path; expiry, revocation
  and controller failure. Adopt before a Pod starts, while it runs and after its Job completes
  during worker loss. The successor keeps the exact Job and grant; a stale writer cannot
  allocate or persist. Test that the static policy cannot admit a dynamic volume without the
  webhook and that core and bridge Jobs still work. Test read-only image volumes under gVisor. No
  per-digest cloud pull
  requests are required to admit a valid new closure.
- Resolve an ordinary native project using two previously unseen packages, one a transitive
  dependency of the other, neither importing Mathlib (#181). Bound the resolver in tests, build
  and check both once, show pending dependency state and reuse them for a second project.
  Change a dependency, toolchain manifest or build-profile pin and check which keys change.
  A changed Lake binary or toolchain artifact with the same Lean Git hash is a different input.
  Two byte-distinct manifests for the same input key exercise the recorded selection policy;
  retry and adoption keep the chosen digest. Verify that failed, unchecked and mismatched
  records never list. The external client restores the same file SHA-256s and
  signed manifests (steps 36, 44, 47).
- Test a public package with a private or nonredistributable transitive dependency and two
  different owners. Nothing from that closure enters public OCI, listings, manifest or digest
  lookup, public evidence or presigned URLs. The other owner gets no cache hit or existence
  information; a separately public closure still works for a private submission without
  publishing its association. The private dependency request stays pending or unsupported. The
  future private delivery ADR must test authorized collection to a read-only
  per-run tree and refusal of a wrong owner, expired entitlement or mismatched hash.
- Before retiring the pilot (steps 46, 48), compare its bytes, checks and ordinary pair verdicts
  with the new path. Demonstrate bounded eviction without losing a live mount or an attestation.
  Measure cold resolution, build, provisioning and import separately; report p50/p95 cold and
  warm timings, end-to-end latency and throughput for mixed library closures; shared bytes, disk and
  inode costs
  versus closure count, including unpacked snapshots and layer limits. Set storage and latency
  budgets from those measurements. Verify the one-directory import layout under the actual step
  runtime. If the composed image fails the bounds, qualify the independent package mounts; a CSI
  alternative needs its own measured justification and reviewed ADR. Step 54 measures page
  warming separately. Report before and after, including failures. ADR 0032's measurements are
  evidence for the layout only.

## Open question

Whether Lake computes the same input hashes in a user's workspace at another path, which decides
whether its mappings serve users at all. Qualify the restore path on supported toolchains before
claiming it works. The manifest and exact files remain available independently of that outcome.

## Consequences

- Public package versions and their exact build inputs have reusable layers, shared by unrelated
  public closures and external clients within entitlement. Unpacked node storage and latency are
  qualification gates; no new privileged node plugin is part of this decision.
- The worker's library mounts and manual per-closure GitOps admissions end after the pilot.
  The controller and assembler become part of the trusted delivery path and must be operated,
  monitored and reviewed as such; neither decides a run's verdict.
- General dependency support is a measured acceptance gate, not a claim about the current
  image-based pilot.
