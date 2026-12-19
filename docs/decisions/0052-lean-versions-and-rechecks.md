# 0052: Lean versions by demand, re-checks by evidence

Status: accepted, 18 Dec 2026. Builds on ADR 0003 (kernel profiles), ADR 0008 (environment images),
ADR 0018 (warm capacity), ADR 0021 and ADR 0048 (library replays), ADR 0023 (module records),
ADR 0025 (verification at registry scale), the `qed.kernel-build/v1` identity of ADR 0028 and the
job classes of ADR 0030. Replaces the one-off profile work of stubbi/qed#258 with a rule. Amends the
re-verification rules of `docs/verification.md` (decision 7). Touches the trust boundary
(decisions 3, 6, 7 and 8) and needs a second reviewer. Amended 19 Dec 2026: lean4lean for v4.33.1
moved from `61ff34d` to `8a3735a` in place, before steps 4 to 6 exist ("Before the defect
records"). Amended again 19 Dec 2026 (stubbi/qed#299): the lean4lean and con-leche that Lean ships
from v4.35.0 are not built for the release, the nanoda of v4.35.0 runs as advisory, two counted
families must read an export with different code (decision 3), and v4.36.0's counted lean4lean is
owed a record.

## Context

**Each toolchain needs its own counted kernels.** A kernel's built-in support (GMP arithmetic,
`String` and `Char` literals, `Decidable`, `Nat.decEq`) follows the definitions of the toolchain it
was built for. Those definitions change between releases.

- QED measured that lean4lean from v4.36 rejects the v4.33.1 `Init` export, with an unknown
  constant `Decidable.intro`, and that nanoda panics on it (`docs/verification.md`, "Lean v4.33.1").
- An external report linked from #258 found that lean4lean built for v4.35 refuses a v4.34 export
  with an unknown constant. The same report found that lean4lean built for v4.34 accepted the
  820,536 declarations of that closure in about 55 minutes. QED has not measured this itself.

So the cost of a Lean version is the cost of one environment: the toolchain, the programs QED builds
against it, a lean4lean built for it, a measured profile, a run of the attack corpus, and image
space.

**Demand sits outside the versions QED has.** The verify image holds v4.33.1 and v4.36.0. The
3 Dec dry run stored 1,714 of 1,736 candidates as skipped because no environment matched their
toolchain and Mathlib (`docs/sources.md`). Projects people look for pin v4.34.0-rc2, v4.34.1,
v4.35.0-rc3, v4.35.0-rc4 and v4.35.0 (#258). Lean publishes a release about once a month, each after
several release candidates.

**Re-verification today** (`docs/verification.md`, "Re-verification") has three sweeps:

- once per new environment, for candidates whose latest run used another environment of the same
  toolchain;
- a daily sample of 20 listed candidates;
- one more attempt after a fault.

A fault, or a run in another environment, changes no listing.

No record says that a kernel, exporter, toolchain or verifier release has a known defect. Nothing
decides which runs a defect affects or what happens to their listings. ADR 0028 says a different
kernel binary needs a new replay. It does not say which earlier runs to repeat.

**The evidence to answer that is already stored.** Every run records its environment, its verifier
version and its kernel binaries by SHA-256 (ADR 0025). Every declaration row records which counted
kernels accepted or declined it, by kernel name (`declarations.kernels`). The blob store keeps
exports by hash up to `QED_KEEP_EXPORTS_UP_TO` bytes (256 MiB by default). The environment sweep
(`crates/qed-worker/src/sweep.rs`) re-runs every verified or failed candidate of a toolchain, except
direct verification requests, with a full build, whenever an environment of that toolchain appears.
A theorem's status (`theorems.status`) is stored when the worker records the run, by `listing.rs`.

## Decision

### 1. A verdict belongs to its toolchain

A run's verdict is the record for the toolchain, kernels and verifier it names, and it stays so. QED
never re-runs a proof on a newer Lean to keep it listed. Whether a proof still builds on a later
release is a question about maintenance. It is not part of the verdict. A page may show it later as
a separate fact. This ADR does not add that.

### 2. Support follows demand

A toolchain is the exact string of a `lean-toolchain` file: a release or a release candidate. A
toolchain is **wanted** when one of these pins it:

- the head commit of a tracked project, or a source selection;
- verification requests from at least three distinct accounts in the last 180 days. An account
  counts when it is at least seven days old and not suspended.

Ingest selects whole public catalogues, so the first rule makes nearly every toolchain that a
public project pins wanted. That is intended: every theorem of every project QED can build.

A single request does not make a toolchain wanted. This keeps one account from starting
onboardings. Which toolchains are wanted, and by how many candidates, is a query.

QED onboards wanted toolchains (decision 3) in order of the candidates waiting for each. It starts
at most `QED_ONBOARD_PER_WEEK` (default 2) a week. A request on a release or release candidate that
is not served yet is no longer refused, whether the toolchain is wanted yet or not. It becomes
`pending_toolchain` and counts as demand. Its status names the toolchain and says either how many
more accounts would make it wanted or its place in the onboarding order. This is a new pending
state beside ADR 0025's `pending_resolution` and `pending_dependencies`, and it joins the status
contract of #175 step 63. It runs when the environment serves. When the gate of decision 3 fails
and the toolchain becomes `unsupported`, held requests stay held and show the reason. They run if a
later gate passes, and their owner can withdraw them at any time.

Nightly toolchains and forks of Lean are out of scope. A request on one is refused with that reason
("QED has no environment for …", `crates/qed-worker/src/verify.rs`) and recorded as `unsupported`.
It still counts as demand, so that the scope can be revisited with numbers.

This decision covers core environments: the toolchain and no library. A candidate that imports
Mathlib also needs a library for its toolchain and Mathlib commit. Libraries come from the registry
under #175 (ADR 0028, ADR 0030, step 61). Onboarding a toolchain is what lets the registry build
packages on it.

### 3. Onboarding is a pipeline

For a wanted toolchain T the pipeline runs in the library namespace at background priority
(ADR 0030):

1. Build from pinned sources, with no network after the fetch:
   - T's toolchain manifest (ADR 0028);
   - `qed-export`, `qed-leanchecker` and `qed-modcheck` against T;
   - lean4lean at the last commit that targets T;
   - every other kernel at a commit that targets T, where one exists.

   Each kernel binary gets its `qed.kernel-build/v1` identity.
2. Export T's `Init` and `Lean`, and write T's reference table (`qed-verify reference`).
3. Choose the counted kernels. A kernel counts on T only if it was built for T. From v4.35.0 on,
   Lean releases ship their own kernels, exporter and comparator, and two of them are not built for
   T (`docs/verification.md`, "Lean v4.35.0, v4.36.0 and v4.37.1"):
   - lean4lean: v4.35.0, v4.36.0 and v4.37.1 build one tag of it with that tag's own toolchain,
     and it lacks lean4lean's fixes `ba5cc53` and `8a3735a`;
   - con-leche: each release builds a commit written for another release, by its `lean-toolchain`:
     v4.35.0's `67f0463` for v4.35.0-rc3, v4.36.0's `b46cb0e` for v4.33.0, v4.37.1's `b399852` for
     v4.36.0. It declines an export whose definitions behind its built-in reductions differ from
     its pins, a fault and never a pass, but the owner decided on 19 Dec 2026 that it counts only
     where built for T ("Advisory where not built for T").

   So each of the two counts on T only as QED's build of the last commit whose `lean-toolchain` is
   T, built with T's own Lean, pinned by commit and SHA-256, with no network after the fetch, and
   qualified on T's `Init` and `Lean` (steps 4 and 5). Where no commit targets T, it does not count
   on T, and the one T ships runs as advisory. Every other kernel that starts runs as advisory. The
   owner decided on 19 Dec 2026 that nanoda 0.4.19, which v4.35.0 ships, runs as advisory too: the
   replay of step 5 ended it by SIGKILL at 14.4 GB on v4.35.0's own `Lean`, and it lacks
   nanoda_lib's later fixes `14a85b7`, `2dbe93c` and `c1155e8`. The counted sets:
   - v4.35.0 (`v4.35-five`): Lean's kernel and its paranoid mode, con-ron, lean4lean `b3ad4b3` and
     con-leche `c11cd43`, QED's builds of the last commits on v4.35.0;
   - v4.37.1 (`v4.37-four`): Lean's kernel and its paranoid mode, nanoda 0.4.31 and con-ron. No
     lean4lean or con-leche commit targets v4.37.1;
   - v4.36.0 (`v4.36-six`) keeps the six it ships until its own pull request makes its nanoda
     0.4.17 advisory (ended by SIGKILL at 14.6 GB on v4.36.0's `Lean`) and counts QED's lean4lean
     `d0d21c1` and con-leche `442df7e`. That change of kernels restarts v4.36.0's library replay
     once.

   Counting a kernel built for another toolchain, where the definitions its built-in support relies
   on are unchanged, is left open: no test is known that would catch a constant missing from such a
   list.
4. Run the attack corpus and the good fixtures on the proposed profile. The gate passes when every
   attack is refused, every good fixture passes, and the counted set meets the listing rule: T's own
   checker and a kernel of another family, and, where the counted kernels read a proof export
   (v4.35.0 on), two families that read it with different code. Each kernel of such a profile
   names its `reader`. Lean's `leanchecker --from-export` and QED's lean4lean share lean4export's
   `parseStream`, so one bug in it could mislead both. The owner decided on 19 Dec 2026 to require
   different readers ("Require different parsers"), and to apply it to the export profiles now and
   to v4.33.1 later ("Export kernels now, 4.33.1 later"). On v4.35.0 a declaration that rests on
   axioms the con kernels decline is therefore not listed. A step that records no reader reads as
   its family's own, so v4.33.1, v4.36.0 and every recorded run are judged as before. v4.33.1's two
   counted kernels load the run's `.olean` files through Lean's own import code, one reader: a
   known gap. The owner's reason its risk differs from a shared export parser's is that QED's own
   sandboxed compile writes those files, not the submitter. The follow-up is a second independent
   counted kernel on v4.33.1, after its library replay seals, because a change of its kernels
   restarts that replay.
5. Measure the time and memory of each kernel on the `Init` and `Lean` exports, for the step limits.
6. Open a pull request with the environment file, the profile, the measurements and the corpus
   result. Toolchains that finish in the same week share one pull request and one trust-boundary
   review. The merge train merges it after the checks. A person reviews policy. No person writes a
   verdict.

The goal is a serving environment within 14 days of a toolchain becoming wanted. An alert fires when
a wanted toolchain has waited longer. The toolchains already wanted when the pipeline ships (#258)
are a backlog with a dated plan of their own, and the alert starts after it is cleared. The queue
length is a metric. If it grows, raise `QED_ONBOARD_PER_WEEK` or the review capacity.

The same gate (steps 3 to 5) applies to every later change of a profile: a new kernel build for a
served toolchain is used only after it passes. When the attack corpus grows, or the verifier's
trusted side changes, CI runs the corpus again on every `serving` and `dormant` profile. A failure
there is QED's own finding and becomes a defect record (decision 5).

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
  manifest digests, verifier versions, environment ids. A defect in code that a kernel family
  shares lists every member of the family. Lean's C++ kernel is shared by `leanchecker`,
  `leanchecker-paranoid` and `qed-leanchecker`, so a defect in it lists all three;
- `effect`: `may_accept` (a false statement could pass), `may_reject` (a true one could fail), or
  `may_fault`;
- `scope`: the name of a reviewed predicate in `qed-core` that narrows the affected declarations,
  for example "rests on an axiom outside the standard three", or `all`. A predicate is code with
  tests. It is never free text;
- `source`: the upstream report or QED's own finding;
- `fixed_by`: the identities that fix it, per toolchain, when known. For T's own checker this can be
  a build of T's own source with the upstream fix applied. `qed.kernel-build/v1` binds patches, so
  that build has its own identity and passes decision 3's gate like any other.

A record lands through a pull request, as policy does. Records are never edited. A correction is a
new record that supersedes the old one, and `relist` (decision 6) runs again for both scopes. A
record that withdraws a defect runs `relist` again only for declarations whose current status that
record's `relist` set. It never passes over a later run of the same subject, and it still removes
the builds of every other active record. Each record is appended
to the hash-chained log (ADR 0003), so anyone can check when QED knew of a defect and what it did
about it.

### 6. What a defect does

**Verdict and status.** The verdict is the attestation and each kernel's result in it. Nothing in
this ADR changes either. A theorem's status is derived from them by the listing rule
(`listing.rs`), which is policy. Today the worker stores the status once, when it records the run. A
defect record changes the policy, so a new worker job, `relist`, runs the same `listing.rs` rule
again on the stored kernel results and stores the new status. It always removes the builds of
every active record, of any effect, whose scope covers the declaration, never only those of the
record that started it. A record is active until a later record supersedes or withdraws it. No
person and no hand-written query sets a status. A migration adds `rechecking` to
`theorems_status_check`.

**`may_accept` in counted kernels.** For each listed declaration whose acceptance set includes an
affected kernel and that matches the scope, `relist` judges it without every affected kernel.

- The rule still holds. The declaration stays listed. Its page names the defect and says that the
  verdict holds without those kernels. No run is needed. On a `v4.36-six` profile this is the case
  for a defect in nanoda, lean4lean or one con kernel.
- The rule fails and `fixed_by` names a fix for T. The status becomes `rechecking`, and decision 7
  queues a run. A `rechecking` declaration answers with 200, shows its last verdict, the defect and
  the queue position, and has `noindex`. It leaves the sitemap, search and feeds until the run ends.
- The rule fails and there is no fix for T yet. The status becomes `unchecked`, with the defect
  named on the page. When a fix for T is recorded, the declaration moves to `rechecking`.

The listing rule needs T's own checker. A defect in Lean's kernel therefore fails the rule on every
profile, `v4.36-six` included, and every in-scope declaration takes the second or third path. On
two-kernel profiles such as v4.33.1, a defect in either kernel does the same.

**Library replays.** A sealed replay of a library image (ADR 0021, ADR 0048) counts only through the
kernel binaries that ran it. When those binaries are affected, the replay stops counting for them.
`relist` judges every declaration whose run named that replay as above, and decision 7 queues a new
replay of the image with the fixed binaries before the declarations that rest on it.

**`may_accept` in the exporter, the comparator, the verifier's trusted side or an environment
image.** These can mislead every kernel at once. Every in-scope declaration whose run used an
affected identity becomes `rechecking`, or `unchecked` while no fix exists. The scope predicate
keeps this narrow. A defect that cannot be narrowed applies to all.

**`may_accept` in the toolchain outside the kernel.** A bug in the elaborator does not change a
kernel's verdict. It gets a record for the pages and causes no listing change. A bug in the compiler
can make `native_decide`'s axiom prove a false statement. Its record has the scope "rests on
`native_decide`'s axiom", and those `conditional` declarations are handled as for the exporter
above.

**`may_reject` and `may_fault`.** `relist` judges the declarations in scope without the affected
builds. A declaration whose remaining stored results meet the rule is listed again, with no run.
This is how a wrong rejection by a new kernel (decision 8) is undone. For the others, once
`fixed_by` names a fix for T, or T's profile no longer counts the affected kernel, decision 7 queues
the failed and faulted candidates in scope again, at background priority. Before that, a re-run
would repeat the same result, so none is queued.

### 7. Re-checks

**Successor environments.** An environment S succeeds an environment E when both serve the same
toolchain string and every difference between them is named by one reason: the `fixed_by` of a
defect record, with that record's scope, or a profile change that passed decision 3's gate, with the
scope `all`. The environment file records `succeeds` and the reason. The difference may be a kernel
build, a patched own checker, the exporter, the comparator, the verifier's trusted side or the
image. Succession is a chain: E, S1, S2 and so on, one reason per link. A re-check of a run in E
runs in the newest link of E's chain, and its scope is the union of the scopes of the links between.

This amends three rules of `docs/verification.md`, "Re-verification":

- A run in another environment changes no listing. Now a run in a later link of the chain of the
  listing's environment, of the same subject, lists and takes back as a run in the same environment
  does, for the declarations in that scope. This holds for every such run: a `recheck`, a strengthen
  run and a user's run. A failed run takes the listing back. A passing one lists under its own
  verdicts.
- Each new environment of a toolchain gets a sweep. A successor gets none. Its runs come from
  `recheck` jobs and the strengthen pass alone, within their budget. Other new environments keep the
  sweep.
- A fault changes no listing. Now a second fault of a counted kernel in a strengthen or `recheck`
  run on a listed declaration makes it `rechecking` (decision 8).

**Paths.** A re-check takes the cheapest path that is enough, and every path ends in an attestation:

1. **Relist.** Decision 6, a stored-results job with no run.
2. **Kernel only.** Only for a defect whose `affects` names kernel builds alone, on an
   export-profile run, and only when every link of the chain between the run's environment and S
   changed kernel builds alone. A link that changed the exporter, the comparator, the verifier's
   trusted side or the image sends the run to path 3, because the earlier export may rest on it. The
   trusted side reads the earlier run's raw export, its own-declaration inventory and its describe
   lines from the blob store, each matched against the hash in that run's attestation. It has each
   kernel's checked export derived again with the same filters (`standard_axioms_only`, unsafe and
   partial), in a sandboxed step as today, and requires each to match the recorded
   `checked_export_sha256`. The trusted side reads only the hashes. Then every counted kernel of S
   runs on it. No build runs. The attestation names the earlier run and the hashes it reused, and
   the verdict comes from S's kernels alone.

   This amends ADR 0023's rule that a re-run of judged inputs rebuilds from source, for this path
   only. The defect is in a kernel, so the build and the export are not in question, and both were
   made in the sandbox and sealed by hash. The daily sample keeps the rule and rebuilds.
3. **Full run.** For a module-replay run, for a defect in anything else, and when an input of path 2
   is not kept.

Path 2 needs the raw export, the inventory and the describe lines of each listed run, past
`QED_KEEP_EXPORTS_UP_TO`. Measure their storage on the 92-pair cohort and one Mathlib project first.
Keep them for as long as anything is listed from them only if that measurement fits the storage
budget. Otherwise path 3 serves.

**Scheduling.** Re-checks are their own job kind, `recheck`, whose subject is a run and the defect
that queued it. They pass the fair admission gate with library work (ADR 0030, #175 step 24), in
spare room. They never take a turn from a user's request. They are ordered by:

1. effect (`may_accept` first);
2. whether a DOI was minted for the record;
3. listed dependents;
4. page and API reads in the last 30 days.

Each month's re-check compute has a budget (`QED_RECHECK_CPU_HOURS`). When the budget is spent,
`may_accept` work goes on and the rest waits. `/toolchains` shows each open defect with the
declarations affected, re-checked and waiting.

### 8. New kernels without a defect

A new kernel for a served toolchain, once it passed decision 3's gate, makes a successor environment
S. New runs use it. A **strengthen pass** runs at the lowest priority, in spare room only, starting
with the weakest profiles. For each listed or `unchecked` declaration of an export-profile run in E,
it makes a kernel-only run in S, as in decision 7, path 2. It runs only the counted kernels of S
that have no result on the same checked export (by `checked_export_sha256`) in the earlier run.
Results are matched by `qed.kernel-build/v1` digest and binary SHA-256, never by kernel name, so a
new build of lean4lean runs even though E's lean4lean has a result. A result from a binary that a
defect record affects is never reused. Where the inputs of path 2 were not kept, the pass skips the
declaration: it only adds evidence, so it never falls back to a full run.

The run's attestation names the earlier run and the reused kernel results. The combined acceptance
set is judged under S's profile only, and only when every counted kernel of S has a result on that
same checked export. The page names both runs and the date of each.

A rejection by a new counted kernel fails the run, and the listing rule decides as for any run in
the chain (decision 7): the run takes the listing back. An alert fires. If the new build turns out
to be wrong, a defect record against that build, with a `fixed_by` that passed the gate, relists
through decision 6. A defect record's scope is always a predicate. It never names declarations.

nanoda and lean4lean cannot reject: any exit other than 0 is a fault (`docs/verification.md`,
"Kernels per toolchain"). A fault from a counted kernel in a strengthen or `recheck` run on a listed
declaration counts as no result, so no combined judgement forms. The run is tried once more. A
second fault makes the declaration `rechecking`, out of search, and an alert fires. It leaves that
state through a run in which every counted kernel gives a result, or through a defect record against
the build.

### 9. The daily sample

The sample stays. Its draw is weighted by reads and citations, so that the records people use are
re-run most often. Its size comes from the re-check budget. Its purpose is unchanged: to catch
images that no longer reproduce and builds that differ.

### Before the defect records

stubbi/qed#298 moved the counted lean4lean of v4.33.1 from `61ff34d` to `8a3735a` in the existing
environments, not in a successor (decision 8), and the counted module kernels of v4.33.1 changed
for stubbi/qed#176 in the same release. Nothing stored changed: every run made before keeps its
attestation and its status, and its kernel steps name the binaries that ran
(`binary_sha256`, `version`, `from`). Three records are owed once step 4 exists:

- `component` kernel, `affects` every lean4lean build of `61ff34d`: each `binary_sha256` stored for
  a kernel step whose lean4lean `version` is `61ff34d`. QED built that commit from 2 Dec 2026
  (cf31ba2f), and its replay patch changed on 7 and 8 Dec (2125eba2, b199db1d), so there is more
  than one; `6ef5e1c9…fb82ca` is the last, keyed in `keyed-binaries.sha256` since 14 Dec. `effect`
  `may_accept`, `fixed_by` the `8a3735a` build, `source` lean4lean `ba5cc53` (a constructor field
  read as recursive in one check and not in another gave a recursor that proves `False`). On the
  two-kernel v4.33.1 profile it fails the listing rule, so each listed declaration in its scope
  becomes `rechecking` (decision 6). The scope predicate should be narrower than `all`, for
  example runs whose replayed modules declare an inductive type.
- `component` kernel, `affects` every `qed-leanchecker` build of v4.33.1 before 19 Dec 2026: each
  `binary_sha256` stored for its kernel steps before this change, `de0c2636…0651eb` the last.
  `effect` `may_accept` (a redeclared theorem skipped unchecked, stubbi/qed#176), scope
  module-replay runs. A run in a library environment lists only on a sealed
  replay of its image (ADR 0048), and the `61ff34d` lean4lean refused eight Mathlib modules of the
  pinned image, so no listing should fall in this scope; the record makes that checkable.
- `component` kernel, `affects` the lean4lean that Lean v4.36.0 ships, counted on `v4.36-six`:
  `binary_sha256` `baaec030a70c78562ced2c75866ab0d2410e81ce680b835179ed16570ad5ef97`, the one every
  `v4.36.0-core` kernel step named `lean4lean` stores, since the v4.36.0 tarball pin has not changed
  since 2 Dec 2026 (cf31ba2f). It is Kha/lean4lean `lean4-bundle-4.35` (`456abe5`), whose
  `Lean4Lean/Inductive/Add.lean` is that of `61ff34d`. `effect` `may_accept`, `source` lean4lean
  `ba5cc53` and `8a3735a`, `fixed_by` none yet: digama0/lean4lean `d0d21c1` targets v4.36.0 and has
  both fixes, and QED has no build of it. On `v4.36-six` the listing rule holds without lean4lean,
  so the record changes no listing. v4.35.0 and v4.37.1 ship the same file and run it as advisory.

Until then, listings made with those binaries stay as they are.

## Consequences

- #258's projects on v4.34 and v4.35 without Mathlib become pending, then run. The dry run's
  candidates that import Mathlib also need their library environments, which follow #175.
- **Costs per toolchain:** one onboarding (build, corpus, measurement) and its storage while
  dormant. Record both for the first three toolchains onboarded and add the numbers here.
- **Costs per defect:** a `relist` job over the affected declarations. `affects` names binaries, and
  `declarations.kernels` names kernels, so the job starts from a new indexed table of each run's
  kernel steps (run, kernel name, binary SHA-256, kernel-build digest). It selects the affected runs
  first, then their declarations by run. Measure the job at 10 million declarations before step 5
  ships. Runs happen only where the evidence falls below the listing rule. That is rare for a defect
  in one non-own kernel on six-kernel profiles. It is certain for a defect in T's own checker on any
  profile, and for any kernel defect on two-kernel profiles.
- Release candidates multiply environments. The demand rule limits this to the ones tracked projects
  or several accounts pin.
- A `may_accept` defect can take many declarations out of search for a while. That follows principle
  1: QED does not call verified what its current policy would not list.
- New surfaces: `/toolchains`, the `rechecking` status, `defects` and `recheck` fields on theorem
  records in the API and MCP. Each needs its OpenAPI entry, page budget and accessibility check.

## Alternatives considered

- **A rolling window of the latest N releases.** It is cheaper. The dry run showed most demand
  outside any recent window, and the projects people search for are pinned where they were written.
- **Re-verify every listed proof on each new Lean release.** That costs a full build per project per
  month. It answers the maintenance question of decision 1, which no verdict depends on.
- **Re-run everything a defect touches.** It is correct but expensive. `relist` shows that a defect
  in one kernel outside the own family needs no run on a six-kernel profile.
- **Count newer kernels on older exports.** Not shown sound. QED measured refusals on v4.33.1, and
  #258 reports one on v4.34 (Context).

## Left open

- Nightly toolchains and forks of Lean (decision 2).
- Counting a kernel on a toolchain it was not built for (decision 3).
- A signal that a listed project still builds on the latest release (decision 1).
- Retention of kept exports, after the measurement in decision 7.
- Whether a defect record should notify the project's owner by email or webhook.

## Work

Each step is one pull request:

1. `toolchain_demand` query and `/toolchains` page, API and MCP (decision 2), read only.
2. `pending_toolchain` state for held requests, with the accounts still needed (decisions 2
   and 4).
3. Onboarding pipeline, with v4.34.1, v4.35.0 and v4.37.1 as its first toolchains (decision 3,
   #258).
4. `defects` table, log entries and the first scope predicates (decision 5).
5. Run kernel table, `relist` job, the `rechecking` status and its migration (decision 6).
6. Successor chains, the amended take-back rule and the sweep exception in `docs/verification.md`
   and `sweep.rs`, and a line in its trust boundary for the hashes path 2 reuses (decision 7).
7. Kept exports measurement, then the kernel-only path (decision 7).
8. `recheck` job kind, ordering and budget (decision 7).
9. Strengthen pass (decision 8).
10. Weighted daily sample (decision 9).
