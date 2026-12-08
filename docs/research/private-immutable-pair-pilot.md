# A private pilot for previously checked dependency bytes

Status: held decision, 8 Dec 2026. Based on QED 5684554. This proposes
no deployment, new credential, provider operation, additional capacity
or public verdict.

## Why a separate pilot

Hosted research #210 ran the actual project pipeline against a checked
ordinary A/B dependency. The two matched fresh C projects took
120.853 and 119.438 seconds with full closure replay, and 4.959 and
4.888 seconds with module replay. All seven configured kernels completed
successfully. The base took 121.459 seconds to check once. The research
run was locally sealed, not in QED's signed verification log. It did not
establish registry admission or production latency.

A first production-representative trial should use the current private
verification-batch API and a generic ordinary Lean fixture. Prefer a
pair to a project in this narrow trial: the existing module records
preserve each pair challenge's one compiled part. A project needs a new
artifact capture for the entire built Lake checkout, including source,
traces, revision pins and every output Lake needs. A standalone Source
input uses a fixed dependency-empty Lakefile; setting ambient LEAN_PATH
does not make Lake resolve an ordinary dependency, as the first hosted
#210 attempt showed.

This pair trial is a dependency bundle of QED-built ordinary modules,
not a Git package. Do not construct a fake package manifest, Git commit
or qualified library image. General packages still need ADRs 0028, 0030
and 0031 and the held package identity, closure, artifact and check
records. Neither the fixture nor the architecture depends on Mathlib.

## Current paths and limits

- `qed_core::db::verification_batches::submit` checks the authenticated
  owner's environment grant, quotas and exact input, creates a private
  candidate and queues an ordinary verify job. All pair, source and
  project batch inputs are private. The new pilot needs the exact core
  environment admitted for a specific research owner; no new public
  API input or automatic grant is proposed.
- `pipeline::run_pair` builds each challenge module in isolation,
  seals `sealed/challenge/<module>.olean`, records the compiled SHA-256
  and `unsealed_parts`, builds the solution, checks modules, exports,
  analyzes axioms and comparison, runs every configured kernel and
  comparator, and seals the attestation.
- `module::recordable`, `reuse::recordable_files`, and the worker's
  `verify::record_reusable` retain one-part challenge artifacts only.
  They may retain modules from a run whose overall pair failed, or whose
  module analysis does not establish an axiom-free theorem. A v1 key
  identifies the environment, Lean binary, source and all earlier
  sealed challenge parts, not the measured effective import graph.
  `reuse::place` rehashes the bytes and checks the earlier attestation,
  but deliberately does not skip the new run's module or kernel checks.
  `kernels_accepted` and `unchecked` are not evidence of an exact
  independently covered import view.
- `record::record` in the worker's job-fenced transaction appends the
  attestation and log entry; reusable blobs and module rows are recorded
  afterwards by `verify::record_reusable`. The signer publishes heads
  separately. The base is not ready until its artifact and signed log
  evidence both exist. Private log entries expose hashes, not the
  private verification subject.
- `Environment::library_profile` changes fresh counted kernels to
  module replay. `listing::took_library_as_given` deliberately prevents
  a library environment with such kernels from listing verified results.
  It currently tests the package map. A per-run ordinary module bundle
  with an empty package map must not circumvent this guard.

## Ordered implementation

### 1. Capture the base's actual checked view

Use an exact operator-defined private ordinary A/B pair fixture in the
core profile, with a small separate valid solution and no nonstandard
axioms. Qualify the existing full fresh replay policy first. The base
must actually build A and B in QED Kubernetes Jobs, with no v1 reuse
and no unsealed or split output. The current core descriptor, actual
verifier image, toolchain/reference and all configured kernel identities
must match the research release. Do not infer these from a client-supplied
source or a status string.

At `run_pair`'s successful challenge `seal_file`, bind each exact
source identity, module path, part kind, byte count and SHA-256 to the
observed artifact. Add the measured module inventory and import-view
report from a separate trusted, pinned, network-denied sandbox step.
The native research reader proves only direct header layout; it is not
an effective-view or kernel-coverage recorder. Qualify the precise
ordinary import view in the isolated checker, including ordered edges,
flags, resolved toolchain/dependency parts and their hashes. The trusted
orchestrator checks the bounded reports against independently expected
inputs and actual mounted bytes, without loading submitted compiled
objects on the worker host.

At `check_modules_at`, bind the synthetic QedRoot identity and its
actual import view. At `prepare_kernels` and the executor's Job
readback, bind the actual pinned image, actual checker binary, complete
argv, normalized per-view arguments, mode and qualified coverage.
Record an outcome for each required view, including both counted fresh
kernels. A successful batch exit alone is not a per-view report. Do
not invent equivalent coverage for an unmeasured mode or part.

At `analyze_pair` add explicitly qualified base module export/axiom
evidence. The current pair listing contains only its solution theorem,
not every declaration in A/B. The pilot's base report must establish
the exact intended A/B declarations, full replay and no nonstandard
axioms or sorry in those required views. Preserve existing comparison
and axiom policy. Record the bytes and check identities in a new
explicitly versioned, canonical evidence subdocument before the actual
attestation seal. Review the new bounded report against the documented
trust boundary. The held `ModuleViewIdentity` and `CheckIdentity`
are shape identities, not acceptance functions. Use a distinct
pair-bundle subject and evidence locator rather than calling a bundle
a package manifest.

Test that omitted, conflicting or truncated reports, mismatched part
and tool identities, wrong or absent coverage and incomplete required
checks produce no bundle eligibility. A new fixture must not be
qualified by changing the verdict of an earlier run.

### 2. Resolve immutable bytes and signed inclusion

Use `db::modules::find(Lookup::KeyVerification)` for the precisely
identified base record and authorized viewer, never a preferred key or
an unscoped digest. The ordinary module blob is only a transport for
this small pilot. Read it with the exact sealed length and SHA-256
checks to EOF, then rehash the private copy. Missing or wrong bytes
stop the pilot. This establishes the bytes for this run, not exact
provider-version retention or general immutable publication. Those
still require the independently qualified artifact ledger and provider.

Require the already recorded QED-operated verification and its intact
canonical attestation, exact bundle/check report, and the log entry
that names this verification and attestation. Find the first signed
head covering its sequence (`read::log::head_covering`). Use an
independently configured trusted published QED key and
`log::verify_head`. Recompute the entry digest and verify the bounded
contiguous suffix from that entry to the signed head, checking sequences,
every prev link and final digest. A matching head at the entry itself
needs no additional links. Use exact bounded pagination; an absent,
invalid, untrusted or incomplete chain holds the dependency. Do not
declare inclusion from the fact that a later head has a greater
sequence. Retain the proof reference and key identity with the bundle.
An immutable included attestation is necessary, not sufficient, for
current view reuse.

A small held pure suffix-verification component can be tested first
with the existing log types and synthetic locally signed chains. It
must establish inclusion only, not a check pass, entitlement or
permission to replay fewer bytes. The database adapter and current
owner/admission checks remain separate. Do not expose a private
bundle's existence or source association through public environment
metadata or unscoped module lookups.

### 3. Qualify the fresh private run

An independent default-off exact selector in `verify::run_created`
must match the research owner, the trusted resolved core environment
and image/profile pins, the exact fresh pair fingerprint and the
approved immutable bundle/check identities. Never accept these as
request-controlled environment paths or trust flags. Disable v1
build reuse for the trial. Missing entitlement or evidence holds the
trial or runs the ordinary full pipeline, with the actual path
recorded. It must not silently switch to partial replay.

Materialize the measured base in a unique run-local directory such
as `work/verified-deps`, outside every writable step directory.
Do not use a shared or preexisting mutable tenant volume. Existing
`kube::spec::mounts` and `KubeExecutor::stage_in` can stage ordinary
bounded files into the current run's PVC. Add tests that every reader
of the base receives that exact read-only path and no writable
ancestor or alternate alias, and that the trusted collector copies
and checks the exact archive. Check disjoint module roots against
the toolchain, synthetic QedRoot, fixed QedSubmission and fresh
challenge roots before building. Preserve the existing isolation,
quota, deadlines and artifact checks. The pilot may not mount
private bytes into a public or another owner's run.

Use a per-run resolved environment view (the current core descriptor,
the exact private dependency path and measured profile), never
overwrite the global environment row or expose a new public
environment referring to the private base. The measured descriptor
and coverage bind every relevant mount and actual profile for this
run. `Context::base_cmd` and `Environment::lean_path` must describe
those read-only bytes consistently. Stage a new ordinary challenge
target and a distinct new solution C importing A/B, with neither
rebuildable from a cached verdict. Both are freshly built. Preserve
module checking, export, comparison, axiom analysis, every required
kernel and every configured advisory comparator/check; only the two
qualified counted replay modes may switch from full closure to the
new run's modules. Match the actual current binary and coverage.
If this cannot be established, do not select the module profile.

Before the new profile is ever selectable, add a fail-closed
research-dependency evidence marker to the attestation and an
independent persistence/listing guard. `record::record` must reject
the marker in public candidates, require the exact evidence before
recording this private trial, and `listing::counted_kernels` must
keep such results unlisted regardless of the package map. A selected
trial lacking the report faults; it cannot masquerade as an ordinary
core profile. Do not produce reusable v1 challenge records from this
trial or count its result as a public verified declaration. An
actual private signed pass records what the measured policy checked;
the owner-only evidence must explicitly identify this research
mode and its independently covered dependency. Existing public
listing rules remain unchanged. General registry admission and
public verified status need a separately reviewed evidence policy.

For each of two distinct fresh C revisions measure matched private
full and module runs against the same exact admitted dependency
bytes, reversing order. Record distinct actual builds, exact target
part and export digests, theorem type/statement/axiom evidence,
every configured outcome, measured checker coverage and signed
attestation inclusion. The current pair declaration listing omits
value hashes; capture the actual export-derived value identities
in the measured report if comparing them. Compare only equal
inputs and coverage; a missing check or inconsistent result is
incomplete, not a speedup.

### 4. Keep setup and ready execution separate

This qualifies correctness and a real private dependency path, not
a production 10–15 second service. The current first collector
alone took 24–28 seconds in measured pairs. Record accepted-to-seal
and execution intervals with staging, Pod and collector measurements.
Log-signing readiness and base qualification are separately measured.
A ready private dependency does not make a run's scratch attachment
ready. The held one-use scratch and collector lifecycle experiments
address that different bottleneck without changing the checks.

No runtime activation before the fixture-only authorization, actual
bounded evidence and signed inclusion tests, precise read-only mounts,
private persistence/listing guard, and two clean independent reviews.
Then qualify with the existing capacity and no additional idle spend.
