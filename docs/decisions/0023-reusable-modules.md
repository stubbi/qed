# 0023: Module records, made once and reused by later runs

Status: proposed, 7 Dec 2026. Builds on ADR 0005 (the modules QED builds), ADR 0017
(verification batches) and ADR 0021 (library environments replay the run's modules).

## Context

A pair's challenge is one or more statement modules. `run_pair` builds them one step each, in
order, each against the ones sealed before it (`crates/qed-verify/src/pipeline.rs`, "2. Build the
challenge"). Every run builds them again, even when an earlier run built the same file in the same
environment.

Measured on 7 Dec 2026 in production, on a batch of 92 pull requests in environment
`v4.33.1-fc-9097e2f9`. Each request is a pair: challenge statement modules and one solution file.

- The batch built 366 challenge modules, of only 208 distinct modules.
- A `build:challenge:<M>` step took a median of 102 s.
- A pair had 1 to 7 challenge modules.

Attestations already hold each input file's SHA-256 (`fetch:inputs` outputs
`input:<module>:sha256`) and each sealed challenge module's SHA-256 (`build:challenge:<M>` outputs
`olean_sha256`). The blob store is content-addressed, and it holds logs and exports. It held no
compiled modules.

Verifiers are stateless pods. They start from the same checkpoint every time: the pinned
environment image. They may need modules QED has already compiled and checked, and they should
find them as an external user would, through the registry, and keep nothing themselves.

## Decision

### 1. A module record and its key

A module record is a compiled challenge module that a QED run built in its sandbox, in a run whose
counted kernels all accepted it. It is no theorem: the module may declare axioms or contain
`sorry`, and nothing in the record is called verified, since on QED that word means the listing
rule passed, the axiom check included. The table holding records is `module_records`.

Its key is the SHA-256 of the RFC 8785 canonical JSON of:

- `schema`: `qed.module-key/v1`;
- `environment`: the environment id, which names the toolchain and the libraries' revisions;
- `environment_image`: the environment's library image by digest (`images.environment` in the
  attestation), or `""` when it has none. It holds the libraries' compiled modules, which an import
  reads, and a library image rebuilt at the same revisions keeps the environment id;
- `lean_sha256`: the SHA-256 of the `lean` binary, as the attestation's tool `lean` names it;
- `module`: the Lean module name;
- `source_sha256`: the SHA-256 of the module's source file;
- `imports`: the compiled SHA-256 of every challenge module the run sealed before it, in build
  order. For challenge module k that is modules 0 to k-1, whether module k imports them or not,
  since the build can read all of them.

Of the run, the key names everything the build can read. Each challenge source is staged in a
directory of its own (`in/challenge/c<k>`), and module k's build mounts that directory and the
sealed modules, and no other challenge source. Of the environment, it names the environment id, the
library image and the `lean` binary. The toolchain's own compiled modules (`Init`, `Std`, `Lean`)
come from the checksum-pinned release that binary belongs to, and the key does not hash them
separately. A build that could read a later challenge file,
through `include_str` or `IO.FS.readFile` in an `elab`, could compile to bytes that depend on a
file the key does not name, and a run's verdict would then depend on what earlier runs recorded
(test `a_build_reads_no_other_challenge_file_so_reuse_cannot_change_a_verdict`). A statement file
can no longer read the other challenge files of its pair.

`schema` is there so that a change to how a build step compiles a module (its command, its search
path) makes new keys, and no record of the old build is found. `imports` names compiled SHA-256s
and not keys: a module is reused only with the very bytes it was compiled against. A rebuilt
earlier module whose bytes differ makes every later key miss, which costs a build and never gives
a wrong answer.

Every input is in the attestation, so anyone can recompute every key of a run from it
(`qed_core::module::challenge_modules`). Each build step also records its key as `module_key`.

### 2. What a record stores

The table `module_records` (migration 0403) holds, for each record:

- the key and its inputs;
- the compiled module's SHA-256 and size. The bytes are in the blob store under that SHA-256.
  The build seals only `out.olean`. A build that wrote any other file (`out.olean.server`,
  `out.olean.private`) records `unsealed_parts`, and its module is never recorded, so a record
  always covers every file Lean wrote;
- the verification, its attestation SHA-256 and the build step that compiled the module;
- `status`: what the kernels did, and nothing more. `kernels_accepted` when the kernels that
  accepted the run's modules meet the listing rule's kernel count (the toolchain's own checker and
  one of another family, with no library taken as given), else `unchecked`
  (ADR 0021);
- the visibility. A public verification gives a public record. A private one, a verification
  batch's (ADR 0017), gives a record that only the identity that requested it sees: the owner of
  its candidate.

One unique index on `(key, owner_id) nulls not distinct` keeps one public record per key and one
private record per key and owner. The first record stays: later inserts do nothing. The worker's
database role may insert records and may not change or remove them, like the verdicts they come
from (`db::roles`).

### 3. When a module is recorded

After a run's verification is recorded and its job is done, the worker stores and records each
challenge module that `qed_core::module::recordable` allows, one at a time, each in a transaction
of its own:

- the run is QED's own (`runner: qed`) and its seal holds;
- every counted kernel step is `ok` and read the run's compiled modules (`input` `module` or
  `fresh`), and `check:modules` passed. An export kernel checks only what the solution's export
  reaches, never a whole module, so a run whose counted kernels read exports records nothing;
- the run built the module itself, as a Kubernetes Job (step `sandbox` `job:…`): a reused module is
  not recorded again. The Kubernetes executor mounts a step's own paths and nothing else of the
  run. A local sandbox (`bwrap`, which binds `/` read-only, or `none`) shows a build the other
  challenge sources, so nothing built there is recorded. Nor is a module built in a batch pod of a
  pair group (ADR 0046, step `sandbox` `batch:…`): there another member runs before the module is
  copied back, and a member that got out of its own sandbox could change it, so a module of one
  account's group could reach every account's runs of its source;
- its sealed file, read again from the run's directory, hashes to the step's `olean_sha256`, is at
  most 64 MiB, and is stored in the blob store.

The run's overall result does not matter: a pair can fail on its solution after its kernels
accepted the statement modules. The record says the run's result beside it.

Storing and recording come after the verdict, so the module cache can neither delay it nor cost
the job its lease: an upload slower than the lease would otherwise let housekeeping release the
job and abandon a completed run (test `a_slow_module_cache_never_costs_a_completed_run_its_verdict`
in `qed-worker`). Each module is recorded once its own upload is done. The whole phase has
`QED_MODULE_CACHE_SECS` (120 s): the modules recorded by then stay, and the rest are left out
(test `the_module_cache_budget_keeps_what_it_recorded_and_leaves_out_the_rest`). The remaining
budget bounds uploads, database acquisition and the whole transaction, including transport
waits (tests `the_module_cache_budget_bounds_database_recording` and
`a_timed_out_cache_transaction_closes_its_connection`). PostgreSQL also bounds the insert and
commit with transaction-local statement timeouts. An interrupted or failed transaction closes its
connection instead of returning it to the pool. The worker counts only confirmed commits; a
failed or timed-out rebuild comparison does not change that count. A worker that stops between the verdict and a record leaves the verdict without that
record, which costs a later run a build and nothing else. The run's directory stays until the
phase ends and is removed on every path.

A module built again under a key that already has a record is compared with it. Other bytes mean a
build that is not reproducible or a record that is wrong; the worker logs it and counts it in
`qed_module_rebuilds_total{bytes="different"}`. The first record stays either way.

### 4. One lookup for everyone

`qed_core::db::modules::find` answers every lookup: a key, or the inputs (with or without
`lean_sha256` and `environment_image`). It returns a public record first, else the viewer's own
private one.

- REST: `GET /api/v1/modules/{key}`, `POST /api/v1/modules/find` and
  `GET /api/v1/modules/{key}/compiled`. A record gives its status, the date of the run behind it,
  the verification, the attestation and the build step, and the URL of the compiled file. A
  verification client's credential (`Bearer qedv_…`) is the viewer for its own private modules.
  A record's compiled URL includes its exact verification ID, so it still downloads the same
  bytes when another run records the same key. A private record links to its exact finished
  verification, even when the item's job retries.
  Any other request reads public modules.
- MCP: `find_module` and `get_module`, the same answers.
- The worker: `qed_worker::modules::DbModules` implements the pipeline's `ModuleRegistry` port
  with the same function, as the run's requester: the owner of a private candidate, or nobody for
  a public one. A public run therefore never uses a private record, and its attestation never
  names one.

### 5. How a run reuses a module

Before each challenge module's build, `run_pair` asks the port on its `Context` for the module's
key (`crates/qed-verify/src/reuse.rs`). The default is no port: local runs, witnesses and the
existing tests build every module as before. The worker gives no port to a run of inputs QED
already gave a verdict, pass or fail: the daily sample, an environment sweep, another attempt after
a fault. Such a run re-checks QED's own build, so it builds every module from source and reuses
none, not even its own earlier run's (test
`a_run_that_rechecks_a_verdict_builds_every_module_from_source`). On a record, the run checks it
before it uses it:

1. The record's attestation holds its seal, and `recordable` on it, recomputed by this run, holds
   this key with the record's compiled SHA-256. So the earlier run compiled this very module from
   this very source against these very imports, and its counted kernels accepted it.
2. The compiled bytes, read from the blob store within 60 s, have the record's size and hash to
   its SHA-256 once sealed where the build would have sealed them.

A record that fails a check is refused: the step builds the module and records why in
`reuse_refused`, one of a fixed set of reasons. The attestation never carries the worker's paths or
the store's errors; those go to the worker's log. A record that passes makes the step a trusted
step named `build:challenge:<M>` with the command `qed-verify reuse <key>`. It runs no pod and no
process, and records `olean_sha256`, `module_key`, `reused_from` (the earlier attestation's
SHA-256) and `reused_verification`.

### 6. Reuse never weakens a verdict

Reuse changes no later step or its verdict rule. If reached, `export:challenge` exports the
module, `check:modules` checks its name and constant tables, and the counted kernels replay it
with the solution. A run that stops earlier records which steps were skipped. The statement QED
lists is from this run's own export. The run page, the verification's
API answer and the theorem page and record say "reused from" the earlier attestation, with a link.

## Threat model

**A poisoned or wrong record.** Only the worker writes records, from its own runs, after the
verification they come from is recorded, and nobody but the database owner changes them.
A reusing run checks the record against the earlier sealed attestation and the bytes against
their SHA-256 (tests `a_record_its_attestation_does_not_back_is_refused` and
`a_record_whose_module_is_missing_is_refused`).

**What the kernels and the statement hash catch.** Say a record names a wrong compiled module and
passes the checks above, because a database writer forged a matching attestation (a seal is a digest
anyone can recompute, with no signature). The kernels replay that module, so every declaration in it
is well typed on its imports. The statement QED lists, and its `statement_sha256`, come from this
run's export of that same module, and the solution must prove exactly that statement. So the run
cannot pass for a statement the module does not hold: a solution of the source's statement is
rejected as a statement mismatch, and a solution of the module's statement passes as a proof of the
module's statement (test `a_wrong_module_cannot_pass_for_a_statement_it_does_not_hold`).

What they do not catch is the link from the source file to the module: that the module is what
the file whose SHA-256 the run's inputs list compiles to. With a forged record, a theorem page
would show the module's statement beside a source file that states something else. That link
rests on QED's own build and on the record. Re-verification re-checks it: a run of inputs that
already have a verdict builds every module from source, so the daily sample of listed results
builds them again, and a forged or non-reproducible module shows as a rebuild to other bytes or
fails the run. It rests on the build without reuse too: a statement
file's code runs while Lean elaborates it, and QED shows what the compiled module holds. The run
does not check that the earlier attestation is in the signed log. That check would detect a forged
record only once a forged attestation is missing from the log, and would not prevent one: the
worker's role can append log entries itself, so a writer with its credentials could log a forgery.

**Collisions.** A key is a SHA-256 over canonical JSON, which writes distinct inputs as distinct
bytes, and a compiled module is addressed by its own SHA-256. Two inputs share a key only through
a SHA-256 collision.

**A private module leaking to another identity.** A lookup sees public records and the viewer's
own. A private module of another client answers `404` with the same message as a key nobody
recorded, over REST, MCP and the download (test `private_modules_are_seen_only_by_their_client`).
A public run looks up as nobody. A private record needs an owner, or it is not written.

**Cache stampedes.** Nothing waits for a build another run has under way. Two runs that need the
same module at once both build it, and the first record stays. The cost is bounded by the number
of runs at once (`QED_CLASSES`), and a lookup reads at most one index range per owner.

**Size and abuse.** A record's compiled module is 1 byte to 64 MiB, its name at most 512 bytes and
its imports at most 64, each checked in the code and by the table. Key and input lookups read the
public range and, for a private client, its own range. Each is limited to one record before the
evidence is joined (tests `a_lookup_by_key_uses_its_index` and
`common_module_inputs_use_owner_specific_index_ranges`). The inputs indexes hold a generated
32-byte digest of the ordered imports. An exact array comparison remains (test
`input_plans_are_bounded_for_distinct_imports_of_one_owner`). Rebuild diagnostics seek at most
four distinct other compiled digests in indexed ranges, skipping identical owners (test
`other_builds_reads_only_differing_digest_ranges`). `POST /api/v1/modules/find` counts against the read limit,
as reads do. A download streams from the blob store, checked against the SHA-256 as it goes, with at
most two chunks held ahead of the client (test `a_download_streams_with_bounded_memory`). Each chunk
of an object in the bucket is a ranged read of at most 256 KiB, made when the client asks for it, so
no storage request waits on a slow client. A download is never compressed and `HEAD` reads nothing.
A web process sends at most 16 at once, and a download that goes 60 seconds without its client
taking a chunk, or runs for 15 minutes, gives up its place at once and ends with an error when next
read (test `downloads_are_bounded_and_a_stalled_one_frees_its_slot`). A pending storage read
ends at the earlier deadline too (test `a_pending_storage_read_obeys_the_deadline`). One client, an IPv4 address or
an IPv6 /64, has at most 2 open, stalled ones included, until their bodies are dropped (test
`one_client_cannot_fill_the_stalled_bound`). The site closes a connection whose client takes
nothing of a response for 60 seconds, as nginx's `send_timeout` does, which drops the body (tests
in `send_timeout.rs`). Stalled downloads whose connections stay open are bounded too: at 32 of
them, new downloads wait. A client that takes a few bytes every minute keeps its connection, and
holds at most its 2. One byte range per request resumes a download, so a slow client is not cut off
at 15 minutes for good; a range goes out unchecked and its client checks the whole. A reusing run
reads the module the same way, a chunk at a time. No request writes a record: a record
is what QED's own sandboxed build made from a source someone submitted, so a submitter can only
reach the key of the same source. A statement file whose code makes its build differ from run to run
is compiled once, and later runs use that compiled module.

## Consequences

- On the measured batch, 158 of the 366 builds would have been reuses: about 4.5 hours of build
  steps at the median of 102 s. That is an upper bound. Pairs that need the same module at the same
  time both build it, and a module rebuilt with other bytes makes the modules after it miss.
- A reused step costs two queries (the record and the earlier attestation) and one blob read, and
  the next step's staging uploads the module to the run's volume.
- In `v4.33.1-fc-9097e2f9` every record is `unchecked`, as every theorem there is until QED replays
  the library (ADR 0021). Reuse does not depend on the status. If the reusing run reaches its
  kernel steps, those kernels replay the module.
- Environments whose counted kernels read exports (v4.36) record no modules. Giving the export
  kernels the challenge export would let them (follow-up).
- Projects and comparator configurations still build every module. Their modules come from
  `lake build`, one step for the whole project.
- Compiled modules stay in the blob store, as exports do. Nothing removes them.

## Follow-ups

- Check, before reuse, that the earlier attestation's log entry is covered by a signed head. This
  detects a forgery that was not logged; it does not stop a writer with the worker's credentials.
- Let export kernels check the challenge export, so that v4.36 environments record modules.
- Measure the saving on the next batch: `qed_module_reuse_total{outcome}` counts each module once
  as reused, built, refused or error (a failed lookup), and `qed_modules_recorded_total{visibility}`
  counts records.
