# 0058: Take the pinned library image as given

Status: accepted, 19 Dec 2026, on the owner's decision of the same day and the owner's answers of
that day ("For the owner"). Amends ADR 0021 (decision 3: a run that took a library as given lists
nothing) and ADR 0048 (decision 5, the listing gate), and removes the replay the worker ran under
ADR 0048 (decisions 6, 7 and 9, and the worker's side of decisions 1, 4, 8 and 10). Touches what
QED trusts: the pull request needs a second reviewer and the owner's review. Amends what ADR 0055,
decision 5, step 4, keys its library name table by, and its decision 7's reuse key, for an image
QED takes as given.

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
9,985 verify jobs held for it since 13:24Z. At about 20:00Z it showed the replay's set sealed
(`d421b2aed5b0951bb5098c96a8d6eb4b865e62ba715eb3632c4a8df5794c9554`, 205 roots passed, 5 roots
split after faults, the last root ended at 19:38:53Z), no verify job held and 9,973 ready: the
replay let the held jobs go when it sealed the set. It counted 11 public candidates: 9 verified, 1
failed and 1 queued.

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
   in every other environment, so earlier attestations keep their form and digests. No run
   recorded since this change names a replay set (decision 6); a run recorded before it that named
   the sealed set keeps `library_replay`.

5. **The pages and the API say it.** A listed theorem's page says under its kernels, and the API's
   `note` adds: "Every counted kernel checked each declaration of the run's own modules, except a
   theorem identical to one the library declares, which they take from the library. QED takes the
   library under them, `<environment>` at `sha256:<digest>`, as given." followed by the sentence of
   decision 4. Both counted kernels leave such a theorem out of the replay (`QedModules.toReplay`,
   stubbi/qed#176), so the note does not say they checked every declaration. A run that names a
   sealed replay set too says both. A run is described by the record its attestation sealed
   (`read::verifications::of_attestation`), not by the table alone: a run listed on an image that a
   later change takes out of `GIVEN` keeps `basis` `given` and its note, which then says that QED
   took that image as given when it recorded the run and no longer does, and that a new run on it
   counts no kernel. Its declarations are not called unchecked: a recorded run read back is judged
   from the record it sealed (`listing::counted_kernels_as_recorded`), not from today's table. The
   theorem and verification records carry `environment.library` (`basis`
   `given`, `replayed` or `none`, the image, the decision, the replay set when QED holds one, and a
   note). Every run's page names the basis beside its environment, with the image it took as
   given as `<environment> at sha256:<digest>`, and so does every listed
   theorem's page. `GET /api/v1/status` gives each replayed image's `basis` and what it means.
   Nothing says that QED checked the library.

6. **QED no longer replays library images** (the owner's answer of 19 Dec 2026, "Remove it").
   Removed:
   - the worker's replay loop and runtime (`qed_worker::library_replay`), and with them the
     claims, heartbeats, splits, plans and seals the worker wrote (`db::library_replay`);
   - the hold: no verify job waits for a replay (`hold_job` is gone, and neither a run alone nor
     the lead of a pair group looks for a hold);
   - the room kept for roots: the job loops lease every run the quotas leave, and replay roots no
     longer count as running (`runs::RUNNING_SQL`);
   - the naming of a sealed set in a new run's attestation (`Context::library_replay`);
   - the settings `QED_LIBRARY_REPLAY`, `QED_LIBRARY_REPLAY_MEMORY` and `QED_LIBRARY_REPLAY_RUNS`:
     a worker that finds one set to anything but empty or `off` logs a warning naming it and
     starts as usual;
   - the gauges `qed_library_replay_roots{environment,state}`, `qed_library_replay_set{environment}`,
     `qed_library_replay_stuck{environment,root}` and
     `qed_library_replay_pending_seconds{environment}`, and the log warning for a plan that is
     `stalled`. `qed_verify_lease_budget` is now `qed_verify_run_slots`, with no run kept back.

   Kept:
   - the tables `library_replays`, `library_replay_sets`, `library_replay_plans`,
     `library_replay_splits` and `library_replay_holds`, and the root records in the blob store,
     for history. `GET /api/v1/status` still shows them under `library_replays`, with `basis`;
   - `db::library_replay::set_holds` and `listing::names_library_replay`, so a run recorded naming
     the sealed set keeps counting its kernels, at record time and at every read;
   - the verifier's runner of one root (`pipeline::run_library_root`, `qed_verify::library_replay`)
     and the Kubernetes executor's support for it, with their tests and the attack tests on a root
     in `crates/qed-verify/tests/attacks.rs`: the attack corpus only grows (AGENTS.md).

   **Held jobs are let go when a worker starts.** `app::release_replay_holds` calls
   `db::library_replay::release_holds` once at start: every verify job still held, whose `run_after`
   is still its hold's `until`, is due at once, its candidate's reason no longer says it waits for
   the replay, and every hold row is deleted. A second start finds none. If the database cannot be
   reached then, each held job is due when its hold runs out, six hours at most after it was held.
   No step is manual. Tests: `db::library_replay::tests::held_jobs_are_let_go_once` and
   `app::tests::a_worker_that_starts_lets_held_jobs_go`. In production the replay let the 9,985
   jobs go itself when it sealed its set (Context); the start covers any job still held, for
   example by a worker of an earlier release during the rollout.

   **A `replayed` image can no longer list**: a new run on it names no set. So every library image
   QED builds from pinned sources is in `GIVEN`. There is one: `v4.33.1-fc-9097e2f9`
   (`deploy/environments/v4.33.1-fc-9097e2f9`, the only environment
   `.github/workflows/library-images.yaml` builds). The core environments (`v4.33.1-core`,
   `v4.36.0-core`) have no library image. The catalogue's `v4.33.1-mathlib-0df444a3` has no image
   QED built from source and serves no run (`deploy/README.md`); built, it needs its own entry. No
   `replayed` image is live: on 19 Dec 2026 the status named one library image, `ab24a654…` of
   `v4.33.1-fc-9097e2f9`, which is the one `GIVEN` names.

7. **Runs recorded before this change are judged as they were.** Their attestations have no
   `environment.library`, so under the rule of decision 2 they still count no kernel, at record
   time and at every read, unless they name the sealed set. See "Runs recorded before this change".

8. **Public results recorded without a basis run once more** (the owner's answer of 19 Dec 2026,
   "Re-run them"). Once for each image `GIVEN` names, housekeeping queues a `sweep` job with reason
   `library-given` (idempotency key `sweep:library-given:<environment>:<image digest>`). It queues one
   verify job for each public candidate whose latest QED run, at its current inputs, was in that
   environment, passed, and names no basis for its library (`listing::library_without_basis`),
   unless a verify job already works on it (`sweep::library_given`). The new run records
   `environment.library` and lists as any other. The key makes it once per image: a worker that
   starts again queues nothing, and neither does the same sweep run twice. Its query leaves out in
   SQL each run whose sealed record already takes the image as given, and reads the rest by
   candidate id, 500 at a time; the listing rule decides each of those. A change that swaps the
   digest `GIVEN` names for an environment gets a new key, so its sweep queues every public run
   that passed there on the old image, which no longer has a basis. A migration was considered and
   not chosen: it would have to judge attestations in SQL, while the sweep uses the listing rule
   itself. On 19 Dec 2026 the status counted 11 public candidates in all; the sweep takes those of
   them that passed without a basis. Batch items are not public candidates (below).

9. **A one-time scan of the pinned sources** (the owner's answer of 19 Dec 2026, "Accept, add the
   scan"). For each library version `GIVEN` names, a recorded check searches the pinned sources
   and the package options once for anything that turns Lean's kernel check off at build time:
   `debug.skipKernelTC`, set in a source or in a package's Lean options, and a metaprogram that
   adds a declaration with `addDeclWithoutChecking`. Its record is kept with the image. It is a
   signal, not a proof: a text search cannot rule out a metaprogram that reaches the same effect
   another way. It costs nothing per run. It is decided here and built in a later change; until
   then nothing in QED checks the sources for these.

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
  a package's Lean arguments, skips it, and a metaprogram that adds a declaration with
  `addDeclWithoutChecking` never sends it to the kernel. A replay would catch such a declaration;
  QED now takes the build's word for it. The one-time scan of decision 9 looks for both, as a
  signal; until it is built, nothing in QED does.
- **The library's sources are upstream's.** Their content is whatever the pinned commits hold.
  That was true before; the replay only checked that QED's kernels accept what was built from them.

These hold for library constants only. Everything a run declares itself is checked as before.

## What happens to the replay machinery

It is removed, as decision 6 says. ADR 0048's decisions 2 (the checks of a root, which the
verifier's runner still makes), 3 (the binding of a set), 5 (the listing rule for a run that names
a set) and the status of decision 10 stay. Decisions 6, 7 and 9 are gone with the settings, the
hold and the room. Decisions 1, 4 and 8 describe how the worker ran roots, and no worker runs one
now. The tables, records and the sealed set stay; nothing is deleted.

## ADR 0055: the name table and the reuse key

ADR 0055, decision 5, step 4, builds the library name table "once per image, under the key of the
image's sealed replay". A `given` image has no replay QED still runs. For a `given` image the table
is keyed by the image's digest alone, the one `library_basis::GIVEN` names, as ADR 0056 and ADR
0057 key it. It stays content-addressed, and the attestation names its SHA-256 as before. For a
`replayed` image it stays under the sealed replay's key, where one exists.

ADR 0055, decision 7, keys a reused result by "the sealed replay record the run names". For a
`given` image the key holds `environment.library` instead, so that no verdict recorded before this
decision answers a request after it, and none recorded under a basis answers under another.

## AGENTS.md principle 1

stubbi/qed#327 merged principle 1 for ADR 0056 and this decision, in its own wording; AGENTS.md
as merged is the text. Its last sentence is this decision's: "Library constants rest on QED's own
build of the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do
not check them again (ADR 0058)." This pull request does not edit AGENTS.md. `docs/verification.md`
says the same of a `given` image, in "What a run may bring", and keeps the replay rule for
`replayed` ones.

## Runs recorded before this change

**Is the listing decided again at read time?** A theorem's listing is not. `db::record` judges each
declaration once, when the run is recorded, and writes `declarations.status` and `theorems.status`;
pages, search, sitemaps, feeds and the API read those columns. Four places judge a run again from
its sealed attestation, all through `listing::counted_kernels`:

- `read::theorems::run_record`: the status a run gave a declaration, for a theorem's run history;
- `publication::decide`: whether a batch item's private pass is published, when the worker checks
  its source. Waiting items were read again when a replay set was sealed (`requeue_waiting`); that
  went with the replay (decision 6);
- `db::native::released_theorems`: when an owner releases a native revision;
- `module::status`: a module record's `kernels_accepted` or `unchecked`.

Each reads the attestation alone. An attestation recorded before this change has no
`environment.library`, so all four still find that its run counts no kernel unless it names the
sealed set. Nothing that such a run left unlisted lists, at record time or at a read.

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

- The 9,985 held jobs: the replay let them go when it sealed its set at 19:38:53Z, before this
  change. A job that runs before this change is deployed names the set and lists on it; one that
  runs after records `environment.library` and lists on that. A job still held when a worker of
  this change starts is let go then (decision 6).
- A public candidate whose latest QED run in the environment passed and names no basis runs once
  more through the sweep of decision 8.
- A batch item recorded before this change, whose private run named neither a basis nor the
  sealed set, waits with `library_replay_required`. QED cannot run it again: a batch item is its
  client's, and QED queues nothing for it by itself, so no finished item turns back to `queued`
  (ADR 0045). The detail of `library_replay_required` now says that QED takes the library as given
  and that the client should submit the item again in a new batch and publish the new item. The
  Left to Solve observer would need to read its batches (`GET /api/v1/verification-batches/{id}`),
  take each item `waiting` with that reason, submit it again in a new batch, and publish the new
  item once it passes. Each costs one more private run ("Each costs one more private run when the
  observer submits it again", ADR 0045). An item that ran after the seal named the set and needs
  nothing. QED does not contact the observer. A cache of identical inputs (stubbi/qed#325, open)
  must not answer a resubmission from the old run, so that cache's key needs the run's library
  basis.

## Consequences

- No verify job waits for a library replay, and a change to a counted kernel, `qed-modcheck`, a
  descriptor or the profile name no longer starts one.
- Runs in `v4.33.1-fc-9097e2f9` list when their own modules pass every counted kernel, from the
  first run after the worker with this change starts.
- A library image QED builds later lists only once a change names it in `GIVEN`, after its
  one-time scan (decision 9).
- ADR 0021's decision 4 stays: a library environment gets no environment sweep. The sweep of
  decision 8 is not one: it runs once per image, and only public candidates recorded without a
  basis.
- ADR 0052's `relist` is not built: no `relist` job, `rechecking` status or defect table exists
  yet. ADR 0052, decision 5, already has the record kind for a defect in a library image
  (`component: environment image`), and the selector for the runs it touches is the sealed
  `environment.library.image` of their attestations. Until `relist` exists, a library defect is
  handled with a new image: QED builds the library again from fixed sources and a change puts the
  new digest in `GIVEN` in place of the old one. New runs then list on the new image. Listings
  already made on the old image stay listed until `relist` takes them back, since a run with no
  basis does not move a listed theorem (`db::record`) and no person and no hand-written query sets
  a status (ADR 0052, decision 6). The sweep of decision 8 runs again for the new digest and
  queues each public run that passed on the old image. The owner chose to ship this before
  `relist` ("Ship now, build it next"); `relist` for an `environment image` record comes in the
  next change.
- Removing an image from `GIVEN` without a replacement works the same way: new runs count no
  kernel, and listings already made stay until `relist` exists.
- Alert rules on the removed gauges (decision 6) had to go from stubbi/cloud before this release
  runs. `QedLibraryReplayMissing` fired while `qed_library_replay_expected` was 1 and no
  `qed_library_replay_set` series existed, so without the set gauge it would have fired 15 minutes
  after a worker of this release started. stubbi/cloud#499, merged on 19 Dec 2026 before the pin
  of this release, removed it, the other replay alerts, the rules `qed_library_replay_expected` and
  `qed_library_replay_pending`, and the three retired settings; no rule there reads a
  `qed_library_replay_` series now. That order is safe for the worker running before this release:
  it names the sealed set in a run from its own record of the library images it mounts
  (`library_identities`), not from `QED_LIBRARY_REPLAY`, so without the setting its runs still
  name the set, and its replay, already sealed, has nothing left to run.

## For the owner

Answered by the owner on 19 Dec 2026.

1. **Shipping before the take-back.** Reviewers found that QED cannot yet take back listings on a
   library image found to be wrong, since ADR 0052's `relist` is not built. Answer: "Ship now,
   build it next". This change ships once its review is clean; `relist` for an `environment image`
   record comes in the next change, and until then a library defect is handled with a new image
   (Consequences).
2. **What the guarantee loses.** The four points of "What the guarantee loses" are accepted, with
   `addDeclWithoutChecking` named beside `debug.skipKernelTC`, and the one-time scan of the pinned
   sources is added (decision 9). Answer: "Accept, add the scan". The scan is built in a later
   change.
3. **The replay machinery.** Answer: "Remove it". Decision 6 removes the loop, the runtime, the hold
   and the room reservation and keeps the tables and records for history.
4. **Results recorded before this change.** Answer: "Re-run them". Public candidates run once more
   through the sweep of decision 8; batch items are their client's to submit again ("Runs recorded
   before this change").
5. **Principle 1.** stubbi/qed#327 merged principle 1 for this decision and ADR 0056; AGENTS.md as
   merged is the wording.
