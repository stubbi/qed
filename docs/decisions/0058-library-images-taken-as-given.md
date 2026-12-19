# 0058: Take the pinned library image as given

Status: proposed, 19 Dec 2026, on the owner's decision of the same day. Amends ADR 0021
(decision 3: a run that took a library as given lists nothing) and ADR 0048 (decision 5, the
listing gate; decision 7, the held queue; decision 9, the room the replay keeps; decision 10, what
the status says). Touches what QED trusts: the pull request needs a second reviewer and the
owner's review. Amends what ADR 0055, decision 5, step 4, keys its library name table by, and its
decision 7's reuse key, for an image QED takes as given.

## Context

Since ADR 0021, a run in a library environment such as `v4.33.1-fc-9097e2f9` replays only its own
modules and takes the library's compiled modules as given. It is judged with no counted kernel, so
it lists nothing, until QED records a passing replay of that library image by the same kernels: a
sealed set (ADR 0048). ADR 0048, decision 7, holds the verify jobs of the environment while that
replay is pending. A change to a counted kernel binary, to `qed-modcheck`, to a counted kernel's
descriptor, to `library_replay::RULES` or to the profile's name is a new key, and the whole image
is replayed again: 16 to 38 hours at one root at a time (ADR 0048, "Consequences").

On 19 Dec 2026 at 18:32Z, `GET /api/v1/status` showed the replay of `v4.33.1-fc-9097e2f9` under
its current key pending with 141 roots passed, 5 in a fault and 2 running, no set sealed, and
9,985 verify jobs held for it since 13:24Z.

The toolchain's own compiled modules (`Init`, `Std`, `Lean`, `Lake`) are already taken as given in
every profile, from the checksum-pinned Lean release.

Asked whether QED must check the Formal Conjectures library, with Mathlib, Batteries, Aesop and
the rest, through its own kernels before anything built on it lists, the owner answered on 19 Dec
2026:

> we can trust them. no need to re verify them

What that gives up is stated below ("What the guarantee loses"), so that the owner's review of this
decision covers it.

## Decision

1. **A library image is `given` or `replayed`, per environment.** `qed_core::library_basis::GIVEN`
   names the images QED takes as given, each by its environment and image digest. Today it names
   one:

   | | |
   | --- | --- |
   | Environment | `v4.33.1-fc-9097e2f9` |
   | Image | `ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef` |
   | Sources | Formal Conjectures `9097e2f90e66d2f6244209cb1c07f7120d17ec53` and every package at the commit `deploy/environments/v4.33.1-fc-9097e2f9/pins.tsv` names (Mathlib `0df444a3`, Batteries `4488d40d`, Aesop `3448c0bc`, Qq, Plausible, ProofWidgets, ImportGraph, LeanSearchClient, Cli), with Lean v4.33.1 |
   | Build | QED's Library images workflow, from source, offline, `lake --no-cache` (ADR 0019), signed in run 47990341868 after a layout-only repack (ADR 0033) |

   Every other image is `replayed` and behaves as before. The table is code: a change of what QED
   trusts is a reviewed pull request with a second reviewer, and the listing rule checks the table
   itself, without the database or the worker's configuration. A rebuilt image has another digest,
   and is `replayed` until a change names it. A setting of the worker was considered and not
   chosen: it would let a configuration change alone widen what QED trusts.

2. **Runs on a `given` image count their kernels.** A run records the image in its attestation
   (`environment.library`, decision 4). `listing::library_given` holds when that record is well
   formed, names the image the run mounted (`environment.images.environment`), and the table names
   the run's environment and that image. A run that took its library's compiled modules as given
   counts no kernel only when neither that nor a named replay set holds
   (`listing::library_without_basis`, which replaces `took_library_as_given`). The record path
   (`db::record`) and every reader that judges a run again (`read::theorems::run_record`,
   `publication::decide`, `db::native::released_theorems`, `module::status`) use the same rule.

3. **What is still checked is unchanged.** Every declaration of the run's own modules, the
   challenge's and the solution's or a project's and its fetched packages', is replayed by every
   counted kernel of the profile (`v4.33-module-replay+v4.36-advisory`: `qed-leanchecker` and
   lean4lean in module replay), after `check:modules` and the build checks of ADR 0005. The gate is
   the same: a run passes only when every counted step is `ok`; a kernel that rejects fails the
   run and a fault leaves it without a verdict, and neither lists. A declaration lists as verified
   or conditional only when the toolchain's own checker and a kernel of another family accepted it
   (`listing::judge`). Axioms and `sorry` are judged as before.

4. **The attestation names the basis.** In a `given` environment the run's environment record
   holds:

   ```json
   "library": {
     "basis": "given",
     "image": "ghcr.io/stubbi/qed-env@sha256:ab24a654…cfabef",
     "decision": "docs/decisions/0058-library-images-taken-as-given.md",
     "note": "Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do not check them again (ADR 0058)."
   }
   ```

   It is part of the seal. `seal()` refuses a record that is not `given`, has no digest, has no
   decision or note, or names another image than the one the run mounted. The field is left out
   in every other environment, so earlier attestations keep their form and digests. A run that
   also names a sealed replay set keeps `library_replay` beside it, as the stronger evidence.

5. **The pages and the API say it.** A listed theorem's page says under its kernels, and the API's
   `note` adds: "Every counted kernel checked the run's own modules. QED takes the library under
   them, `<environment>`, as given." followed by the sentence of decision 4. The theorem and
   verification records carry `environment.library` (`basis` `given`, `replayed` or `none`, the
   image, the decision, the replay set when QED holds one, and a note). A run's page names the
   basis beside its environment. `GET /api/v1/status` gives each replayed image's `basis` and what
   it means. Nothing says that QED checked the library.

6. **The replay becomes optional evidence for a `given` image.** It keeps running where
   `QED_LIBRARY_REPLAY` names the image, with the same roots, records and set:
   - it holds no verify job: the worker's runtime is never `pending` for a `given` image, so
     `hold_job` is never called and the loop's first pass lets go every job held before
     (`release_holds`);
   - it keeps no room: the job loops lease every run the quotas leave (`reserved` is 0);
   - it claims a root only while no verify job is ready (`db::jobs::verify_ready`), so it runs in
     room the queue leaves free. A root that runs keeps its run until it ends; each of its steps
     may take 30 minutes (ADR 0048, "Context");
   - it gates no listing. A sealed set is still named in later runs' attestations
     (`library_replay`), and a theorem's page then says that the same kernels replayed the library.

   A failed root still stops the replay and seals no set, as ADR 0048 decision 4 says; it changes
   no listing. In a `replayed` image the replay holds jobs and gates listings as before.

7. **Runs recorded before this change are judged as they were.** Their attestations have no
   `environment.library`, so under the rule of decision 2 they still count no kernel, at record
   time and at every read. See "Runs recorded before this change".

## What is taken as given

For a run on a `given` image, besides what every module-replay run takes as given (ADR 0021,
ADR 0048: the toolchain's compiled modules, Lean's reader of compiled files, what no kernel checks
in any profile):

- every compiled module of the image, 10,877 modules with 612,940 constants in their last parts
  (ADR 0048, "Context"), as the image's digest pins them;
- QED's own build of them: the Library images workflow's fresh hosted runner, the build code of
  every pinned package and of ProofWidgets' npm tooling, which ran with write access to the build
  tree (ADR 0021, "What the run takes as given"), and the workflow's signing identity;
- Lean's kernel as it ran during that build, once for each declaration.

Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
build time; QED's counted kernels do not check them again (ADR 0058).

## What the guarantee loses

- **One kernel instead of two.** A library constant was checked once, by Lean's kernel, while QED
  compiled the image. lean4lean, the second counted kernel, never checked it, so a bug in Lean's
  kernel that admits a false library theorem is not caught by a second family. The run's own
  declarations still have both.
- **The compiled files are trusted.** The replay re-read every built `.olean` with QED's kernels
  and `qed-modcheck`. Without it, a compiled file that differs from what Lean's kernel checked (a
  build step with write access that rewrote it, a fault of the build runner, a module whose parts
  disagree) is not caught. ADR 0048 measured `qed-modcheck --report` accepting all 10,877 modules
  of the image, once, outside any record.
- **A source can turn the check off.** Lean's kernel checks a declaration at build time only when
  the build leaves it on: `set_option debug.skipKernelTC true` in a source, or the same option in
  a package's Lean arguments, skips it. Nothing in QED checks the pinned sources for that today.
  A replay would catch such a declaration; QED now takes the build's word for it.
- **The library's sources are upstream's.** Their content is whatever the pinned commits hold.
  That was true before; the replay only checked that QED's kernels accept what was built from them.

These hold for library constants only. Everything a run declares itself is checked as before.

## What happens to the replay machinery

It stays, as optional evidence for `given` images and as the gate for `replayed` ones. ADR 0048's
decisions 1 to 5, 8 and 10 are unchanged. Decision 7 (the held queue) and decision 9's room apply
only to `replayed` images. Decision 4's failed root stops only the replay and no listing for a
`given` image. The tables, records and sets stay; nothing is deleted. Operators may also turn
`QED_LIBRARY_REPLAY` off in stubbi/cloud, which stops the replay and lists exactly as with it on.
"For the owner" asks whether to keep it or remove it.

## ADR 0055: the name table and the reuse key

ADR 0055, decision 5, step 4, builds the library name table "once per image, under the key of the
image's sealed replay". A `given` image may have no sealed replay. For a `given` image the table is
keyed by the pinned image's digest, the one `library_basis::GIVEN` names, together with the
SHA-256 of the program that builds the table, so that a new builder builds a new table. It stays
content-addressed, and the attestation names its SHA-256 as before. For a `replayed` image it
stays under the sealed replay's key.

ADR 0055, decision 7, keys a reused result by "the sealed replay record the run names". For a
`given` image the key holds `environment.library` instead, so that no verdict recorded before this
decision answers a request after it, and none recorded under a basis answers under another.

## Wording for AGENTS.md principle 1

ADR 0056 also changes principle 1. This decision would change its first sentence to:

> **Only what we verified.** An entry is public only after a QED verification passed: a sandboxed
> build, an export of the compiled environment, a replay of the run's own declarations through
> every kernel QED counts, and an axiom check. Library constants rest on QED's own build of the
> pinned sources, which Lean's kernel checked at build time; QED's counted kernels do not check
> them again (ADR 0058).

This pull request does not edit AGENTS.md, so that the owner can accept one wording for both
decisions. `docs/verification.md` takes the second sentence in this change: in "What a run may
bring", the sentence "The packages were built from source into the environment image and rest on
the library replay" becomes "The packages were built from source into the environment image.
Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
build time; QED's counted kernels do not check them again (ADR 0058)", for a `given` image, with
the replay rule kept for `replayed` ones.

## Runs recorded before this change

**Is the listing decided again at read time?** A theorem's listing is not. `db::record` judges each
declaration once, when the run is recorded, and writes `declarations.status` and `theorems.status`;
pages, search, sitemaps, feeds and the API read those columns. Four places judge a run again from
its sealed attestation, all through `listing::counted_kernels`:

- `read::theorems::run_record`: the status a run gave a declaration, for a theorem's run history;
- `publication::decide`: whether a batch item's private pass is published, when the worker checks
  its source, and again for waiting items (`requeue_waiting`, when a replay set is sealed);
- `db::native::released_theorems`: when an owner releases a native revision;
- `module::status`: a module record's `kernels_accepted` or `unchecked`.

Each reads the attestation alone. An attestation recorded before this change has no
`environment.library`, so all four still find that its run counts no kernel. Nothing that a run
recorded before this change lists, at record time or at a read.

**Did their own kernel steps run and pass?** For every such run whose result is `pass`, yes. A run
passes only when every counted step is `ok` (`RunResult::of_steps`), so `check:modules` and both
counted module kernels accepted every run module. Those kernels were the binaries before 19 Dec
2026: `qed-leanchecker` then skipped a redeclared theorem unchecked (stubbi/qed#176, ADR 0052's
`may_accept` record), and lean4lean `61ff34d` refused every redeclared name, so a pass of both
rules that case out. In production these are private batch runs of Left to Solve items: 3,425
verify jobs had ended `done` by 18:32Z, the Left to Solve items among them. The public API does
not say how many of their runs passed in this environment.

**Can they list without a new run?** No. Their theorem rows say `unchecked`, written when they were
recorded; only a new record changes them, and a migration or a tool that rewrote them would edit a
verdict (AGENTS.md, Rules). Judging their attestations by the table instead of the record was
considered and not chosen: the sealed record would not name the basis it lists on, the readers
above would disagree with the stored status for them, and the listings would rest on the binaries
before #176, which ADR 0052 expects no listing to rest on.

**How they run again, without changing ADR 0045's batch contract.**

- The 9,985 held jobs need nothing. The worker lets them go on its first pass, they run under this
  rule, and they list.
- A batch item recorded before this change waits with `library_replay_required`, whose detail now
  says to submit the item again in a new batch once QED takes the library as given. That is the
  path ADR 0045 already gives ("Each costs one more private run when the observer submits it
  again"). The client resubmits; QED queues nothing by itself, so no finished item turns back to
  `queued`. The resubmission is a new item with its own job and run, which publishes as any
  verified pass does. A cache of identical inputs (stubbi/qed#325, open) must not answer it from
  the old run, so that cache's key needs the run's library basis.
- A public candidate whose latest QED run in the environment passed and lists nothing lists only
  through a new job of the candidate. On 19 Dec 2026 the status counted 11 public candidates in
  all. Which runs to repeat, and at what pace beside the queue, stays the decision of its own that
  ADR 0048's "Consequences" names; this change queues none.

## Consequences

- No verify job waits for a library replay in `v4.33.1-fc-9097e2f9`. A change to a counted kernel,
  `qed-modcheck`, a descriptor or the profile name no longer stops the queue there; it starts a new
  optional replay under the new key.
- Runs there list when their own modules pass every counted kernel, from the first run after the
  worker with this change starts.
- ADR 0021's decision 4 stays: a library environment gets no environment sweep. Lifting it for a
  `given` image is a separate decision.
- ADR 0052's re-checks apply to a `given` image's runs as to any: a `may_accept` record for a
  counted kernel covers their own declarations. A defect in Lean's kernel at the build, or in the
  build, has no record kind yet; it would need a new image and a change of the table.
- Withdrawing the decision for an image is a change that removes it from the table. New runs then
  count no kernel without a set. Listings already made stay until re-checked; ADR 0052's `relist`
  is the way to take them back.

## For the owner

1. **The replay machinery.** Keep it as optional evidence, as built here: it runs in spare room,
   holds no job, gates no listing, and a sealed set is named in later attestations as stronger
   evidence. Or remove it: delete ADR 0048's loop, the worker's runtime, the hold and the room
   reservation, and keep the tables and records for history; `replayed` images then cannot list
   at all until another way exists. Recommended: keep it.
2. **Principle 1.** Accept the wording above, combined with ADR 0056's into one sentence.
3. **Items recorded before this change.** Ask the Left to Solve observer to resubmit them (one
   private run each), or leave them waiting.
4. **What the guarantee loses.** Confirm that the four points of "What the guarantee loses" are
   what you accepted.
5. **A guard on the sources.** A recorded check that no source or package option at the pinned
   commits sets `debug.skipKernelTC` would make "Lean's kernel checked at build time" a fact QED
   verified for this image. It reads the sources once and needs no new image. Not done here.
