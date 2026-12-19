# Production registry contract

Proposed implementation contract for #181, #231 and #234, 9 December 2026. Read
with the package identity types in the core crate, ADRs 0023 and 0032, and
the proposed package registry and library-run decisions (#172, #179, #180).
This is a plan for a production path, not a new source of verification evidence.

## Product contract

A theorem is public after QED's passing verification and sealed attestation.
A downloadable dependency is eligible only when QED has verified the exact
compiled parts and import modes it promises, established redistribution
rights and recorded the exact immutable artifact location. These are
different claims. A successful source build alone establishes neither.
A project can have verified public declarations without having an eligible
dependency cache. An archive can contain build metadata which is not a proof.

All packages, including the large mathematical libraries, are ordinary
versioned inputs. The core toolchain and a closure of dependencies are
independent of any particular project or library. QED does not need a compiler
fork to obtain existing package artifacts. Stock Lake is the compatible
delivery protocol; signed QED records are the authority.

### Identities

- The existing package build key binds the source tree, exact repository and
  commit, package and subdirectory, toolchain manifest, platform, build
  profile, ordered dependency edges and declared inputs.
- The package version digest identifies immutable compiled bytes, roles and
  exact module/import records. The output manifest names no verdict.
- A check identity names the actual measured module view, checker and its
  profile, arguments, import mode and coverage. The package attestation binds
  the version, check results and the transport projection. The signed log
  binds the attestation. Changing the profile requires the appropriate
  recheck; it does not change the original build bytes.
- The separate Lake transport projection binds the raw revision mapping
  bytes and each exact archive SHA-256 and length. Its 64-bit Lake identifiers
  are indexes scoped by exact version, never QED evidence or global keys.
  Member coverage comes from the independently observed package output.
- Scope is either the admitted public record or the entitled owner. Private
  inputs are never deduplicated or inferred across owners. A private
  submission may consume independently public packages without publishing
  its association with them.

## One API and domain

Keep the useful existing versioned REST and MCP discovery routes. Prefer
one typed contract for each operation:

| Operation | Contract |
| --- | --- |
| Search theorem or statement | Return exact statement identity, checked assumptions, verification receipt and module/package locator when eligible. Text search returns candidates, not proof equality. |
| Inspect a verified result | Read an exact immutable verification ID, evidence and signed log locator. Enforce the same owner/public rule regardless of API entry point. |
| Resolve dependencies | Accept explicit immutable source/toolchain pins; create or return an owner-scoped resolution request with recorded exact closure selection or pending status. |
| Inspect package version | Read a canonical version digest, exact check/transport evidence and file locators for an admitted scope. |
| Submit verification | One typed submit contract for one or many immutable items; idempotent request identities are distinct from resolved run identities. Each item can wait on a dependency resolution. |
| Observe work | Return durable states, bounded pagination and an exact verification locator when complete. |

The current private batch endpoint is the starting submission contract.
Single items use the same domain operation as batches. Existing native/site
flows, the REST API, MCP tools and workers use the same resolver, admission
and read model. Do not create a separate set of status codes or reinterpret
a package record for the browser. Review route naming and consolidate
accidental duplicates before publishing the new public API. Generate OpenAPI
from the actual types and test REST/MCP parity and access scope. The owner
allows a breaking interface change while there are no assumed users; preserve
the immutable evidence already issued.

The resolution state machine distinguishes received, resolving, dependencies
pending/checking, ready, unsupported and failed. A verification request
distinguishes waiting for dependencies, queued, running, sealing and finished.
A finished mathematical verdict, a transport failure, a rejection and a
missing or unsupported dependency are not interchangeable. Error codes,
messages and next steps are typed and tested. Exact repeated proof identity
may reuse a qualified receipt; that is recorded separately from a fresh run.

Lake uses a small separate protocol projection, not another verification API.
For the explicit scoped mode, the read-only revision endpoint resolves
precisely the selected version, revision and immutable transport digest;
the artifact endpoint maps a Lake index to exactly one archive in that
transport projection. Distinct valid projections over one package version
retain distinct addresses and recorded selection. A missing or
ambiguous mapping is a miss. No mutable latest pointer or fallback to an
unrelated revision. The verified client confirms the signed QED manifest,
log inclusion, archive and selected compiled members by SHA-256 before
exposing them to Lean. Stock Lake compatibility alone is a build cache, not
an attestation check.

A trusted worker resolves and stages the same admitted package version and
checks exact bytes before dispatch. It gives the sandbox a read-only local
dependency tree. No service token or network route to the registry is needed
inside the proof process. Warm staging uses an immutable node-local cache
keyed by the admitted bytes; cold staging is bounded and accounted. The
initial delivery adapter may stage per run within existing approved storage.
Measure a shared node-local view before choosing the later storage layout.
An absent admission retains the ordinary full build/check path or waits for
dependency qualification; it never downgrades checks on a fresh proof.

## Ordered implementation and acceptance

### 1. Public verification and release order

Ship the trusted target-eligibility guard before the corrected raw exporter.
Retire the completed exact private simulation selector via GitOps; verify the
new worker is live before publishing the new exporter. Use the existing
public-fault sweep to retry the pinned Batteries source. A passing production
run alone may populate its verified declarations. Read back the exact
attestation and signed head, the public API and Explore. Do not insert or
change verdicts by hand. This is independent of cache admission.

### 2. Capture an isolated pure Lean package

Start with ordinary public source-only packages on an already qualified
toolchain. Use two independent packages with an ordinary transitive import.
The isolated build uses one dedicated empty Lake cache and explicit immutable
source/configuration. The first profile supports bounded plain TOML
configuration. Capture the actual source tree before build and reject
unsupported configurations. Mount those exact sources, configuration and admitted
dependency trees read-only before and throughout the build. Give Lake only
separate, fresh writable build/cache locations without a writable ancestor
of an immutable input. Check the strict Job mount readback and actual input
identities. The legacy repository build currently mounts its project tree
read-write; its pre-build source hash alone does not qualify it. Preserve default target semantics; generate the
package's input-to-output map in the same build. Record the raw map, the
archive SHA-256 and length, and the exact module archive association.
The map parser accepts only the observed bounded Lake format; other facets or
versions remain explicitly unsupported.

The verifier already observes project module output in the isolated
run_project_input path. Add a separate capture report before sealing, with
canonical output bytes and independently checked hashes. Never read foreign
archive members as trusted data. Validate archive readback in a separate
bounded sandbox with read-only input, exact output inventory and no network.
Keep proof-bearing module parts distinct from transport metadata, generated
compilation files and the derived trace. Freeze every checked input after the
build; checks bind the exact observed import view.

Evidence: native 4.33.1 stock Lake worked in three local rounds with separate
root-package mapping restores; 4.36 and 4.37-rc2 worked in #233. A complete
native Batteries cache had 187 map rows and 187 module archives, each linked
one-to-one by SHA-256. Readback restored 1,496 files in 1.047 seconds: all seven
non-trace artifact files per module matched independently by SHA-256. All
187 traces retained the exact dependency hash and output descriptors, but
none had identical whole bytes (Lake strips producer trace metadata).
Measure and record that transformation, rather than treating a producer's
whole trace as an immutable restored member.

### 3. Qualify the trust and storage gate

Reuse the held immutable allocation and selection components (#208, #211,
#214, #215) only after exact versioned provider reads, finite budgets,
permissions, retention and restore are independently qualified. Add the
package check/evidence and selection transaction with an additive migration.
Admission requires a real QED-operated full fresh run, the exact captured
manifest, all required checks for the advertised import mode, complete
artifact byte readback, licence/scope and independently verified signed log
inclusion. Pending records are never eligible. A recorded rejected or revoked
record stops new reuse; a different selection requires a new resolution.

The current 4.36 core export-only profile does not independently establish
every split module part or import view. Qualify the ordinary view first
using the actual 4.33 observers and full checks; separately qualify split
module profiles. Do not reuse the private pair marker as a public approval.
Do not drop an existing check or change the meaning of an attestation.
Initially check every fresh proof with the current full profile; qualify
incremental replay separately against exact measured dependency evidence.

### 4. Implement delivery and general resolution

Integrate the bounded map descriptor and selected exact archive adapter.
Use public entitlement and exact scopes for reads; no public write endpoint.
Build the verified local client and the worker staging adapter against the
same immutable version and signed evidence. Add a strict bounded dependency
resolver, with a sandboxed configuration discovery path, source pinning,
ordered edges and finite graph/fetch budgets. A missing version queues one
build per scoped identity. Dependent requests remain pending without holding
a runnable verification slot or scratch claim. The library writer uses the
durable queue, bounded retry and adoption, fenced immutable publication,
never-reused Job and claim generations, fair allocation and recorded faults
from the library-run design (#179 and #175). The existing project executor
can qualify an explicitly bounded initial path only under a reviewed
amendment; it is not the durable general scheduler. No manual environment
configuration for each project. Never infer a successful
resolution from a failed manifest read.

Qualify independent packages A and B by source once, then both an external
project and QED's own fresh submitted proof against the exact admitted A/B
artifacts. New proof checks must not rebuild admitted dependency bytes.
A source or toolchain change invalidates only relevant identities. Validate
the same exact version/coverage at all boundaries before deployment.

### 5. Production and load gate

Production rollout uses reviewed pull requests, green exact CI and GitOps
readback, with rollback to the ordinary path. Complete #234's bounded
mixed-client run after the path is qualified. Start with local qualified
source, then staging and a reviewed production wave with approved quotas.
Measure queue wait, artifact bytes, preparation, fresh build/check/seal,
p50/p95, observed concurrency, failure/recovery and fresh proofs per unit
time. Report the sample size; the eight-case initial levels establish only
descriptive quantiles, not a stable service p95 or capacity claim. Exact
duplicate receipts are separate. Include core arithmetic and
logic, data structures and algorithms, ordinary type errors, a custom
dependency DAG, and real mathematical supporting lemmas with narrow and
broad imports. Do not claim that a supporting lemma resolves an open problem.
Test scale-up and backpressure within the existing capacity limits; no
increase of cost or permissions is implicit.

The gate is a working public production service, with reliable API/MCPs,
actual package and proof results, independent signed evidence, exact
external and worker reuse, tested failure states and measured workload.
A dormant feature, a benchmark-only server or a private experimental
selector does not satisfy it.
