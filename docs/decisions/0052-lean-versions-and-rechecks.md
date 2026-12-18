# 0052: Lean versions by demand, re-checks by evidence

Status: proposed, 18 Dec 2026. Builds on ADR 0003 (kernel profiles), ADR 0008 (environment images),
ADR 0018 (warm capacity), ADR 0023 (module records), ADR 0025 (verification at registry scale) and
the `qed.kernel-build/v1` identity of ADR 0028. Replaces the one-off profile work of stubbi/qed#258
with a rule. Touches the trust boundary (decisions 3, 6 and 8) and needs a second reviewer.

## Context

**Each toolchain needs its own counted kernels.** A kernel's built-in support (GMP arithmetic,
`String` and `Char` literals, `Decidable`, `Nat.decEq`) follows the definitions of the toolchain it
was built for. Those definitions change between releases. Measured so far:

- lean4lean from v4.36 rejects the v4.33.1 `Init` export, and nanoda panics on it
  (`docs/verification.md`, "Lean v4.33.1").
- lean4lean built for v4.35 refuses a v4.34 export with an unknown constant. lean4lean built for
  v4.34 accepted the 820,536 declarations of the same closure in about 55 minutes (#258).

So the cost of a Lean version is the cost of one environment: the toolchain, `qed-export` built
against it, a lean4lean built for it, a measured profile, a run of the attack corpus, and image space.

**Demand sits outside the versions QED has.** The verify image holds v4.33.1 and v4.36.0. The
3 Dec dry run stored 1,714 of 1,736 candidates as skipped because no environment matched them
(`docs/sources.md`). Projects people look for pin v4.34.0-rc2, v4.34.1, v4.35.0-rc3, v4.35.0-rc4
and v4.35.0 (#258). Release candidates are pinned as often as releases. Lean publishes a release
about once a month, each after several release candidates.

**Re-verification today** (`docs/verification.md`, "Re-verification") has three sweeps:

- once per new environment, for candidates whose latest run used another environment of the same
  toolchain;
- a daily sample of 20 listed candidates;
- one more attempt after a fault.

No record says that a kernel, exporter, toolchain or verifier release has a known defect. Nothing
decides which runs a defect affects or what happens to their listings. ADR 0028 says a different
kernel binary needs a new replay. It does not say which earlier runs to repeat.

**The evidence to answer that is already stored.** Every run records its environment, its verifier
version and the kernel binaries by digest (ADR 0025). Every declaration row records which counted
kernels accepted or declined it (`declarations.kernels`). Module records (ADR 0023) and the blob
store keep inputs by hash.

## Decision

### 1. A verdict belongs to its toolchain

A run's verdict is the record for the toolchain, kernels and verifier it names, and it stays so. QED
never re-runs a proof on a newer Lean to keep it listed. Whether a proof still builds on a later
release is a question about maintenance. It is not part of the verdict. A page may show it later as
a separate fact. This ADR does not add that.

### 2. Support follows demand

A toolchain is the exact string of a `lean-toolchain` file: a release or a release candidate. A
toolchain is **wanted** when any of these pins it:

- the head commit of a tracked project;
- a source selection;
- a verification request of the last 180 days.

Which toolchains are wanted, and by how many candidates, is a query.

QED onboards every wanted toolchain (decision 3), one at a time, in order of the candidates waiting
for it. A request on a wanted toolchain that is not served yet is no longer refused. It becomes
`pending_resolution` (ADR 0025) with the reason `toolchain_onboarding`, the toolchain and its place
in the onboarding order. It runs when the environment serves. The error "QED has no environment for
…" (`crates/qed-worker/src/verify.rs`) stays for toolchains QED cannot serve (decision 4).

Nightly toolchains and forks of Lean are out of scope. A request on one is recorded as
`unsupported` with that reason. It still counts as demand, so that the scope can be revisited with
numbers.

### 3. Onboarding is a pipeline

For a wanted toolchain T the pipeline runs in the library namespace at background priority
(ADR 0030):

1. Build from pinned sources, with no network after the fetch:
   - T's toolchain manifest (ADR 0028);
   - `qed-export` against T;
   - lean4lean at the last commit that targets T;
   - every other kernel at a commit that targets T, where one exists.

   Each binary gets its `qed.kernel-build/v1` identity.
2. Export T's `Init` and `Lean`, and write T's reference hashes (`qed-verify reference`).
3. Choose the counted kernels. A kernel counts on T only if one of these holds:
   - it was built for T;
   - every constant its built-in support names has the same reference hash in T as in the toolchain
     it was built for.

   The second rule lets the v4.36 export kernels count on a later release that left those
   definitions unchanged. It is new trust surface. The list of constants each kernel special-cases
   is part of the kernel's identity, and its own attack fixtures cover it. Every other kernel that
   starts runs as advisory.
4. Run the attack corpus and the good fixtures on the proposed profile. The gate passes when every
   attack is refused, every good fixture passes, and the counted set meets the listing rule: T's own
   checker and a kernel of another family.
5. Measure the time and memory of each kernel on the `Init` and `Lean` exports, for the step limits.
6. Open a pull request with the environment file, the profile, the measurements and the corpus
   result. The merge train merges it after the checks and the trust-boundary review. A person
   reviews policy. No person writes a verdict.

The goal is a serving environment within seven days of a toolchain becoming wanted. An alert fires
when a wanted toolchain has waited longer.

### 4. Toolchain states

| State | Meaning | Cost while in it |
| --- | --- | --- |
| `onboarding` | Wanted; decision 3 is running or waits for its turn | the pipeline, once |
| `serving` | Runs requests | warm capacity only when traffic needs it (ADR 0018) |
| `dormant` | Not wanted for 180 days | registry storage; no warm pool, no pre-pull |
| `unsupported` | The gate failed, or the toolchain is a nightly or a fork. The public reason names what failed | none |

`dormant` is how a toolchain retires. It deletes nothing. Images, kernel binaries and environment
files stay by digest, so every reproduction command still works, and every attestation and listing
stays as it was. A request on a dormant toolchain runs at once, from a cold start. A failed gate is
tried again when a kernel commit that targets T appears, or when the corpus or the verifier changes.

`/toolchains`, the API and MCP list every toolchain with its state, its counted and advisory
kernels, the candidates waiting and the listed declarations. Every number comes from a query.

### 5. Defect records

A **defect record** names a known defect in something a verdict rests on. The name is chosen to
avoid confusion with advisory kernels. A record holds:

- `component`: kernel, exporter, comparator, toolchain, verifier, or environment image;
- `affects`: exact identities: `qed.kernel-build/v1` digests or binary SHA-256s, toolchain
  manifest digests, verifier versions, environment ids;
- `effect`: `may_accept` (a false statement could pass), `may_reject` (a true one could fail), or
  `may_fault`;
- `scope`: the name of a reviewed predicate in `qed-core` that narrows the affected declarations,
  for example "rests on an axiom outside the standard three", or `all`. A predicate is code with
  tests. It is never free text;
- `source`: the upstream report or QED's own finding;
- `fixed_by`: the identities that fix it, when known.

A record lands through a pull request, as policy does. Records are never edited. A correction is a
new record that supersedes the old one. Each record is appended to the hash-chained log (ADR 0003),
so anyone can check when QED knew of a defect and what it did about it.

### 6. What a defect does

Listing statuses are computed from attestations under the current policy. A defect record is
policy, so the worker recomputes the affected listings when one lands. No attestation changes.

**`may_accept` in one counted kernel K.** For each listed declaration whose acceptance set includes K
and that matches the scope, recompute the listing rule from `declarations.kernels` without K.

- The rule still holds: the declaration stays listed. Its page names the defect and says that the
  verdict holds without K. No run is needed. On a `v4.36-six` profile this is the expected case: four
  other kernels in two other families remain.
- The rule no longer holds: the status becomes `rechecking`, and decision 7 queues a run. A
  `rechecking` declaration answers with 200, shows its last verdict, the defect and the queue
  position, and has `noindex`. It leaves the sitemap, search and feeds until the new run ends. On
  two-kernel profiles such as v4.33.1, every in-scope declaration takes this path.

**`may_accept` in the exporter, the comparator, the verifier's trusted side or an environment
image.** These can mislead every kernel at once. Every in-scope declaration whose run used an
affected identity becomes `rechecking`. The scope predicate keeps this narrow. A defect that cannot
be narrowed applies to all.

**`may_accept` in the toolchain outside the kernel.** A bug in the elaborator or the compiler does
not change a kernel's verdict. It gets a record for the pages and causes no listing change. A bug in
the toolchain's kernel is a kernel defect of T's own checker. It is handled as above, and the other
families decide.

**`may_reject` and `may_fault`.** No listing changes. Decision 7 queues the failed and faulted
candidates in scope again, at background priority. Something wrongly refused can then be listed.

A new run under the fixed identities lists or takes back as any run does
(`docs/verification.md`, "Re-verification").

### 7. Re-checks take the cheapest sufficient path

1. **Recompute.** Decision 6, a query.
2. **Kernel only.** Run the fixed or replacement kernel on the inputs the earlier run checked: the
   export with its `checked_export_sha256`, or the module records and closure of a module-replay
   run. This needs no build. Exports of listed runs are kept in the blob store for as long as
   anything rests on them. Before they are kept by default, measure their storage on the 92-pair
   cohort and one Mathlib project. Where an input is not kept, fall back to the next path.
3. **Full run.** Only when the defect is in the build, the export or the module reader, or when no
   input was kept.

Re-check runs use the `library` job class and spare room (ADR 0030, decision 24 of #175). They never
take a turn from a user's request. They are ordered by:

1. effect (`may_accept` first);
2. whether a DOI was minted for the record;
3. listed dependents;
4. page and API reads in the last 30 days.

Each month's re-check compute has a budget (`QED_RECHECK_CPU_HOURS`). When the budget is spent,
`may_accept` work goes on and the rest waits. `/toolchains` shows each open defect with the
declarations affected, re-checked and waiting.

### 8. New kernels without a defect

A new kernel build for a served toolchain, or a kernel of a new family, is a profile change. New
runs use it at once. A **strengthen pass** runs it on the kept inputs of listed declarations at the
lowest priority, in spare room only, starting with the weakest profiles (v4.33.1 first). Each result
is an ordinary run in a new environment record and adds evidence.

A counted kernel that rejects a listed declaration in this pass is a disagreement between kernels.
The run is recorded as failed and takes the listing back under the existing rule. An alert fires,
and QED's own finding becomes a defect record against one side.

### 9. The daily sample

The sample stays. Its draw is weighted by reads and citations, so that the records people use are
re-run most often. Its size comes from the re-check budget. Its purpose is unchanged: to catch
images that no longer reproduce and builds that differ.

## Consequences

- The 1,714 skipped candidates of the dry run and #258's projects become pending, then run.
- **Costs per toolchain:** one onboarding (build, corpus, measurement) and its storage while
  dormant. Record both for the first three toolchains onboarded and add the numbers here.
- **Costs per defect:** mostly a query. Runs happen only where the evidence falls below the listing
  rule, which is rare on six-kernel profiles and certain on two-kernel ones. That is another reason
  to strengthen v4.33.1.
- Release candidates multiply environments. The demand rule limits this to candidates someone pins.
- Decision 3's rule of equal reference hashes is new trust surface. It gets its own fixtures and the
  second reviewer.
- A `may_accept` defect can take many declarations out of search for a while. That follows principle
  1: QED does not call verified what its current policy would not list.
- New surfaces: `/toolchains`, the `rechecking` status, `defects` and `recheck` fields on theorem
  records in the API and MCP. Each needs its OpenAPI entry, page budget and accessibility check.

## Alternatives considered

- **A rolling window of the latest N releases.** It is cheaper. The dry run showed most demand
  outside any recent window, and the projects people search for are pinned where they were written.
- **Re-verify every listed proof on each new Lean release.** That costs a full build per project per
  month. It answers the maintenance question of decision 1, which no verdict depends on.
- **Re-run everything a defect touches.** It is correct but expensive. The recompute shows that most
  declarations on a six-kernel profile need no run.
- **Count newer kernels on older exports.** Measured unsound on v4.33.1 and v4.34 (Context).
  Decision 3 allows it only where reference hashes prove the definitions equal.

## Left open

- Nightly toolchains and forks of Lean (decision 2).
- A signal that a listed project still builds on the latest release (decision 1).
- Retention of kept exports, after the measurement in decision 7.
- Whether a defect record should notify the project's owner by email or webhook.

## Work

Each step is one pull request:

1. `toolchain_demand` query and `/toolchains` page, API and MCP (decision 2), read only.
2. `toolchain_onboarding` pending state in place of the refusal (decisions 2 and 4).
3. Onboarding pipeline with v4.34.1 and v4.35.0 as its first two toolchains (decision 3, #258).
4. `defects` table, log entries and the first scope predicates (decision 5).
5. Listing recompute and the `rechecking` status (decision 6).
6. Kept exports measurement, then the kernel-only re-check path (decision 7).
7. Re-check queue, ordering and budget (decision 7).
8. Strengthen pass (decision 8).
9. Weighted daily sample (decision 9).
