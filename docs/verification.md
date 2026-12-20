# Verification

Status: 3 Dec 2026. This describes what `qed-verify` and `qed-worker` do on branch `integration`,
what was measured on this machine, and what is not built yet. The decision records are
[decisions/0003-verification.md](decisions/0003-verification.md) and
[decisions/0005-modules-qed-built.md](decisions/0005-modules-qed-built.md). Operations are in
[operations.md](operations.md).

## The trust boundary

Everything a submission brings is untrusted: its Lean files, its lakefile, its macros, its
`initialize` blocks, and everything it prints. A submission may bring no compiled module at all: a
repository or a fetched package that holds one is refused before the build
([What a run may bring](#what-a-run-may-bring)). Building a Lean file runs its code, and that code
can write files, so the build runs in a sandbox and every module it leaves is checked like the
project's own.

The trusted side reads exactly three things:

1. the NDJSON export of the compiled environment, and the describe lines the same export step
   writes, parsed by `qed-verify` with bounded sizes;
2. the exit code (or signal) of each kernel, of `qed-modcheck` and of `lake comparator`; for a
   member of a pair group, its entry in the batch supervisor's report
   ([Pair groups](#pair-groups));
3. hashes it computes itself over files it sealed.

A pair may also take a compiled challenge module from an earlier QED run instead of building it
([Reused modules](#reused-modules)). The trusted side then reads that run's sealed attestation from
the registry, checks it, and hashes the module it places. The module is untrusted input as a built
one is: the export, the module check and the kernels read it again.

It never reads a verdict or a summary that untrusted code produced. The describe lines decide which
of the export's theorems a project run lists, and the module, position, docstring, and binder names
and kinds shown with each; kinds, hashes, axioms, statement text and verdicts come from the export
and the kernels ([Listing](#listing)). It also reads directory listings of the run's tree, never
file contents, to refuse compiled files and to name the modules the kernels replay. The files it does
read from a checkout are bounded and choose what to check, never a verdict: `lean-toolchain`,
`lake-manifest.json` and comparator configurations ([Comparator configurations in a
project](#comparator-configurations-in-a-project)). Logs are stored and shown, and three steps read their own log for
something that can never make a pass: `compare:comparator` reads the comparator's last `error:`
line to tell a fault from a rejection, the build steps make a failure a fault when it wrote to a
read-only file system or when Lake logged a `lean` that ended with exit status 128 or more ("Lean
exited with code 139"), reading the first and the last 256 KiB of the log, and `fetch:source` reads the commit it checked out, which must equal the one
asked for, and the list of its ancestors, which only orders a project's runs
([Re-verification](#re-verification)). A library replay root's `check:modules` and kernel steps
read the first 256 KiB of their log on exit 1 to tell a rejection from a fault. They check the
modules of the library image stubbi/cloud pins, not a submission's, and a pass still needs exit 0
([Library replay](#library-replay), ADR 0048). The attack `n03_log_injection` prints a passing
run's log while it compiles; it still fails.

Publishing a verified batch item reads a public repository as well ([Publication
sources](#publication-sources), ADR 0045). That step runs git and nothing from the repository.
The trusted side hashes every git object it reads, so it believes a commit's trees only once they
hash to the commit, and a file's bytes only once they hash to the blob id the trees give its path.
It takes one fact from git without a hash: whether the commit is on a branch or tag of the
repository. Neither that nor anything else of the step decides a verdict. A published item's
verdict is its private run's, whose sealed attestation the public verification carries.

### Exports a client compiled

A check of a submitted export (ADR 0056) moves the build to the client: the client compiles its
module and runs `qed-export --delta`, and QED compiles nothing. The trust boundary moves with it.
The export is untrusted bytes in every case, as an export from a sandboxed build step is; the
exporter on the client is untrusted, as the client is. Nothing the client says decides a verdict:
not its export's header, not the types its `extern` lines give, not its source.

What the site does with an upload (`PUT /api/v1/exports/{sha256}`, `crates/qed-web/src/checks.rs`):

- it reads the body as it arrives, through `qed_source::check::Scanner`, and holds at most one line
  (1 MiB, at most 65,536 JSON values, counted before the line is parsed) and four bytes per
  expression; it stops at the first limit of decision 1 the bytes pass (16 MiB, 1 MiB a line,
  20,000 new declarations, 256 imports, expressions nested deeper than 16,384 levels, JSON nested
  deeper than 32 levels), before it reads further;
- an account streams as many uploads at once as its `export_uploads_at_once` (1 by default), two
  at most stream in one site process (`QED_EXPORT_UPLOADS`), the MCP tool's inline export
  included, an account never all of them, and an upload waits up to 5 s for both; an upload takes
  at most 120 s and sends at least 256 KiB in every 5 s, and every upload that records no export
  is charged against the account's bytes a day, so holding a slot is never free: one QED stops
  reading for its time or pace, or that breaks off, its declared length (16 MiB without one), one
  it reads and refuses the bytes it read; an account uploads at most its bytes a day, each check's
  source counted the first time the account sends it, and passes them by at most what its uploads
  in flight hold, since nothing is reserved;
- it refuses a body that starts like a compiled module (`olean`), and a request with any field it
  does not know, so no compiled file reaches QED by this path;
- it hashes the bytes it read and keeps them only when they hash to the SHA-256 the address names,
  in the blob store under that hash;
- it parses each line as JSON only to count and bound it. It resolves no name and trusts no type.

A check (`POST /api/v1/checks`, a batch item of `kind: "export"`, the MCP tool `check_export`)
names an export its own account uploaded, and every limit of decision 1 is applied before any work:
the export with the registry closure of its imports, summed from the sizes each registry module
recorded (`db::registry_entries::closure`). Its namespace must be its account's: the first part is
the account's name, and no other account holds the namespace in the registry
(`namespace_not_owned`), so a check cannot bind names where another account's do. Its `module` is
the one the export's header names (`module_mismatch`), as the record and the reuse key name it. A
pair's target entry is read in the scope the check is made in, as its imports are: a statement
entry the account may see (`target_unknown`, `target_not_statement`). The source is for display.
No verification step reads or compiles it. One database transaction records the check, its job
if started, its source receipt (`check_sources`, once per account by SHA-256), and the check id
on its `Idempotency-Key` or batch item. A new receipt commits only after the blob store confirms
the source's SHA-256. The site writes without probing other accounts' objects. It allows up to
four creation transactions per process. Each counts new bytes under the account lock before
writing. The source write and each database lock wait have a 2 s limit. A database statement
has 5 s. A storage error rolls back that item and releases the claim for a retry. A process
that lost the claim on that key or item rolls the transaction back. A retry after a crash can
therefore recover the committed check or make it once. A stopping site process waits 10 s for
its tasks and starts no further batch item. The hourly retention sweep marks an unsettled batch
item older than seven days `batch_item_expired` unless a process still holds the claim. This
releases its place in the client's quota even if checks have since been disabled. It never
changes an existing check or verdict.

The blob store deletes nothing. A sealed check names its source and its page shows it.
An unused export stays after its row is swept. A write that reaches storage before a failed
commit can also leave unreferenced bytes. A retry writes them to the same content address.
Removing objects nothing names is a follow-up. The worker then reads the stored export again with QED's reader, resolves every
name against the library's name table and the registry, and has the counted kernels check the
declarations (`docs/export-format.md`; ADR 0056, decisions 2, 4 and 5). Pages show the source as
submitted and say that QED checked the export, never that it compiled the source.

An ended check answers what it registered (`db::checks::get`): the registry module its run made,
found through the run's `made` row of `registry_checks`, or null, and that module's entries in
order, each with its `entry_sha256` and names, read from `registry_module_entries`,
`registry_entries` and `registry_constants`. Only the account's own modules and public ones are
read. A list of checks and a batch's status show at most 256 entries a check, so an answer stays
small; the check's own answer shows them all.

Everything here is off unless `QED_EXPORT_CHECKS` names the environment; while it names none, every
request of this kind answers `export_checks_off` and nothing is recorded.

Every verdict comes from a `qed-verify` run that QED operates. PISA is not a verdict source (see
[PISA](#pisa)).

## Two pipelines

A run is a list of ordered steps, like a CI job. Each step records its name, command line (no
secrets), image digest, sandbox, start and end, wall time, CPU time, peak memory, exit code or
signal, verdict, whether it counts toward the result, a reason, and its full log.

A step starts once the steps it reads from have finished, and steps that do not read each other's
outputs may run at once, as many as the executor has places for (ADR 0024): one by default, and
`QED_RUN_STEPS` in Kubernetes. Each step keeps its number below whenever it ran. A step is skipped
when a step it reads from rejected or faulted, and only then: the kernels are independent checks,
so none is skipped for another's verdict.

### A pair: a challenge and a solution

A challenge is a statement file (`theorem main : … := sorry`). A solution is a Lean file that imports
the challenge's module and declares the expected theorem.

| # | Step | What it does | Network |
| --- | --- | --- | --- |
| 0 | `fetch:inputs` | Writes the challenge and solution files into the run's work directory | none |
| 1 | `build:challenge:<module>` | `lean -o` for each challenge module in import order, or the module an earlier run built from the same inputs ([Reused modules](#reused-modules)) | none |
| 2 | `export:challenge` | `qed-export` writes the challenge's environment as NDJSON, and the describe lines of its declarations. Runs beside 3 | none |
| 3 | `build:solution` | Compiles the solution; refuses a `module` header; seals the `.olean` | none |
| 3b | `check:modules` | Where counted kernels read modules: `qed-modcheck` refuses a module whose names and constants disagree ([below](#the-names-and-constants-of-a-module)). After 3, beside 4 | none |
| 4 | `export:solution` | Exports the solution's environment and describes its declarations. After 3 | none |
| 5 | `analyze` | Trusted: parses both exports, checks the core, checks the statement, the axioms and the names. After 2 and 4 | n/a |
| 6.. | `kernel:<name>` | One step per kernel of the environment's profile, all at once: a module or fresh kernel after 3b, an export kernel after 5 | none |
| n-1 | `compare:comparator` | `lake comparator` on the two exports, where the profile has it. After 5, beside the export kernels | none |
| n | `seal` | Writes the attestation | n/a |

### Reused modules

Each challenge source is staged in a directory of its own, `in/challenge/c<k>`, and module k's
build mounts that directory and the modules sealed before it, and no other challenge source. So,
as a Kubernetes Job, a build reads nothing of the run that its key does not name, and a statement
file cannot read the other challenge files of its pair (`include_str`, `IO.FS.readFile`). The
local `bwrap` sandbox binds `/` read-only, so there a build can read them; modules built locally
are never recorded.

Before each challenge module's build, the run computes the module's key: the SHA-256 of the
canonical JSON of `qed.module-key/v1`, the environment id, its library image, the `lean` binary's
SHA-256, the module name, the source file's SHA-256 and the compiled SHA-256 of every challenge module sealed before it
(ADR 0023). The build step records it as `module_key`. With a registry on its `Context` (the
worker's; local runs have none), the run asks for a record of that key, as the run's requester
sees records: a public run sees public records, a private run also its requester's own. A run of
inputs that already have a verdict gets no registry ([Re-verification](#re-verification)).

The run uses a record only when the earlier run's sealed attestation holds its seal and, recomputed
by this run, shows that run compiling this key to the record's SHA-256 with every counted kernel
accepting its modules, and when the bytes from the blob store hash to that SHA-256 once placed
where the build would have sealed them. The step is then a trusted step,
`qed-verify reuse <key>`, with `reused_from` and `reused_verification`, and no pod runs. A record
that fails a check is refused, the module is built, and the step says why in `reuse_refused`, in
one of a fixed set of reasons that name no path of the worker and no error of its store.

Reuse changes no later step or its verdict rule. If reached, `export:challenge` exports the
module, `check:modules` checks it, and the counted kernels replay it. A step whose inputs did
not pass is skipped; independent branches continue. The statement QED lists comes from this run's
own export. A wrong module therefore cannot make a pass for a statement it does not hold. What the kernels do not
check is that the module is what the source file compiles to; ADR 0023 says what that link rests
on.

After a run's verification is recorded and its job is done, the worker records each challenge
module the run built itself as a Kubernetes Job, in a transaction of its own, when every counted
kernel step is `ok` and read the run's modules, `check:modules` passed, and the build wrote
nothing besides `out.olean`. The pair can fail while its independent module checks pass. The
worker stores the sealed file in the blob store first; the file must hash
to what the run sealed. The phase has 120 s and never delays the verdict. A run whose counted
kernels read exports records nothing.

### A project at a commit

| # | Step | What it does | Network |
| --- | --- | --- | --- |
| 0 | `fetch:source` | `git clone` and checkout of the commit, in the sandbox; a checkout with a compiled file faults; a project directory that is missing or reached through a link faults | git host only |
| 0b | `fetch:dependencies` | Packages at the manifest's revisions: linked from the environment, or cloned by Lake as source | git hosts |
| 1 | `build:project` | `lake build` | none |
| 1b | `build:compared` | `lake build +<module>` for the modules the comparator configurations name, when there are any | none |
| 1c | `check:modules` | Where counted kernels read modules: `qed-modcheck` refuses a module whose names and constants disagree | none |
| 2 | `export:project` | Exports every module the build produced, the project's and its fetched packages', except challenge modules, and writes a describe line for each of their declarations | none |
| 3 | `analyze` | Core check, the list of declarations, axioms per declaration | n/a |
| 3b | `export:challenge:<config>`, `export:solution:<config>` | Export each comparator module with its declaration ownership table | none |
| 4.. | `kernel:<name>` | One step per kernel, including the disjoint challenge inputs, all at once | none |
| 5.. | `analyze:<config>`, `compare:comparator:<config>` | Per comparator configuration (below) | none |
| n | `seal` | Writes the attestation | n/a |

**A project in a directory.** A candidate may name the Lake project's directory inside its
repository (`path`, ADR 0009). The whole repository is fetched and scanned for compiled files; then
`lean-toolchain` and `lake-manifest.json` are read from the directory, and the dependency fetch,
the build and the export run there, with only that directory writable. The trusted side checks the
directory against the checkout's listing: every part must be a real directory, never a link. The
directory is in the attestation's subject (`subject.path`).

**Dependencies.** When `lake-manifest.json` pins packages, a `fetch:dependencies` step runs after
`fetch:source`, in the sandbox, with network (the git hosts only, by NetworkPolicy in production). A
package the environment has at the same revision is linked from the environment, read-only. Lake
clones the rest at the manifest's revisions (`lake env true`), and the build step builds them from
source, without network. No build cache is fetched: Mathlib at a revision no environment has is
built from source within the step's time limit, or the run faults at that limit. A package the
environment provides at another revision is refused before anything is fetched: its modules would
sit under the environment's roots. The trusted side reads the manifest only to decide which
environment packages to link, with a 1 MiB cap and without following links. A linked package is
read from the environment's own directory, never through the run's tree.

### Comparator configurations in a project

A project may carry `comparator.json` files: a challenge module that states theorems with `sorry`,
a solution module that proves the same names, and the theorems to compare. The run compares the
configurations its spec names (`ProjectSpec.comparators`, paths inside the project's directory),
or `comparator.json` at the project's root when the spec names none. Without a configuration the
run is the same as before.

The trusted side reads each configuration from the checkout after `fetch:source`: every part of
its path a real directory, the file a regular file of at most 64 KiB, never through a link, and the
module names safe as paths (`qed_verify::comparator`). A run accepts at most 64 configurations
and 4,096 names in total. One that cannot be read faults the run. A
configuration only chooses which theorems are compared:

1. `build:compared` builds the named modules, which are often not among the lakefile's default
   targets. A module that does not compile rejects the run.
2. The challenge module is left out of the project's export, because it declares the same names as
   its solution. Where kernels read compiled modules, QED checks the challenge modules separately
   before replay. A module kernel receives every run module. A fresh kernel checks the solutions
   and their dependencies through `QedRoot`, then starts a new process for each challenge module
   and its import closure. A module cannot serve both roles.
3. `export:challenge:<config>` and `export:solution:<config>` export each module on its own, with
   the comparator's primitives (`--also`) and the exporter's declaration ownership table
   (`--describe-out`). Configurations that name the same module share its export and ownership
   table. Each export kernel replays the project export and every distinct comparator module
   export. Its step records their hashes and any restriction to standard axioms. Every counted
   kernel must accept all its inputs before QED compares the statements.
4. `analyze:<config>`, trusted and counted, runs the pair pipeline's same-name check on every named
   theorem. QED checks the ownership table from each side before looking up the theorem in the
   exports. The solution theorem must have the challenge's statement hash and universe parameters,
   agree with the listed theorem's module and statement hash, and rest only on the standard three axioms. A name that does not match rejects the run; a name
   the challenge does not declare is a fault.
5. `compare:comparator:<config>` runs `lake comparator` on the two exports where the environment's
   profile has it, counted as for pairs.

The attestation's `claim.comparisons` lists each configuration with its path, SHA-256, modules,
verdict and every named theorem with its own verdict, reason and statement hash. It is left out
when a run compared nothing, so earlier attestations keep their digests. A configuration that
permits more than the standard three axioms is still checked against the three.

### What a run may bring

The counted kernels of the module-replay profile read compiled modules, so the run may bring none
(ADR 0005). The trusted side reads the checkout's directory listing, without following links:

- After `fetch:source`: a compiled Lean file (`.olean`, `.olean.server` and every other `.olean.*`
  part, `.ilean`, `.ir`, `.ir.sig`), a Lake trace (`.trace`), a native library or object (`.so`,
  `.dylib`, `.dll`, `.a`, `.o`, `.bc`), or a `.lake` or `lake-packages` directory anywhere faults the
  run, with the path and what to remove. The repository's `.git` is not read.
- After `fetch:dependencies`, which runs every package's lakefile with write access to the checkout:
  the checkout again, and every package Lake cloned, by the same rules. The root's `.lake` may hold
  `packages` and Lake's lakefile cache `config`; a package's own `.lake` may hold `config` only. The
  lakefile cache configures the build, as the lakefile does, and is never on a module path. A
  package the environment links must still be the link to the environment's directory.

Each of these findings is a refusal ("Refusals" below), and so is a checkout with more than
2,000,000 entries: the scan decided from the tree alone (`libraries::Refused::Policy`), and the
step's output `refusal_policy` is `qed.input-policy/1`. Projects that pin ProofWidgets are refused
at `fetch:dependencies`: its repository holds `widget/package-lock.json.trace`, which has a Lake
trace's name. A directory the scan cannot read, and a linked package that the fetch step replaced,
are no decision of the policy (`Refused::Undecided`): those faults are retried as before.

**What the kernels load.** `LEAN_PATH` is the environment's library directories (including the
toolchain), the environment's packages the run links, then the run's own libraries: the project's
build and each fetched package's build. Lean takes a module root from the first directory that has
it, so a run cannot put its copy of an environment module in front of the environment's. A rebuilt
library image has one library directory, `lib/lean`, which holds every package's modules as hard links
and comes before the toolchain's. Old images with several directories keep the toolchain first
(ADR 0032). The worker refuses an environment in which a module root is in two of its directories,
the toolchain's included (`Environment::check_one_dir_per_root`), or a module root entry is a symbolic
link. The order of the environment's directories therefore does not change the file a name resolves
to. After the build the trusted side lists every module of the run's libraries and faults the run
when:

- a module's root is `Init`, `Std`, `Lean`, `Lake`, a declared root of the environment, or the name
  of a module file or directory at the top of one of the environment's libraries (the attacks
  `n13_shadows_environment_root` and `n15_root_written_during_build`); pairs get the same check for
  their challenge modules;
- two libraries of the run have modules under one root;
- a profile whose counted kernels replay modules finds a module in parts (`.olean.server`,
  `.olean.private`, `.ir`, `.ir.sig`): v4.33.1's import reads the first part of a module whose first
  part says it is no module-system file, while its `leanchecker` and lean4lean replay the last part
  they find (`n12_split_module_parts`, `n14_parts_written_during_build`). Lake's `X.olean.hash` is
  no part;
- a module's name has a part outside ASCII letters, digits, `_` and `'`, or the libraries hold a link
  or a special file, or a library is reached through a link (`n11_module_name_left_out`).

### The names and constants of a module

A compiled module holds a list of names and a list of constants. Lean's import binds the name
`constNames[i]` to `constants[i]` and keeps the first entry of a name. v4.33.1's `leanchecker` and
lean4lean replay each constant under the constant's own name and keep the last entry of a name. A
module whose lists disagree is checked as one table and imported as another: with two constants
swapped, `Fake.b := True` was checked while importers read `Fake.b ≡ ¬Fake.b`
(`n18_constants_swapped`); with a name given first to a theorem `Fake.bad : False := True.intro` and
then to an axiom, the kernels accepted the axiom while importers read the theorem
(`n19_name_twice`).

A module's parts must be read alike too. Lean v4.33.1's import reads `.olean.server` and
`.olean.private` only when the module's first part says it belongs to the module system, and then
needs both; the counted kernels replay the last part they find. Lean's import and lean4lean build
the module's environment from the last part's imports, `qed-leanchecker` from the first part's. So
`qed-modcheck` also refuses a module with one part whose header says it belongs to the module
system, a module in parts whose first part says it does not, and a module whose parts carry
different headers (`isModule` or imports; ADR 0048). Lean writes every part with one header. It
reads the first part alone before it reads the others together. Where module kernels count, a
run's module in parts faults before the check; where fresh kernels count, the check refuses
`n14_parts_written_during_build` before the kernels reject what the import loaded.

So where counted kernels read modules, the counted step `check:modules` runs `qed-modcheck` (built
with `qed-export` for each toolchain) on every run module after the build. It reads every part with
Lean's own reader and rejects the run when a module's two lists differ in length, disagree on a name
or hold a name twice; a module it cannot read faults the run. `qed-export` checks every module it
exports the same way, as a second line, in every profile. An environment whose counted kernels
read modules and that has no `qed-modcheck` faults every run (ADR 0005, decision 5).

What is left is replayed by every counted module kernel: the project's modules and every fetched
package's (`n10_dependency_adds_false`). Only the environment's own packages and the toolchain's
compiled modules (`Init`, `Std`, `Lean`, `Lake`) are taken as given. The packages were built from
source into the environment image, and what they rest on is the image's basis
([Library basis](#library-basis)). For an image QED takes as given (`given`, today
`v4.33.1-fc-9097e2f9`): Library constants rest on QED's own build of the pinned sources, which
Lean's kernel checked at build time; QED's counted kernels do not check them again (ADR 0058).
For every other image (`replayed`), a module-replay run is listed only when its attestation names
a sealed replay of its library image by its own counted kernels ([Library
replay](#library-replay), ADR 0021, ADR 0048). QED no longer replays library images (ADR 0058), so
no new run on a `replayed` image lists. The toolchain's modules come from the
checksum-pinned Lean release in the verifier image.

A module kernel replays a module into the environment of the module's imports, so a constant whose
name the imports have is a constant the replay cannot check on its own. Lean v4.33.1's replay does
not send such a theorem to the kernel when the imported one has the same type, universe parameters
and `all`, and Lean's import keeps the later module's copy, so a module could redeclare an imported
theorem with any proof and every importer would load it unchecked (stubbi/qed#176). lean4lean's
replay sends it, and its kernel refuses every name it has, including a theorem the module system
realizes again: the library image `v4.33.1-fc-9097e2f9` has eight equation and congruence lemmas
(`Quotient.lift.congr_simp` in six Mathlib modules among them) that a Mathlib module redeclares
from its imports, each the same in its value too. Both counted module kernels of v4.33.1 now take
the rule between the two (`QedModules.toReplay`): a theorem whose imported constant is a theorem
with the same name, universe parameters, type, value and `all` (compared as expressions, binder
names included) is left out of the replay, because its imported copy was checked where it was
declared; any other constant whose name the imports have fails the module with the kernel's
message `(kernel) constant has already been declared`. The fixtures `QedDupT` (another proof),
`QedDupS` (a proof where the import's is `sorry`), `QedDupA` (a theorem where the import has an
axiom, which Lean's import would keep over the axiom) and `QedDupI` (the same theorem) in
`deploy/lean/replay/same-verdicts.sh` hold the image build to it. A fresh kernel imports the run
with Lean's import and replays everything into an empty environment, so it checks the copy the
import keeps and needs no such rule.

An environment that is linked must be complete: Lake writes trace files next to compiled modules
when they are missing, and the environment is read-only. `lake build --no-build` must succeed in it
when its image is built. A build that tries to write there ends in a fault, never in a rejection.

Each repository's theorems are listed under its own project, found by the repository's host, owner
and path and named `owner.repo` on GitHub (ADR 0004). A library the operator declares with a name
(`name=Mathlib` in `QED_PROJECTS`) is listed under that registered project (`mathlib`), and so are
later commits and submissions of the library's repository.

### Library basis

In the module-replay profile a run re-checks its own declarations on top of the environment's
compiled modules. Each library image has a basis, which decides whether the run's counted kernels
count (`qed_core::library_basis`, `listing::library_without_basis`):

- `given`: `library_basis::GIVEN` names the environment and the image's digest. It names one,
  `v4.33.1-fc-9097e2f9` at
  `ghcr.io/stubbi/qed-env@sha256:ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef`,
  on the owner's decision of 19 Dec 2026 (ADR 0058). Library constants rest on QED's own build of
  the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do not
  check them again (ADR 0058). The run's attestation records it in `environment.library` (basis,
  image, decision, note), and `listing::library_given` counts the run's kernels only when that
  record names the image the run mounted and the table names both. What that build takes as given,
  and what the guarantee loses against a replay (one kernel for library constants instead of two,
  the compiled files themselves, a source that turns the kernel check off with
  `debug.skipKernelTC` or adds a declaration with `addDeclWithoutChecking`), is in ADR 0058. A
  recorded one-time scan of each image's pinned sources and package options for anything that
  turns the kernel check off is decided and comes in a later change; it is a signal, not a proof.
- `replayed`: every other image. The run's kernels count only when its attestation names a
  sealed replay of the image by the same kernels that QED holds ([Library
  replay](#library-replay)). QED no longer replays images, so no run recorded since ADR 0058
  names one.

Every library image QED builds from pinned sources is in the table: the only one is that of
`v4.33.1-fc-9097e2f9` (`deploy/environments/v4.33.1-fc-9097e2f9`, the one environment
`.github/workflows/library-images.yaml` builds). The core environments have no library image.

The table is code, so a change of what QED trusts is a reviewed change. A rebuilt image has
another digest and is `replayed` until a change names it. Pages and the API describe a run by
the `environment.library` its attestation sealed (`read::verifications::of_attestation`), naming
the image's digest: a run listed on an image a later change takes out of the table keeps
`basis` `given`, and its note says that QED took that image as given when it recorded the run,
no longer does, and that a new run on it counts no kernel. Read back, the run is judged from
that record too (`listing::counted_kernels_as_recorded`), so its declarations keep the status they
were recorded with and are never called unchecked. Its listing stays until ADR 0052's
`relist` exists (ADR 0058, "Consequences"). Runs recorded before ADR 0058 have no
`environment.library` and count no kernel without a set, at record time and at every read; they
list only through a new run (ADR 0058, "Runs recorded before this change"). Once for each image in
the table, a sweep (`library-given`, `qed_worker::sweep::library_given`) queues one new run of each
public candidate whose latest run in that environment passed but names no basis; when a change
swaps the digest the table names, that is every public run that passed there on the old image.
A private batch item is its client's: the client submits it again in a new batch and publishes the
new item.

### Library replay

The library replay checked a library image's modules once per image and kernel profile, root by
root (ADR 0048, stubbi/qed#158). QED no longer runs it (ADR 0058): the worker's replay loop, its
hold on verify jobs, the room it kept from the job loops and the settings `QED_LIBRARY_REPLAY`,
`QED_LIBRARY_REPLAY_MEMORY` and `QED_LIBRARY_REPLAY_RUNS` are gone. Its replay of
`v4.33.1-fc-9097e2f9` sealed a set on 19 Dec 2026 (`d421b2ae…`, 205 roots passed). Runs recorded
while the worker ran the replay keep naming that set, and the rules under "The set" still read
them. A run recorded since names no set: on a `given` image it counts its kernels on the library
taken as given ([Library basis](#library-basis)), and on a `replayed` image it counts none. A
worker that starts lets go every verify job that a worker of an earlier release held for a replay
(`db::library_replay::release_holds`). The tables (`library_replays`, `library_replay_sets`,
`library_replay_plans`, `library_replay_splits`, `library_replay_holds`) and the root records are
kept for history, and `GET /api/v1/status` shows them under `library_replays`. The verifier's
runner of one root (`pipeline::run_library_root`) and its attack tests stay, so the corpus keeps
its cases. What follows is how the replay ran, which is what its records say. Each root was a run
of its own in the cluster, with the step pods and the step limit of a run.

- **Roots.** The worker lists every `.olean` of the image's library directories from the mounted
  volume and names each module as Lean's `String.toName` reads it back, with `«»` around a part
  that is not a plain identifier (`FormalConjectures.ErdosProblems.«1»`). A link, a special file,
  a part without its `.olean` or a name part with another character ends the listing, and the
  image gets no replay. The modules are split, by their names' components, into roots of at most
  `N` modules (`qed_verify::library_replay::split`). The counted kernels take each name as a prefix
  (ADR 0022), so a root's targets are subtrees. A module with more than `N` modules under it is a
  root `=M` of its own, which checks that `M` declares nothing; the modules under it are split
  further. A root of several targets that runs out of memory or time with all an attempt may have
  is split into two halves (`library_replay::halves`): its targets in order, cut where the two
  sides hold the nearest to half of its modules, each named as a root is. The halves replace it in
  the plan (`library_replay_splits`), and are split in turn. A root of one target cannot be split,
  since no name replays part of a target's modules.
- **Checks.** `check:library-parts`, trusted: each module's `.olean` is a regular file and it has
  no other part or all four (`.olean.server`, `.olean.private`, `.ir`, `.ir.sig`); anything else
  is a fault. The production library is built with the module system, so all its modules have five
  parts, and the run's single-part rule does not apply to it. `check:modules`: `qed-modcheck
  --report` on every module of the root refuses names and constants or parts that disagree (n12,
  n18, n19) and reports each module's parts, header and the constants of its last part; the
  trusted side checks that the report names exactly the root's modules and agrees with the files,
  and that a `=M` module has no constant. Then every counted module kernel on the root's targets,
  one process per target (`per-module`) or one process for all (`shared`, ADR 0026). Each kernel
  step mounts the root's empty `scratch` directory read-only: a root's lean path is all the
  image's, and the Kubernetes executor runs a step in the run directory one of its paths names.
  The module check and each kernel step ask for the memory of the root's attempt
  (`QED_LIBRARY_REPLAY_MEMORY` set it: 10, 16 and 20 GiB by default), bounded by the run's memory and at
  least `QED_STEP_MEMORY_MIN`. A step that runs out of it is a fault, and so is one that ends with exit
  code 128, no signal, and no reason but `Error`: runsc 20261012.0, which the cluster runs under the
  systemd cgroup driver, reports a memory kill so. Its record says it ended with 128, never that it
  ran out of memory. A `shared` kernel step does not fall back to one process per target (ADR
  0026): a root of several targets is split instead. `RULES` 5 makes this part of the key: under 4
  root `FormalConjectures.ErdosProblems.«184»..` ended with 128 at 16 GiB on each of its three
  attempts, and its module `«231»` needs 13.2 GiB natively (19 Dec 2026).
- **Records.** A root's record (`qed.library-replay/v3`) holds its modules, the steps, the result,
  the attempt, the runs cut off before it and the memory its steps asked for, and goes to the blob
  store under its SHA-256. A row of
  `library_replays` keys it by the image's digest, `kernels_sha256` (the SHA-256 of the profile's
  name, the toolchain, the SHA-256 of `qed-modcheck`, each counted module kernel with its command
  and the SHA-256 of its binary, and the version of QED's own rules that run and judge a root,
  `library_replay::RULES`), the root's name and the SHA-256 of its modules. A pass or a fail is
  final; a fault is tried again, three attempts in all; a wait for room uses no attempt, and each
  wait since the root's last record doubles the one before, from a minute up to fifteen. A run cut
  off without a record for a reason outside the root is an interruption: a worker told to stop puts
  the root back; a killed worker's root is taken over when its lease runs out, or put back by a
  worker that replays other kernels; or the cluster had no room for a step's retry with more
  memory. The first
  40 of a root use no attempt; after that a takeover or a refused retry uses one, so a root that
  itself stops the worker ends as a fault after 43 runs. A stop the worker was told of, or saw under
  other kernels, never uses one. The cap is a backstop for restarts whose cause is not fixed yet
  (ADR 0048, decision 4). A failed root stopped the replay, and no run in a `replayed` image
  listed; a run on a `given` image never rested on the replay (ADR 0058). So a root
  fails only on a verdict its log shows: `qed-modcheck`'s refusal, or, from a kernel that exits 1, a
  `(kernel)` error that is not one of the kernel's stops, the import refusing a name declared twice,
  or the replay's check of an inductive type. qed-leanchecker prints the kernel's error at the start
  of a line, lean4lean after `at <declaration>: `, and its error is read from the first
  `: (kernel) ` of any line, since a name may hold a newline. The stops are the kernel running out
  of time, memory or stack, and lean4lean's `deep recursion: <loop>` and
  `lean4lean does not support '<reduction>' reduction`; in lean4lean's line a stop must be the whole
  message. Exit 1 without a verdict, as on a file Lean could not read, is a fault, and a verdict on
  any line wins over a stop. A root that faulted on each of its attempts and is not split is stuck:
  no set can cover the image under its key, and the held verify jobs ran without one. The other
  roots still run, so that one pass finds every root that does not pass. A root that failed wrongly
  keeps its row; the way back is a fix that changes `kernels_sha256`, such as a raised `RULES`, and
  a new replay under it (ADR 0048).
- **The set.** When passing roots covered every module of the image and no root failed, the worker
  sealed a replay set (`qed.library-replay-set/v1`, `library_replay_sets`): image, kernel profile,
  kernels and binaries, the module list's SHA-256, and each passing root's record. Every later run
  in the image named it in its attestation (`library_replay`) until ADR 0058; no run names one
  since. Its kernels count only when the set
  names the run's image and profile and each counted module kernel that accepted the run has the
  binary the set names (`listing::names_library_replay`), and the record path checks that the
  database holds the set and no root of the replay failed (`db::library_replay::set_holds`).
  A run recorded before the set existed names none and is not listed. A run that names no set QED
  holds for its kernels lists nothing new and takes no listing away: it replaces no verified,
  conditional or open theorem. While the replay of a `replayed` image was pending, the worker held
  the verify jobs of the image's environment without using their attempts: until a set was sealed,
  a root failed or was stuck, or no root had ended for six hours. The replay of
  `v4.33.1-fc-9097e2f9` let its held jobs go when it sealed its set on 19 Dec 2026.

A `=M` root replays nothing, since `M` has no constant for a kernel to replay. What a kernel's
replay of `M` adds besides is the import of `M`'s whole closure, which refuses one name declared
twice in it. Every run that imports `M` does that import in its own kernel step. The public part of
a module-system module is read by no kernel check: the kernels replay the private part, and Lean's
import gives every kernel the private constants of its imports (`Environment.checked` is
`base.private`), since QED imports at the private level and a run's own modules are not of the
module system.

`qed-verify env-replay` and `qed-worker record-env-replay` remain for core environments. They
record on the environment's row in `environments.profile`, which nothing reads for listing.

### Step verdicts and the run's result

A step ends `ok`, `rejected`, `fault`, `skipped` or `not_applicable`. The run's result follows from
the counted steps only:

- **pass**: every counted step is `ok`;
- **fail**: some counted step is `rejected` (a kernel exit code 1, a statement mismatch, an axiom
  outside the permitted set, a file that does not compile);
- **fault**: anything else (a time limit, a kernel crash, a sandbox error, a kernel exit code that
  is not 0 or 1, a compiler or `lake build` that ends by a signal or with exit status 128 or more,
  a step whose outputs the executor could not bring back, a solution build that exits 0 and leaves
  no module).
  A container runtime, gVisor's included, reports a process killed by signal N as exit status
  128 + N, so a build that ends that way gave no verdict on the file. A file can also end its own
  build with such a status; that only turns its own failure into a fault. A fault is no verdict.
  Otherwise a build that ends with exit status 1 to 127 is the file's rejection.

  The pipeline reads a step's outputs only when the step ended with exit 0, within its time and
  memory, and with no sandbox error (`Outcome::ok`). After exit 0, a sandbox error is an executor
  that could not collect what the step wrote (run da472352 on 13 Dec 2026, when the object store
  answered 503); it keeps its fault, its reason says "the step ran, but its outputs could not be
  copied back: …", and nothing the step wrote is sealed. When a
  solution build exits 0, what stands where its module belongs decides: a link, a FIFO, a socket, a
  directory, a file with more than one name or one over 2 GiB is the file's rejection, since its own
  code runs in the build and can make each of these. No module at all is a fault: "the compiler
  reported success, but its module was not found; this is no verdict on the proof". The file can
  cause that too, by ending its own compiler with exit 0 before Lean writes the module
  (`n21_exits_0_early`); a fault is retried and never becomes a pass, so it gains nothing from it.
  A module QED cannot open or copy for a reason of the host (too many open files, an I/O error, a
  full disk, a permission the worker lacks) is a fault too. A challenge build whose module cannot be
  sealed faults, whatever the cause.

  These rules judge what the worker finds in the run's directory. Under Kubernetes the collector
  decides some cases first. It copies a file with more than one name as one plain file, which the
  worker then seals. It refuses an output over the plan's limit for one file
  (`QED_VERIFY_MAX_OUTPUT_BYTES`, 4 GiB in production), and that faults the step before the worker
  sees it, so a module is rejected for its size only between 2 and 4 GiB. A FIFO, socket or device
  stays a rejection through `Outcome::special_files`. None of these cases is a pass.

The worker records every run, faults included, and queues a faulted job again after a backoff
(30 s, doubling, capped at one hour) until its attempts run out. A refusal is the exception: its
job ends at its first attempt ("Refusals"). A fault never becomes a pass or a fail. A run the cluster had no room for is not a fault and is not recorded: its job waits for room
without using an attempt ("Waiting for room" below).

### Refusals

A refusal is a fault that QED's own policy decided from a run's inputs alone (`qed_core::refusal`).
It is no pass and no fail, since QED did not check the proof, and the candidate shows the fault
with its reason. The same inputs under the same policy and verifier are refused again, so the step
that refuses names the policy and its version in its output `refusal_policy`:

| `refusal_policy` | Step | What it refuses |
| --- | --- | --- |
| `qed.input-policy/1` | `fetch:source`, `fetch:dependencies`, counted | A checkout, or a package Lake cloned for it, that holds a compiled Lean file, a Lake build directory or trace, or a native library; a package Lake left that is no directory; more than 2,000,000 entries ("What a run may bring") |
| `qed.registry-capture-policy/1` | `capture:registry-package`, not counted | Observed import views of a registry package whose roles, parts or order differ from what the capture requires (`import_coverage::check_package_ordinary_coverage`), such as "ordinary package import role or relative order differs" (stubbi/qed#254) |

A run is refused when its first counted fault is a refusal at a fetch step. Its job ends at once,
whatever attempts it has left (`jobs::finish_refused`), and `input_refusals` records the
candidate's inputs (its id and input generation), the policy, the verifier and the verification.
The row holds the latest refusal of those inputs under that policy, so a refusal under a new
verifier replaces it. Only a job that let the candidate choose its environment, as the fault sweep
does, records its refusal. A job that names one, such as an environment sweep's, may have been
refused where the candidate itself would not run, so it ends without a record and the fault sweep
runs the candidate as before.
The fault sweep leaves out each candidate whose current inputs have a row under the input policy
and the sweeping worker's verifier, in its list and again under the candidate's lock
("Re-verification"). Under another verifier the candidate runs once more, and a second refusal
adds the row that the later sweeps read. A run that faulted for another reason before the scan,
such as a fetch that lost the network, records no refusal.

The verifier (`qed_worker::refusal::verifier`) is the SHA-256 of the worker's verify image
(`QED_VERIFY_IMAGE`), its default environment, and each environment it serves with that
environment's images. A release publishes a new verify image whenever the verifier's code changes,
the two policies included (docs/deployment.md, "Verifier inputs"). So a relaxed policy reaches
every candidate it refused, once. An environment added, changed or removed gives a new verifier
too: a candidate may then take another environment, or link a package it fetched before. The
workers of a deployment serve the same environments, so they share one verifier.

A new verify image is a new verifier whatever changed in it, so refused candidates do not wait
for a change to the policy. In December 2026 the verify image changed in 64 of 131 releases,
several times a day. A refused candidate therefore still runs about four times a day: once at
each release with a new verify image. Before, it ran at every six-hourly sweep and every release,
about twelve times a day, and its job spent every attempt each time.

Which environment a candidate takes is the worker's own code (`Environments::choose`), and is not
part of the verifier. A release that routes a candidate to another environment, such as one that
provides a package the candidate fetched and the scan refused, reaches the candidates refused
before only at the next release with a new verify image. To run them sooner, delete their rows
from `input_refusals` (docs/operations.md, "Refused inputs").

A capture refusal leaves the proof's pass as it is. Its row in the capture ledger
(`registry_package_capture_retries`) ends `refused`, for good: the ledger schedules no recapture of
it. The ledger keys its rows by the registry build profile, which names the verify image
(`RegistryBuildProfile`), so a release that changes the capture policy is a new profile. A row of
an earlier profile is no longer read, as before for every state. Nothing queues a run to capture
under the new profile: the ledger schedules no recapture of a refused row, and the fault sweep
does not run a candidate whose proof passed. The capture waits for the candidate's next run, from
the daily sample or an environment sweep, which records it in a row of its own. An operator who
wants it sooner queues a verify job for the candidate (docs/operations.md, "Refused inputs").

Every other fault is retried as before: a scan that could not read a directory, a linked package
the fetch step replaced, a toolchain or a package revision the environment does not have, a time
limit, a memory kill, a sandbox or storage error, an observer that did not finish.

### Logs

While a step runs, the database retains a prefix of at most 4 MiB or 1,024 chunks of its output
(`run_log_chunks`). The live view marks a truncated prefix. The verifier drains and hashes
output independently when the optional live writer falls behind.
When the step ends, the log is stored in object storage under its SHA-256 (`sha256/<2>/<hex>`),
the live chunks are deleted, and the step row keeps the digest and sizes.

A log is capped at 4 MiB of head and 1 MiB of tail. What is dropped is replaced by one marker line,
`[qed: log truncated: N bytes dropped here; …]`, and the step records the size before and after the
cap. A complete capture includes the full-stream SHA-256. A transport interruption or a capture
from the Kubernetes pod log API records `log_incomplete` and `log_capture_digest`, the SHA-256 of
the observed bytes before the cap. `stream_sha256` is empty in this case. The pod log API can start
after rotation, even when it reaches EOF. The log endpoint marks such captures truncated and omits
the original byte count. A comparator rejection can use the recognized final diagnostic from a
retained stream that reached EOF. An ambiguous comparator exit is a verifier fault. Storage is
behind the `BlobStore` port: a local
directory (`LocalBlobStore`) and S3-compatible storage (`S3BlobStore`, via `object_store`).

## Sandboxes

### Local runs (development, witnesses)

`bwrap` with new pid, ipc, uts, cgroup and network namespaces, `--die-with-parent`,
`--new-session` and `--clearenv`. A step without a network has only a loopback interface of its
own. A fetch step gets an outbound-only interface from `slirp4netns` with the host's loopback
refused (`--disable-host-loopback`), and a resolver of its own; bubblewrap starts the command only
once that interface is up, and without `slirp4netns` the step faults. The project's code runs in
fetch steps too (`lake env true` elaborates the lakefile), and it can reach the Internet, never a
service on the host's 127.0.0.1. The one exception is development behind an HTTP proxy on the host's
loopback (`QED_FETCH_PROXY`): the step then reaches the host's loopback through `10.0.2.2`, and its
log says so. `scripts/dev-db.sh` therefore listens on a Unix socket only, under `/tmp`: a read-only
bind does not stop `connect()` on a socket, so a socket anywhere a step can see is reachable from
every step, the build included. The host root is bound read-only;
`/home`, `/root`, `/tmp`, `/run` and `/var/tmp` are replaced by empty tmpfs mounts, then the step's
own directories are bound (inputs read-only, its output directory writable). Inside, `setpriv`
drops to uid 65534 with no capabilities, an empty bounding set and `no_new_privs`. rlimits: no core
files, a file size cap. A measuring shim (`qed-verify measure`) runs in front of each command inside
the sandbox and reports CPU time and peak memory, because the supervisor cannot see processes in
another pid namespace.

What this does not do: limit memory. Lean maps large regions, so `RLIMIT_AS` would break it, and
local runs have no cgroup of their own. Two Mathlib pairs at once on an 8 GB machine were killed by
the out-of-memory killer (exit 137, recorded as a fault and retried). Local runs therefore take one
Mathlib job at a time (`QED_CLASSES=S=0,M=1`). A witness on their own machine should keep secrets
in `/home`, `/root` or files that uid 65534 cannot read.

What a fetch step can still reach: everything the host can reach except its loopback, so other
machines on the host's network and, on a cloud machine, the provider's metadata service
(169.254.169.254). A witness, or QED's own second witness, runs on a machine whose network holds
nothing a submission should reach, or blocks those addresses for the user that runs `qed-verify`;
in production every step is a pod whose NetworkPolicy names the hosts it may reach.

### Kubernetes (production)

The worker runs the pipeline for a run in its own process, on a work directory of its own
(`QED_WORK_ROOT/qed-run-<id>`), as it does locally. Every step that runs a command is a Job in
namespace `qed-verify` (`KubeExecutor`, `crates/qed-worker/src/kube/`). The trusted steps
(`fetch:inputs`, `analyze`, `seal`) run in the worker and are recorded as `trusted`.

**A pair's analysis in a child.** A pair's `analyze` step parses its two exports in a child
process of the worker's own executable (`qed-worker analyze`, `pipeline::analyze`), and so does
writing the files its export kernels check. The child is on the trusted side: the same binary
and functions, given the run's file paths, the limits and the reference table as JSON on its
standard input, with an empty environment. It answers with the step's verdict, reason, outputs
and evidence as JSON on its standard output and exits, so the memory of the parse goes back to
the system. It has `QED_ANALYSIS_MEMORY_MIB` (1 GiB) of address space and the environment's step
timeout. A child that runs out of either, crashes or answers with anything else faults the
`analyze` step with the reason (the export kernel steps, when it was writing their files), and the
worker goes on. A pair whose parse needs more than that memory therefore faults on every attempt,
where the worker's own process had no such bound; it is never a pass. `qed-verify run` does the same
(`--analysis child`, `--analysis-memory`); `--analysis in-process` parses in its own process.
`tests/analyze_child.rs` runs every pair of its fixtures both ways and compares the attestations.
A project's and a library's exports are parsed in the worker, one at a time, and so are a pair's
when the dependency trial or the base capture reads them.

**The run's volume.** Each run has a PersistentVolumeClaim, `qed-run-<id>`, made at its first
step. It holds the same relative paths as the run's work directory. A step's Job mounts exactly
the paths the step reads (read-only) and writes, each at the same absolute path as in the worker,
by `subPath`. Paths outside the work directory (toolchains, environments) are the image's own. A
step whose standard output goes to a file writes it to its own directory on the volume
(`.qed/steps/<n>`, mounted at `/qed-step`), so it cannot write next to the file. Its working
directory must be one of its mounts. The volume attaches to one node at a time, and moving it to
another took about 30 seconds in production. So each Job of a run prefers the node of the run's
last Job (`spec::prefer_node`, a preferred node affinity): when that node lacks the memory the Job
requests or is gone, the Job runs elsewhere and the volume follows it. While it has room, a run's
steps share that node even when another node is idle.

**Steps of a run at once.** Steps of one run that run at once share its volume, so they must
share a node. While a pod of the run is live, every other Job of the run requires that pod's node
(`spec::require_node`); the worker learns the node once the pod is placed (`Cluster::node_of`,
every 250 ms), and a Job made while a live pod is not placed yet waits until it is. With no pod of
the run live, a Job prefers the run's last node, as above. A required pod that finds no room on the
node waits there within its Job's deadline. A step waits for its share of the run's memory
(`QED_RUN_MEMORY`, `QED_STEP_MEMORY` by default), then until no other step of the run writes a path
it reads or writes, or reads a path it writes (`kube/places.rs`). Copies onto the volume go one at
a time, and one waits while a running step reads a path it would change. The worker holds what it
knows of the volume only to read or change it, never for a Job.

**Step timing.** A Kubernetes step's sealed `outputs.kubernetes_timing.attempts` lists each
attempt in order, including a retry at a higher memory limit. The worker measures volume
lookup or creation, memory and path waits, stage-in, placement wait, the main Job operation
and stage-out with its monotonic clock. Stage-in and stage-out include their copy Jobs and
associated waits. The main Job interval includes creation, waiting for a pod and its exit,
log retrieval, reading its node and requesting deletion. It excludes the preceding worker
placement wait. A phase that was not attempted or cannot be measured is null, not zero.
The total interval also includes worker setup and does not have to equal the sum of the
recorded phases.

The existing `wall_ms` remains the worker's API wait interval after creating the main Job,
including observing pod startup, reading logs and waiting for a terminal pod status. It is
the sum of these intervals when memory is retried. Each attempt also records
`api_wait_elapsed_ms` and, when the runtime's container start and finish timestamps are
present and ordered, `container_wall_ms`. The latter is the runtime-reported container
duration, with the timestamp resolution of the API. It is not a separate measurement of
scheduler, image pull or mount latency. The worker does not subtract these overlapping
intervals to estimate a startup time.

The main step's optional `pod_timing` records additional observations from the same API reads.
They separate Job creation to Pod creation, Pod creation to `PodScheduled=True`, that condition
to the kubelet's `status.startTime`, and `status.startTime` to the terminated container's
`startedAt`. The latter interval can include image pulls, volume preparation and container
startup; it cannot isolate any one of them. Container finish to Job `completionTime` is present
only if an existing Job read reported completion. The worker does not wait for completion or
issue another read to obtain it. Status timestamps may come from different clocks. Missing,
sentinel and reversed endpoints yield null; ordered intervals are still subject to clock skew
and timestamp resolution. The worker also measures the time until it observes a non-Pending
Pod, the log-follow interval (which includes running time), and polling after log follow until
terminal status or the deadline. These are monotonic worker measurements, within the existing
API wait; they are not extra time to add to it. No guest log supplies these timings.

Each new attempt also records an ordered `staging` list of at most three phases:
`prestage` (initial pair preparation) or `reader_prestage` (advisory reader preparation, ADR 0037),
then `in` (the step's own copy-in), and `out` (copy-back) when needed.
A phase appears when it was attempted, even if it was a no-op or returned an error. Its
`elapsed_ms` covers the whole phase. `copy_wait_ms` measures waiting for the input-copy lock,
earlier readers of changed paths, and the preparation lock and claims during shared preparation. `placement_wait_ms` measures waiting for the node of the run's live
Pods before collector submission. A phase with no collector Job operation has a null
`collector` field. Otherwise the collector records its start offset within the phase,
the inclusive Job operation duration, and the same API wall, container wall, Pod timing,
exit, signal, timeout and memory status as a main step. These values come from the already
read API data. The collector also records whether the adapter reported a sandbox fault.
A typed cluster error retains the Job operation interval and leaves unavailable status
fields null. The phase may still fail after a successful collector, during download or
validation. The offsets and durations distinguish worker time before and after the Job
operation from the Job interval; lock, placement, API and Pod intervals are included in
these durations, not extra time. Parallel steps' staging intervals can overlap.

The main attempt and each actual collector Job operation may also record
`assignment_overlap`. Its `early` sample uses the existing node readback during
placement. Its `terminal` sample uses the adapter's returned node, if any, after
the Job operation. A typed error can leave that node unknown. A quick Job or a
Job that did not require intermediate node polling can have only the latter
sample. Each offset is measured from the start of that Job operation.

These samples count distinct other runs tracked by the same worker process.
Tracking starts when the worker registers a run's volume and ends when its own
cleanup operation returns or is cancelled. Between Jobs use the run's last
actual assignment readback. A submitted Job with unknown assignment, conflicting
readbacks or missing terminal readback leaves the assignment incomplete. Several
Jobs of one run count once. `other_runs_with_unknown_assignment` names the
incomplete count. `other_runs_on_node_lower_bound` counts observed matches even
when some other assignments are unknown; zero means no match observed.
`other_runs_on_node` is null unless the selected node and all other tracked
assignments are known. Both overlap counts are null if the selected node is
unknown.

The samples describe worker-local observations, not simultaneous execution,
available node capacity, a namespace census, or confirmed deletion of objects.
They cannot establish exclusivity across workers, restarts or orphan objects.
No node name or other run ID is published. There are no additional API reads,
permissions, placement decisions or verdict conditions. Compare repeated
isolated and concurrent workloads using these observations alongside the
scheduler and container timing. Do not infer colocation from incomplete
measurements or attribute all scheduling delay to colocation.

The Kubernetes API does not supply a trusted sample of
CPU time or peak cgroup memory, which remain null in the timing output. The legacy top-level
CPU and peak memory fields remain zero for compatibility; they are not measurements. The
worker does not read resource figures from a step's output, and these timings do not
determine any verdict.

**Every Job.** RuntimeClass `gvisor-qed`; the QED Lean pool's node selector and toleration
(`sciencehub.sh/pool=qed-lean`, `QED_VERIFY_POOL`) and priority class `qed-verify`. The pool starts
with no node, and the cluster autoscaler starts one only for a pod at or above its expendable
priority cutoff (-10 by default), so the class must be at least that. The pod mounts the
run's claim and an `emptyDir` at `/tmp`. `QED_VERIFY_IMAGE` pins the public verifier image by
digest. If `QED_VERIFY_PULL_SECRET` is set, only the kubelet uses that Secret (ADR 0007).
Containers receive neither a service account token nor a Secret. They run as uid and gid 65534
with `runAsNonRoot`, `fsGroup` 65534, a read-only root, no privilege escalation and all capabilities
dropped. Pod Security requires `RuntimeDefault`. The pinned runsc handler measured in ADR 0006
ignores OCI seccomp profiles with its configured flags. Memory is requested at its limit,
`QED_STEP_MEMORY`, except for an advisory export kernel, which requests its measured need (512 MiB
and eight times the exports' size), at least `QED_STEP_MEMORY_MIN` (ADR 0024), and the steps of a
standalone source that imports nothing, which request what its environment measured ("Step memory
by environment"). A container the
kernel ends for its memory is recorded as out of memory, with its limit, and faults the step; a step
that asked for less than `QED_STEP_MEMORY` first runs once more with it, and its log says so. So
does a step whose container ended with exit code 128, no signal, and no reason but `Error`, and a
shared module replay that ended so falls back to one process per module (ADR 0026). runsc
20261012.0, which the cluster runs under the systemd cgroup driver, reports a memory kill so
(google/gvisor#14905), and containerd and runsc give 128 to other failures of their own too. The
step is recorded as having ended with 128, never as out of memory, and its outputs name the
earlier attempt's limit (`earlier_attempt_runtime_error_exit_bytes`). An end with 128 is never a
verdict. A step's temporary directories (`Command::scratch`, the comparator's `TMPDIR`) are empty
directories of its own pod.
The Job uses `restartPolicy: Never`,
`backoffLimit: 0` and `ttlSecondsAfterFinished: 600`. The pod's `activeDeadlineSeconds` is the step's
time limit. The Job's deadline is ten minutes longer for scheduling and the image pull.
`qed.so/step` is `fetch`, `build`, `replay` or `collect`. `qed.so/run` holds the run's id.

The pod is the step's sandbox (ADR 0006). The container runs the command directly under gVisor.
Default deny covers ingress and egress. Fetch and collect policies allow DNS and HTTPS to their
named hosts. Build and replay pods have no egress.

**Moving files without a credential.** Before a step, the worker compares what it has under the
step's mounts with what it last put on the volume. When anything differs, it writes an archive of
the difference (`qed-archive/v1`, `crates/qed-verify/src/transfer.rs`), stores it in the staging
bucket under `tmp/runs/<id>/` with its own key, and starts a `collect` Job. The first export
and solution build of a pair can share one copy. The batch holds read claims on the sealed
challenge and solution source, and write claims on the two fresh output directories. The
directories must be empty on the worker and absent from its volume inventory. The batch copies
only their directory entries, never existing output files. Each step still stages and mounts its
own paths under its own claims. If the batch's preconditions fail, the steps copy their inputs
separately. Set `QED_STAGING_BUCKET`
to use a separate bucket for these transfers. It defaults to `QED_ARTIFACTS_BUCKET`. After a step
that may write, a second `collect` Job packs exactly the paths the step could write and uploads them;
its scratch directories are not among them. A
`collect` Job runs only `qed-verify collect`, with one argument that matters: a pre-signed GET URL
of a plan the worker wrote, and the plan's SHA-256. The plan holds a URL for the input archive
(with its SHA-256 and size), or one PUT URL per 64 MiB chunk of the outputs and one for their index.
Each URL allows one method on one object. The worker signs it for the Job deadline plus one minute
to prepare and submit the Job (26 minutes with the production settings). The worker downloads the
chunks with its own key, checks the archive against the index, and unpacks it only into the paths the
step could write. Unpacking never follows a link, refuses `..`, absolute paths and paths outside
those, checks every file's SHA-256, and makes no FIFO, socket or device. Outputs are capped at
`QED_VERIFY_MAX_OUTPUT_BYTES` (4 GiB) and each file at the step's own limit.

**Staging wire encoding (ADR 0034).** The raw archive format remains unchanged.
`QED_STAGE_CODEC=gzip1` is an operator-only opt-in after qualification with the matching
verifier image. The integrity-checked plan and output index name the raw archive and the wire
archive separately; the worker requires the index's codec to match the plan. Both output
representations must fit the packed output limit. Input transfers are bounded by the exact
length named in the plan. A receiver verifies both byte streams before unpacking, then applies
the unchanged archive and path checks. When completed, staging records `stage_in_archive` or
`stage_out_archive` in that step attempt's timing evidence. They identify `codec`, `raw_bytes`
and `wire_bytes`, excluding plan and index bytes and retransmissions. Input sizes sum copies
completed by the attempt, including a shared pair batch if this attempt ran it. Another
step waiting for that batch records no bytes for the same copy. Missing fields are not
measurements. Keep raw as the default pending actual production measurements. The optional gzip
staging trial applies only to the runs a `canary:` or `env:` shared replay selector picks (ADRs
0034, 0047). The worker fixes its codec for
the entire run, including preparation, both collectors and all retries. A different choice for the
same run faults before staging; other runs retain the global raw codec.

**What the trusted side reads.** The exit code or signal comes from the container's status in the
API server, never from the step. The log is the pod's log, read through the API server and stored
and shown as before. The worker hashes and parses the files it got back itself, with the bounds it
uses locally. A `collect` Job's own result is its exit code; its log is only a fault's reason.

**Failures.** Every one ends in a recorded state. A Job the cluster refuses for any reason but
room (the admission policy: its `FailedCreate` event), a container that cannot start, a pod past
its deadline, a `collect` that fails, and outputs over the limit become a fault of the step with the
reason, never a pass or a fail. So does a copy back that stops anywhere after a step exited 0: the
worker's upload of the plan, the `collect` Job's upload of a chunk or the index, or the worker's
download and check of them. The worker unpacks nothing in that case, and the pipeline reads none of
the step's outputs. A step that exits non-zero keeps its exit code even when its outputs
cannot be copied back. A FIFO, socket or device the step left is listed in the archive and never
made in the worker's directory; the outcome names its path (`Outcome::special_files`), so that a
reader can tell it from a lost file. Each copy that does not complete is counted in
`qed_verify_staging_failures_total` ([operations.md](operations.md#metrics)). When the cluster has no room for a step, the run is not judged at all
("Waiting for room"). The worker deletes each Job when it has read it, and the run's volume and its
staged objects when the run ends (`Executor::finish`). Every minute it also deletes the Jobs and
volumes of runs that are not running, however new (`KubeExecutor::reap`). It lists them before it
reads which runs are running: a run is recorded before its volume and Jobs are made, so a listed
object whose run is not running then belongs to a run that ended. The staging bucket expires
`tmp/` after seven days.

### Step memory by environment

ADR 0055, "Capacity". A standalone source whose header imports no module, in an environment without
packages, needs far less than `QED_STEP_MEMORY`: its build, its export of the closure of `Init` and
each kernel of that export. The steps of such a run request what its environment measured for
their role (`crates/qed-worker/src/step_memory.rs`, `QED_STEP_MEMORY_BY_ENVIRONMENT`): the build,
the export (a step that writes), or a kernel (a step that only reads). Any other run, role and
environment keeps `QED_STEP_MEMORY`. A step whose command sets its own memory keeps it: a library
replay root's attempt, the counted replay canary and its full retry, a kernel that does not count.

The request is the limit, so a node is never promised more than it has. A step that needs more is
ended by the limit, runs once more at `QED_STEP_MEMORY`, and faults if that ends the same way. The
table changes how long a check takes, never what it decides.

The fake cluster measures the table (`crates/qed-worker/src/kube/tests/course.rs`): each step of a
course check runs under the pinned runsc and production's verifier image, in a cgroup whose
`memory.max` is its pod's limit, and the test records the cgroup's peak, which counts the sandbox's
sentry and gofer as the pod's cgroup does. Three course checks, twice in each environment:

| Environment | Build | Export | Kernel, highest | Course check, steps at 10 GiB | at the table |
| --- | --- | --- | --- | --- | --- |
| `v4.36.0-core` | 154 MiB | 349 MiB | 28 MiB | 2.0 to 5.2 s | 1.8 to 2.3 s |
| `v4.33.1-core` | 463 MiB | 350 MiB | 123 MiB | 93 to 120 s | 93 to 114 s |

A build's peak includes the oleans of `Init` when its cgroup read them first: up to 463 MiB in the
first run of `v4.33.1-core`, 112 MiB once they were cached. Each role asks for at least twice its peak:
1 GiB, which is also `QED_STEP_MEMORY_MIN`, the least the executor lets any step ask for. A kernel
would do with 512 MiB; the floor is shared with other measured steps and is left as it is. No step
was killed for memory. The fake cluster starts a step in well under a second, so the time of a
course check barely changes there; in production each wave of steps waits for its pods and for the
run's memory. `v4.33.1-core` checks each export with ten step Jobs, its own two kernels and the
five of v4.36, and takes 93 to 120 s on a runner whatever the memory.

The Step memory workflow (`.github/workflows/step-memory.yaml`) runs this test again on a push that
changes the table, the executor that sizes steps or the step commands, with the verifier image the
workflow pins; it gates no merge. In production `qed_step_memory_retries_total` counts the sized
steps that ran once more at `QED_STEP_MEMORY`, by environment and role, beside
`qed_step_memory_sized_total`; a proof can make its own build need more, so an alert looks at their
share (docs/operations.md, "Metrics").

A course check of `v4.36.0-core` then holds at most 6.5 GiB at once (six kernels of 1 GiB and the
run's collect Job), where it held 20 GiB, two 10 GiB kernels at a time in three waves; its kernels
run in one wave. The `qed-verify` quota's 79 GiB beside the image holders admit seven step pods of
10 GiB and 79 of 1 GiB, so memory no longer bounds course checks: twelve would fit by memory, and
pods (18, three runs of six) and CPU (23) bound them first.

### Waiting for room

The cluster's room is finite. The quota of `qed-verify` limits claims, pods, memory and CPU. A run
holds one claim and its configured share of pods, memory and CPU. The QED Lean pool has a node
limit (stubbi/cloud `deploy/apps/qed/namespaces.yaml` and `infra/cluster.tf` have the numbers).
When there is no room, the cluster says "not now". That is no verdict and no fault, and it uses
none of a job's attempts (ADR 0029).

**What counts as no room.** The executor (`crates/qed-worker/src/kube/cluster.rs`) maps these to
`NoRoom` (`crates/qed-worker/src/room.rs`):

- the API server refuses the run's volume or a step's Job with a 403 whose message says
  `exceeded quota`;
- a step's Job has a `FailedCreate` event that says `exceeded quota` for the whole startup margin
  of ten minutes. Until then the executor waits, since the Job controller makes the pod once the
  quota has room;
- a step's pod stays unschedulable for the startup margin, and the scheduler says why in terms of
  room: `Insufficient` CPU, memory or storage, `Too many pods`, or `exceed max volume count`.

A pod that no node may take (a taint, a selector) and a `FailedCreate` for any other reason are
faults, as before. So is a request larger than the quota's whole limit: it never fits, and waiting
cannot help. Ten minutes is the Job's startup margin: a pod placed later would not get its full
time.

**What the worker does.** After the first refusal, the executor accepts no new steps
(`room::Watched`). Steps already admitted to the executor finish. The worker records no
attestation for the run. It abandons the run, puts the candidate back to `queued` with the reason
`waiting for room in QED's cluster: <what was refused>`, and queues the job again without
counting the attempt it was claimed for
(`jobs::wait_for_room`). The job waits 30 s, then twice as long after each refusal, at most five
minutes. A wait lasts across every run it refuses, until the job ends or a run of it ends any other
way; a trigger on `jobs` ends it then, whichever code moves the job
(`migrations/0006_engine_room_waits.sql`). It counts only the time refusals took: each refused
step's own wait for room and each backoff. A refusal of a collect Job counts its wait alone,
not the work the step finished before it. A quota refusal at creation counts no placement wait.
The time a job spends queued does not count: a refused job queues behind the jobs that were ready
before its backoff ended, as a faulted one does, and a job that a room of zero keeps back (below)
was never refused. If the next backoff would reach or
exceed `QED_ROOM_WAIT_SECS` (six hours), the worker ends the job `failed` and its candidate
`fault` without charging that backoff. This may end a job up to five minutes before the limit.
The reason is `QED cannot retry within its limit of 6 hours spent waiting for room in its cluster:
<what was refused>`. The batch status shows a waiting item as `queued`, with
`waiting_for_room_since` and the reason. A claim clears `waiting_for_room_since`, and the start of
the next run clears the reason.

**Leasing only what fits.** Every ten seconds the worker reads the run volumes, the run pods, the
quotas of `qed-verify` (`ResourceQuota`), and the runs that are running, in that order. A run needs
one claim, at most `QED_RUN_STEPS` pods, and `QED_RUN_MEMORY` of memory. Its CPU need is
`QED_RUN_STEPS` times the larger of a step's and a collect Job's CPU requests (`spec::run_need`).
For each of those resources a quota limits, what it counts that no
running run holds is left behind: the volumes and pods of runs that ended, until they are gone, and
any other pod, such as the warm DaemonSets'. The room is the least, over those resources, of the
limit less what is left behind, divided by what one run needs (`room::room`). The worker leases a
verify job only while fewer verify jobs run, across all workers, than that room
(`jobs::claim_within`). Each claim of a verify job takes a Postgres advisory lock first, so two
workers cannot both take the last place. The job loops start at once and take every other kind of
job, but on Kubernetes they take no verify job until the first successful measurement. A worker
that starts while an earlier one's runs still hold the quota leases only what is left. A read
that takes more than 10 s counts as failed. After the first success, the last measurement stands
for a minute. When it expires or no quota limits what a run needs, only `QED_MAX_RUNS` limits the
room. The wait for room still keeps refused runs from using attempts. When one run needs more than
a quota allows at all, the room is 0, no verify job is leased, and the worker logs it.

`QED_MAX_RUNS` caps the verify runs at once, batch and interactive together, whatever the quotas
leave (`room::lease_of`). It holds also when no quota limits a run and when no reading is fresh. It
lets the quota grow for slots while the runs stay within what the cluster's node budget allows
(stubbi/cloud#435). Slots are no runs: what they hold of the quota is left behind, which lowers the
quotas' room but never the cap. Slots in turn leave room for that many runs, and need the cap
(see "Slots").

**Held back by a room of zero.** When the quotas leave room for no run, no verify job is claimed, so
none is refused. After each reading the room loop writes one row per cost class it takes to
`room_readings`, and nothing else (`jobs::note_room`): since when the quotas have left room for no
run, which resources lack it, and whether a QED verify job was running. A reading is current until
the next one is due; a worker that stops reading lets it lapse. The batch status reads it at request
time: a ready, queued verify job of a class with a current reading of no room shows
`waiting_for_room_since` and the reason `waiting for room in QED's cluster: the quotas leave room
for no run (<each resource without room>)`. Nothing is written to the job, so the cost of a reading
does not grow with the queue, and the display goes when the room comes back.

No job ends for such a wait, however long it lasts. While QED's own runs hold the room, the queued
jobs are its backlog. When no QED verify job runs, something else holds the room: volumes or pods
left behind, pods of other kinds, or a quota smaller than one run. The worker reports that as
`qed_verify_room_held_outside_qed`, and the alert `QedVerificationRoomHeldOutsideQed` bounds it: an
operator frees the room or changes the quota. A bound that ends jobs for held time has to count a
hold only against the jobs it kept back, at a cost that does not grow with the hold's history; that
is open in stubbi/qed#177.

**When the worker stops.** On SIGTERM or SIGINT the worker stops leasing and gives its running jobs
`QED_SHUTDOWN_GRACE_SECS` to end. Housekeeping and the metrics go on meanwhile, so `/healthz`, the
queue snapshot, the lease expiry and the reaper stay current however long that takes. Production
gives the jobs minutes, enough for a run that had just started (stubbi/cloud
`deploy/apps/qed/worker.yaml`): what a run did is kept whole only on the worker that ran it. A run
taken up by the next worker repeats the steps that run in the worker's own process, and, after a
release that moved the verifier pin, every step, since each step's identity names the image.
When the grace period ends, the worker aborts the rest and puts their jobs back without using
an attempt: queued at once, their candidates queued with the reason `the worker stopped before the
run ended; the run starts again` (`jobs::release_held`). Their runs are suspended, and keep their
step Jobs and volumes for the next worker ("Taking up a run"). With `QED_ADOPT_SECS` at 0, or for a
pair group, the runs are abandoned instead, and the worker deletes their Jobs and volumes so that
the next worker finds the quota free.

A worker that dies without SIGTERM (out of memory, a failed liveness probe, a node that goes away)
leaves its jobs to the lease expiry: the next worker's housekeeping queues each again at once,
suspends its run as above, or abandons it, and queues its candidate with the reason `the worker
stopped renewing its lease` (`jobs::release_expired`). A run cut off either way is an interruption, counted in
`jobs.interruptions`. It says nothing about the job, so the job keeps the attempt it was claimed
for, stays on its first attempt, and may join a pair group again. A crash can be the run's own
doing, though: once a job has used its 20 interruptions (`jobs::MAX_INTERRUPTIONS`), each lease
expiry uses an attempt and abandons the run, as each attempt is a run of its own, so a job that
kills its worker ends `failed`, and its candidate a `fault`, after 25 runs with the default five
attempts. A stop the worker was told of never uses an attempt.

**Taking up a run** (ADR 0053). A queued job whose run is suspended is claimed before the others of
its class, interactive checks included, within the verify budget. A resumed check may take a run
held for checks; a resumed batch run counts as batch work, and waits while batch work holds its
part of the room ("Room held for checks"). Its lease is renewed from the
claim on. Its claim takes the run up under the same id when the run was suspended less than
`QED_ADOPT_SECS` ago and its environment is the job's; otherwise the run is abandoned and the job
runs under a new one. The worker lists the run's Jobs by their `qed.so/run` label. It keeps the
step Jobs whose identity, computed again from the Job's own spec as the API server stores it,
equals the one the Job's annotation names, and whose pod, owned by the Job's UID, has a node. It
deletes the rest, the copies among them. Then the pipeline runs from its first step, in an empty
run directory, as for a new run. Nothing a step decides is taken from the earlier worker. For each
attempt the worker computes the identity its step Job would have: the SHA-256 of the Job's spec
without what the API server adds, its placement and its time to live, with the step directory
numbered 0 (image, command, environment, mounts, resources, deadline, sandbox), and of the digest
of every file the step mounts as it is in the run directory (name, size, mode and SHA-256). It uses
what the earlier worker left only when the identities are equal, so the attempt is the one a fresh
run would make:

- **The journal.** An attempt whose Job ended, whose outputs the worker copied back and checked,
  and whose log is at most 16 MiB is in `run_step_journal` before its Job is deleted, with how
  its pod ended as the API server said, which the next worker reads with its own code, and the
  digests of its log and of its copy back's index. The archive and the log stay in the staging
  bucket. A worker that takes the run up reads both back, checks them against those digests, and
  puts the outputs in the run directory as the copy back would have; when either does not check
  out, the attempt runs again. A run goes on past a step only once that step's Job is deleted, so
  a Job that the next worker finds is one whose step still held its paths: no later step changed
  what it read or wrote.
- **A step Job that still runs** (or ended while no worker ran) is followed to its end, and its
  outputs are copied back and checked as for any step. When it cannot be followed, or failed in
  the sandbox, it is deleted and the attempt runs again, after its paths are copied onto the volume
  again.

Every other Job of the run that writes a path a step uses, or reads a path the step writes, is
deleted before the step copies anything onto its paths. One that only reads what the step reads
stays, and the step's copy waits until its pod ended. Until a step copies its paths, what the
volume holds there counts as unknown: its first copy clears them. A counted replay retry (whose deadline is set when it is submitted), a strict
dependency readback, a step of a pair group and the local executor have no identity, so they always
run again. A worker that may have lost a lease makes no Job, copy, deletion or live record write for its run once the lease,
less a margin of a quarter of it and at most 10 seconds, passed since its last renewal or its
claim, so two workers never work on one volume. A live record write holds the run's row and asks
the fence again right before its commit, and taking the run up waits for it and clears what it
committed; recording a run makes its live record agree with the steps it records. Each claim of a job has its own mark
(`jobs.locked_at`): a renewal, a record, a completion, a failure, a wait for room and an abandon
hold only under it, so a claim whose lease ran out writes nothing once the job was claimed again.
A run is taken up or made only while its claim holds the job and its lease runs on the database's
clock, so the lease expiry finds every run that is running. On one worker a run's fence is one
task's from before it makes the run's directory until after it removed it: a later claim of the
same job on that worker cannot take the run up meanwhile, and one task's steps and end use and
delete only what that task made. The
trust boundary is unchanged: an adopted attempt gives the trusted side the exit code, the files
it hashes and the log that a fresh attempt on the same inputs would give, and the pipeline judges
them as it would.

The worker renews a job's lease from the start of its run until the transaction that records the
run commits, or until the job is back in the queue, so a slow end of a run (the executor's
cleanup, the attestation's upload) never costs the job its verdict. The renewal ends with the run
on every path, a panic included; a job whose run ended without a record is then left to the lease
expiry, never held `running`. A worker whose lease ran out writes nothing: each write that ends or
puts back a job matches the worker and `running` in the same statement (`jobs::fail` too).

**Cost.** Each step that runs a command is one Job. A step that needs inputs or writes outputs adds
one or two `collect` Jobs. A project's build copies its build directory back to the worker. A run
whose dependencies and build outputs exceed the cap faults until its environment provides them.

**Executor tests.** Unit tests check the Job specs (`kube/spec.rs`). The fake cluster
(`kube/tests.rs`) runs each command with the volume mounts from its pod spec and runs `collect`
against in-memory staging with one method per URL. `docs/integration.md` records the admission
policy checks in `stubbi/cloud`. ADR 0006 records the initial runsc measurements and links to the
commands for repeating them with the current verifier image.

### Slots

A slot is a ready sandbox for one step, used once (ADR 0055, decisions 2 and 3, Work 4). The kernel
roles come first: a counted or advisory export kernel of a run with one export may run in a slot
instead of a Job. Slots are off unless `QED_SLOT_ENVIRONMENTS` names the run's environment and the
run falls in `QED_SLOT_SHARE` (operations.md), and slots need `QED_MAX_RUNS` set too: the worker
refuses to start with one and not the other. With them off every step runs as a Job, exactly as
before.

**The slot.** A slot pod runs `qed-verify slot --role <role>`, the verifier's trusted entrypoint,
under `gvisor-qed`, with no volume, no Secret, no service account token and no network. Before any
lease it loads its role's trusted state: the kernel role reads and hashes its kernel's binary. It
then waits on standard input for one request: a header (the lease, its generation, the command, its
environment, its limits, the digest of the import closure the pool loads, if any, and each input's
name, size and SHA-256), a key for this lease alone, the inputs, and an end frame. A slot refuses a
request whose closure is not the one it was started with (`--closure`); the one-shot kernels of
today load none. Release images build without the `test` role, which tests and the CI round trip
use (feature `test-role`). A frame out of order, longer than its role allows (kernel: 256 MiB of
inputs, 1 MiB of outputs, 16 MiB of log), cut short, or followed by more bytes is a fault, and so is
an input whose bytes do not match its hash. The slot runs the command once, in a cleared
environment, with no standard input, under `RLIMIT_CPU` and a wall limit, its inputs as sealed
memory files it reads through `/proc/self/fd/<n>`. A kernel role runs only its own kernel's binary.
The answer on standard output is sealed frame by frame with ChaCha20-Poly1305 under the lease's key;
each frame's number is its nonce, and the lease and generation are bound into every frame. So what
the node's pod logs could keep is ciphertext, and a frame of another lease, or one moved, does not
open. Standard error is the step's log. The slot process is not dumpable, so the command cannot read
the key from it.

**Leases.** The worker leases a ready slot to a step in a transaction that holds the job
(`jobs::lock_running`), as a row of `slot_leases` with a generation that only grows. A pod's name is
unique there, so no pod serves two leases. Once the answer checks out and the exit agrees, the lease
is ended, again under the job's claim. `record_run` records a run only if every lease its steps name
is this claim's, made for the step and pod the record names it with, and ended, in the transaction
that writes the record, and marks them recorded. A lease of an earlier claim, of another
generation, of another step or pod, or one that a fault voided records nothing. Housekeeping
deletes leases older than 7 days. Each worker deletes its own slots once its steps end. A new
worker can start while another drains. A refill gives the other worker's pending slots the longest
allowed wait for a start (600 s). For other slots it uses each pod's own `activeDeadlineSeconds`
from the reported start, allowing 600 s to start if the start time is missing. Even a finished pod
can still be needed for its exit code. The refill deletes an expired pod only if its Kubernetes
resource version still matches the listing. It never reuses another worker's slots.

**The worker's side.** It takes a ready slot before it reads any input, then hashes each file
input and sends it one frame (1 MiB) at a time, so it never holds more of an export than one frame.
The input bytes all its slot steps hold at once are bounded (64 MiB); a step that cannot have its
share within 10 s, or whose inputs weigh more than `QED_SLOT_INPUT_MIB` (64 MiB), or that asks for
more memory than `QED_SLOT_MEMORY` (an advisory kernel's export memory), runs as a Job. It attaches
through the API server (`pods/attach`), writes the request, keeps standard input open until the
answer is read (the slot needs no end of input, and without the API server's stream close,
`v5.channel.k8s.io`, closing it would end the attach), bounds and hashes what it reads, and takes
the exit code from a watch of the pod; the answer's result has to agree with it. Each slot serves one step, and the pod is deleted. The worker attaches to
a slot at most once. `stdinOnce` closes standard input only when the first attach ends, so a
second attach, concurrent or after one that timed out, would write into the same standard input. A
slot whose attach failed or did not open within 20 s is deleted, never attached again. A pod's
lease is unique, and the worker also refuses to attach to a pod it attached to before. On any fault (no
attach, a frame that does not check out, an exit that disagrees, a lost claim) the lease is void,
the pod deleted, and the step runs as a Job. A command that reaches the slot's CPU, wall or memory
limit also runs again as a Job, with the step's own limits. Only an accept is taken from a slot: a
command that ends there with any other exit or a signal may have needed what a slot does not give
(a writable scratch, an environment beyond the plan's, a working directory but `/`), so its step
runs as a Job, whose verdict counts. Pools are keyed by role, environment,
kernel, binary, import closure, images, RuntimeClass and size; each keeps a few ready slots while it
is used, within the room the quotas leave for runs. A slot is made only where the last reading of
the room (`room::room`, slots counted as left behind) still holds `QED_MAX_RUNS` runs, each at its
full need, running ones included, with the slot and those made since. The quotas alone could not
say what a running run will still ask for, so slots need the cap. A ready slot goes each round
while a reading holds fewer, and none is made before the first reading. After slots in a row that
did not become ready the refill waits 1, 2, 4 s and so on, at most 5 minutes. The worker waits for the role’s ready line in the first 64 KiB of the startup log. A pod that has not signalled readiness within `QED_SLOT_PENDING_SECS` (120 s) of
its creation is deleted and made again: its `activeDeadlineSeconds` counts from its start, so it
would never end a pod that is not scheduled. The slot container has no `restartPolicy` of its own:
a restarted container would give a used slot a fresh standard input.

**The record.** A step a slot served has `sandbox: "slot:gvisor-qed"` and `outputs.slot` with the
pool, the pod, the lease and its generation, and the times to ready, of the round trip and from exit
to watch. A step a slot faulted on and a Job then ran has `outputs.slot_fault`. Both are in the
attestation.

**Tests.** `crates/qed-verify/src/slot/` tests the frames and the slot. `crates/qed-worker/src/slots/`
runs the allocator against slots in the test process and against a slot pod under the pinned runsc
in CI. `crates/qed-core/src/db/slot_leases.rs` tests the fences against Postgres, and
`crates/qed-worker/tests/lease_and_cache.rs` that a run naming a lease it does not hold is not
recorded. No CI job attaches through a real API server: the production canary is the first.

### Pair groups

ADR 0046 verifies compatible pairs in groups: private statement pairs of one account's
verification batches, in one environment, each the first attempt of its job and none re-checking
a verdict or selected for a canary, capture or trial. The verifier side, the worker and the
Kubernetes batch Job are built. Production keeps `QED_PAIR_GROUP_SIZE` at 1 until the batch pod is
qualified under the pinned runsc (ADR 0046, "Order of work", step 3).

**The worker** (`crates/qed-worker/src/pair_group.rs`). With `QED_PAIR_GROUP_SIZE` above 1, a
worker that claims a verify job that may lead a group (`jobs::group_key`) first checks the lead's
own exclusions (a recheck, a canary, a capture or trial); a lead that cannot group runs alone and
claims nothing more. Otherwise it claims up to size - 1 more ready jobs with the same account,
environment, cost class and priority that never left a group (`jobs::claim_group`), and marks
them all with one `jobs.run_group`. A statement pair's job records its group key when its batch
is accepted, and the claim reads the partial index `jobs_groupable` in claim order, stops at the
group's size and checks each candidate again. The budget of "Waiting for room" and the elastic
counts take a group as one run, a claim of a job alone clears its group, and the reaper and the
room see the group's volume as a running run's (`runs::RUNNING_SQL`). Every run alone counts as
the run it is. A follower that cannot group goes back to the queue without using its attempt and
never joins a group again (`jobs::requeue_alone`), and the normal claim runs it alone. A lead left
without followers leaves its group (`jobs::leave_group`) before it runs. Each member is prepared
as a run alone is (`verify::inspect`, then `verify::create`). The members run in one work
directory, `qed-run-<group>`, one volume, each in `m<k>`. Each member's lease is renewed until its
own record is written. Each member's run is recorded in a transaction of its own by the same code
as a run alone (`verify::record_run`), every verdict before any member's compiled modules, and a
member whose lease was lost records nothing. A member that faults is queued again; its next
attempt is not its first, so it runs alone. A member that a batch sharing a sandbox gave no
outcome of its own goes back to the queue the same way to run alone, and its group run is
abandoned. It goes back as soon as the group sends it alone, while the other members go on, and
keeps its place in the queue, so its run alone waits neither for the group run to end nor
behind the items its account sent later. The put-back matches only the job's claim in its group,
so it never takes a run alone of the same job. Its mark to run alone holds through a room
refusal later in the group run, and through a worker that stops: the worker notes the member
before anything is awaited, and `jobs::release_held` puts it back marked. A member whose batch
the cluster refused for room waits for room with the others, as every member of a refused run
does. `qed_pair_group_reruns_alone_total` counts the members sent alone and
`qed_pair_group_members_total` counts all members.

**Each member runs the pair pipeline unchanged.** `qed_verify::group::run_pair_group` runs
`run_pair` for every member at once, each with its own context, work directory, record and
attestation. Each member's executor is a handle of one `PairGroup`, which passes the members'
commands to the real executor in batches (`Executor::run_batch`). A batch holds at most one
command of each member, all of one `Stage` and one memory class (the full step limit, or a
measured request), so a member's two counted kernels never share one. A batch starts when every
member still running has a command for it; when every member still running waits for some batch
and no member has sent a command for the group's settling time; or after the group's window from
its first command. The window bounds every wait. Each step a
batch ran records `outputs.batch` (`id`, `members`, `position`). Every check, command line and
verdict rule is the one a pair alone gets: the pipeline tests run members with different outcomes
in one group, and each member's attestation equals its attestation alone apart from times, logs
and `outputs.batch` (`pipeline/group_tests.rs`), including a comparator whose rejection depends
on its own last log line, in a log never known to be complete. The default `run_batch` runs each
command as `run` does, one after another, so a local or witness run of a group isolates each
command as it does alone. An executor whose batches share a sandbox
(`Executor::batches_share_a_sandbox`) may give a member's command no outcome of its own: the batch
failed, the member did not start, its sandbox did not run, it reached the batch's shorter time
limit, or the batch ran out of memory. The member's run then counts for nothing: that command and
every later command of the member fail at once without reaching a batch, its commands waiting in
a batch leave it, the other members stop waiting for it, and `run_pair_group` answers
`MemberRun::RunAlone` with the reason. The worker puts the member back in the queue to run
alone. Nothing the batch
left is reused: a step's writable directories also hold its inputs (a build's sources), so they
cannot simply be emptied. This covers advisory steps, whose fault would not fault the run and so
would never be retried. A shared batch's member logs are held in unnamed temporary files until
the outcome is known to be the member's own, so the abandoned run gets no log from the batch,
nor from a batch that ran beside the one that failed it; a log that cannot be held makes the
outcome not the member's own. A worker holds at most 1 GiB of such logs in its `/tmp`, an equal
share per slot, since a worker runs at most one group run per slot: 128 MiB per group run with
eight slots. Each member holds at most an equal slice of its group's share across its batches in
flight; a log that would pass its member's slice cannot be held, so only that member runs alone.
Every member a batch sends alone is marked and told before any log of the batch is forwarded. A step a batch ran records
the batch's sandbox (`Executor::batch_sandbox`). A replay's per-module retry (ADR 0026) counts
only the member's own wall time in the batch against the step's limit, never its wait for the
batch. `room::Watched` passes batches to the executor's own `run_batch` and remembers a refusal
for room in any of their outcomes, as for a step alone.

**The batch supervisor.** `qed-verify batch --plan FILE --plan-sha256 HEX --report DIR --seconds
N` is what a batch pod runs. The plan (`qed.batch-plan/v1`, at most 1 MiB and 256 members)
lists each member's command with its paths, environment, time limit, largest file, the free space
to reserve (bytes and inodes) and the directories to hide. A plan whose bytes have another
SHA-256 runs nothing, and so does one in which a member's own paths contain a directory it hides,
in which a member could see the report directory or the plan itself, in which a member does not
hide what another member writes or binds back from under a hidden directory, or in which a
member binds into what another writes. Commands with a network, a canary, a dependency
readback or a prepared copy-in are never planned. The supervisor runs the members one after
another. Before each, it checks the reserve of bytes and of inodes (`f_favail`) on every
filesystem the member writes and the time
left; a member it does not start gets a reason and no exit code. It runs each member in
`Sandbox::Nested`, its only sandbox: bubblewrap with new user, pid, ipc, uts, network and cgroup
namespaces, user and group 65534 inside, no further user namespaces (`--disable-userns`), the root
read-only, empty tmpfs over `/tmp`, `/home`, `/root`, `/run`, `/var/tmp` and the directories the
plan hides (the group's work directory, the plan and the report), and then only the member's own
read-only, writable and scratch paths bound back. Hiding fails closed: a path to hide that is a
file, a link or missing, or that one of the member's own paths holds, stops the member's sandbox
(`local::nested_hidden`). So does a bind, or the directory of the standard output file, under a
hidden directory that is not its own canonical path: bubblewrap follows links when it opens a
bind's source, and a link one member left in the group's volume must not lead a later member's
bind into another member's tree. Members run one after another, so nothing changes a path between
the check and the bind. It needs no privilege, unlike `Sandbox::Bwrap`, which drops from root
with `setpriv`. When the member's first process ends or its limit passes, the pid namespace ends
with every process the member started, before the next member starts. A member that ends without
success while a filesystem it writes is below either reserve gets a sandbox error, a fault: Lean
exits 1 on a full volume, and a member can use up the inodes while bytes are left. The supervisor writes each member's log to `m<k>.log`, keeping its first
4 MiB and last 1 MiB as a step's log does, and an empty log for a member it did not start, and the report (`qed.batch-report/v1`: the plan's
SHA-256, the sandbox, and per member in plan order its exit code or signal, whether it timed out,
its wall time, why it did not start or its sandbox did not run, and its log's size, total and
SHA-256) to the report directory. `batch::read_report` is the trusted side's check of the report:
at most 1 MiB, the plan's SHA-256, the sandbox `bwrap-userns`, and one consistent entry per member
in order. `batch::check_log` checks each log file against its entry. A member's outcome reads as
the Kubernetes executor reads a step of its own: its log is never known to be complete.

The attacks of `crates/qed-verify/tests/batch.rs` run in real bubblewrap sandboxes: a member that
reads or lists another member's tree, writes another member's outputs or source (directly or
through a link), leaves a link that a later batch's bind would follow, writes the report or a
log, leaves a process behind, signals the supervisor, fills `/tmp`, uses up the volume's inodes,
makes a user namespace, runs past its limit, or hides a path that is a file. Each
fails to reach the other members, and an honest member after it ends as it does alone. They need
`bwrap` and unprivileged user namespaces, and they never run as root: a member is its caller's
user outside its namespace, so a weakened sandbox run as root could signal the host's processes.
Without them they say so and pass, unless `QED_REQUIRE_SANDBOX_TESTS` is set. CI sets it and runs
them as the runner's user, which is not root, with the verifier image's bubblewrap (the Debian
package `bubblewrap` 0.8.0-2+deb12u1 from the image's snapshot, checked by SHA-256 in both
`deploy/verify/Dockerfile` and `scripts/install-ci-tools.sh`), under a batch root outside the
directories every sandbox covers (`QED_BATCH_TEST_ROOT`), as a run's directory in a pod is. They
also run `qed-verify batch` itself, which runs nothing for a plan with another SHA-256 or one a
member could see. Their results so far are native Linux namespaces, not runsc. The verifier image
installs bubblewrap in its final stage only, so the stages that build the kernels and
`qed-modcheck` do not change with it; its smoke test checks the version, that `bwrap` is not
setuid, and that `qed-modcheck` and the counted module kernels have the SHA-256 of
`deploy/verify/keyed-binaries.sha256`. Bubblewrap 0.8.0-2+deb12u1 has CVE-2026-87766, fixed in
0.12.0 and left open in Debian bookworm: setting up the sandbox, bubblewrap follows a parent link
under the new root, and a link to `/oldroot/...` reaches the host as the supervisor. It is not
reachable here, because every bind under a hidden or covered directory must be its own canonical
path and everything else bubblewrap makes is on a fresh tmpfs (ADR 0007, decision 1); the corpus
leaves such a link in one batch for the next. The move to 0.12 or later comes before members run
at once (ADR 0046, step 4). A member ended at its time limit leaves nothing running either: a
writer it started in a session of its own writes nothing after the limit.

**The batch Job** (`crates/qed-worker/src/kube/batch.rs`). The Kubernetes executor runs each batch
of a group in one pod (`Executor::batches_share_a_sandbox`). It refuses, before any Job, a batch
whose commands are not all of one group run, one stage, one memory class and one environment, one whose command
has a network or anything else a plan never holds, and one in which two members' paths on the
volume overlap; every member then runs its pair again alone. A member's limit in the plan is the
lesser of its own and `QED_PAIR_GROUP_STEP_SECS`, its standard output goes to
`/qed-batch/m<k>/stdout`, it hides the group's run directory and `/qed-batch`, and it keeps 1 GiB
and 10,000 inodes free on each filesystem it writes. A prepared copy-in (`Prestage`) is dropped:
the batch copies every member's inputs at once. The worker parses the plan as the supervisor will
and refuses one in which a member could see another's paths. One `collect` Job copies onto the
volume what the members read, with the plan and empty `report/` and `m<k>/` directories in
`.qed/batches/<n>`. The batch Job is made as a step's Job is (RuntimeClass, no token, no Secret,
read-only root, uid 65534, the stage's label and so its network policy) and runs
`qed-verify batch --plan /qed-batch/plan.json --plan-sha256 <the plan's> --report
/qed-batch/report --seconds <the members' limits and 15 s each>`. It mounts each member's paths of
the volume where a step pod of the member's own mounts them, each member's scratch directories as
empty directories of their own, the environment image the members share, and `.qed/batches/<n>`
at `/qed-batch`. It requests the largest member's memory and one step's CPU, and its pod may take
300 s more than the supervisor. One `collect` Job copies back what the members wrote, each
member's standard output moved to where its step expects it, the report and the logs. The worker
reads the report only when the pod's exit code, from the API server, is 0, and only as
`batch::read_report` allows it; each member's log file must match its entry (`batch::check_log`).
A pod that did not succeed, a copy back that failed, a report that is missing or refused, or one
log that does not match gives no member an outcome, and a refusal for room stays one;
`qed_pair_group_batch_failures_total` counts such batches by cause. Otherwise
each member's outcome is its entry, its log goes to its step, and the special files it left are
its own. The supervisor leaves every member's standard output file, empty when the member did not
start or its sandbox did not run, so one member's fault never fails another's copy back. A group's
batch pods take turns on its volume, one at a time; the copies to and from it, QED's own, may run
beside a pod. A turn ends when the worker has seen the pod's container end; after a pod whose end
it did not see (an error from the API server, its own wait running out), which may run until its
deadline, no later batch pod of the group starts, and their members run alone (or wait for room
after a refusal for room). A member's free space is checked before it starts and after an unsuccessful end, and
that holds only while no other submitted code writes the volume: a member of another pod could
otherwise fill it while this one writes, free it before the check, and make a full volume read as
a failed build. A step a batch pod ran records the sandbox `batch:gvisor-qed+bwrap-userns`, which
ADR 0023 does not count as isolated, so no module built there is recorded for reuse: another member
runs before it is copied back, and a member out of its own sandbox could change it, which would
reach every account's runs of its source. The pod's ephemeral storage grows by 1 GiB for each
member's scratch directory. The worker refuses at start a group size whose batch pods' one copy
back or the worker's work directory cannot hold (ADR 0046, decision 6). The batch's phases go to
the worker's log (`batch pod`, with the batch's id, the run and the Job), not to any member's
record, which never carries what the other members' files weigh. `kube/tests/batch.rs` runs batch pods against the fake cluster, without a sandbox unless
`QED_FAKE_CLUSTER_RUNSC` is set: with it, the pod runs `qed-verify batch` under runsc in the
verifier image's root filesystem, each member in bubblewrap.

**What a batch pod changes** (ADR 0046, "What one pod shared by N members changes"):
members' isolation rests on gVisor's namespaces inside one sandbox as well as on gVisor; a
member's exit code comes from the supervisor's report, read only when the pod's own exit code
from the API server is 0; a compromise of the pod's gVisor sandbox reaches every member of that
batch, all of one account. A member can cost the other members of its batch their batch attempt,
never change their verdicts: a member the batch gave no outcome of its own runs its pair again
alone, at its full limits, in a run of its own.

## Exports

`qed-export` is a small Lean program built against each toolchain (`deploy/lean/`). From v4.35 it
uses the `LeanExport` library that Lean bundles; for older toolchains it uses `lean4export` at the
tag that matches (v4.33.0 for v4.33.1). It writes the module's own constants and their closure in
format 3.1.0. `--also <names>` adds constants (the comparator's primitives). `--describe-out FILE`
writes one JSON line for each of the modules' own declarations in the same step: the name and its
parts, module, kind, position, docstring, and the names and binder info of the type's own binders.
The exporter imports the modules and reads their environment; it imports no pretty printer and
runs no extension or initializer a module registered, so the project's code does not run in this
step. The describe lines are display data: a name counts only when it is a constant of the export,
and nothing in them is hashed.

**Statement text.** The Lean statement a page shows is printed by QED from the export
(`crates/qed-verify/src/pretty.rs`), never by Lean's delaborator, which a project can extend: a
notation, delaborator or unexpander in the project could otherwise make the text say something the
hashed type does not. The printer knows core notation (arithmetic, comparisons, logic, `∈`, `∘`,
`::`, list literals `[a, b]`, tuples `(a, b)`, `if … then … else`, `if h : … then … else`, `∀`, `∃`,
`fun`, `let`, `→`, coercions, numerals), places parentheses by Lean's precedences (an arrow is
`infixr:25`; `∀`, `∃` and `if` run to the end of their group; `fun` may end an application), elides
implicit and instance arguments by the head constant's type, and takes binder names from the
declaration's own describe line, because the export shares expressions up to alpha-equivalence and
so can carry another declaration's binder names. It knows no library notation: such a statement is
shown with the constants' names (`HasSum f a`, `Finset.sum s f`). The text is cut at 16 KiB.

Five departures from Lean's default printing keep the text readable back as the same term:

- a coercion names its target, `(↑n : Int)` where Lean writes `↑n`;
- a numeral that is not a `Nat` names its type, `(1 : Fin 1) = (2 : Fin 1)` where Lean writes
  `1 = 2`, as Lean's `pp.numericTypes` does. Where nothing else fixes its type, Lean reads a
  numeral as a `Nat`, so the short form can state another proposition;
- the variables of `∃` show their types, `∃ (x : Int), x < (0 : Int)` where Lean writes `∃ x, x < 0`;
- field notation is not used (`List.length l`, where Lean writes `l.length`);
- lambdas show every binder's type, `@fun (n : Int) => …`. A hidden application argument may be
  the only other record of its domain. Binders stay explicit and separate, and `@fun` prevents Lean
  from inserting extra implicit binders from an expected function type.

A constant that a bound variable of the same name would capture is written `_root_.id`, as Lean
writes it. That also holds where the variable has the name's first part (`Nat` for `Nat.succ`),
which Lean would read as field notation.

A bare `[]` or another polymorphic constant whose type nothing in the text fixes is shown without
that type, as Lean shows it. Lean cannot read such a text back: for `[] = []` it reports that it
does not know the list's type.

A hidden instance can change what notation means: with a project's
`instance (priority := high) N.two : OfNat Nat 2 := ⟨1⟩`, `theorem N.one_eq_two : (1 : Nat) = 2`
holds, and Lean prints it as `1 = 2`. So an application whose hidden instance argument mentions a
constant the run declared (its own modules' or its fetched packages', from the describe lines) is
printed with `@` and every argument: `1 = @OfNat.ofNat Nat (nat_lit 2) N.two`. Two cases keep their
notation: an operation on a type the run declared (`a + b` for `a b : MyType`), where the run's
instance is the only meaning there is, and instances of `Decidable` and its variants, which cannot
change a value. `statement_sha256` is computed from the export and does not change with the text.
A statement that is a `def … : Prop` is shown by its value, which is what a proof of it proves.

The statement fixtures (`crates/qed-verify/tests/statements.rs`, 66 theorems) check the printed
text against the expected core notation, with the departures above, and then have Lean read every
printed statement back: it must elaborate to the very term the export holds (`Expr.eqv`). Set
`QED_TEST_ENV` to run the corpus for a toolchain; without it the test does not execute the corpus.

The parser (`crates/qed-verify/src/export.rs`) bounds line length and file size, requires sequential
indices, requires every reference to point to an earlier entry, and refuses duplicate names.

`qed-export --delta MODULE` writes one module's declarations with an `extern` line for each
constant outside it, and `qed-export --library` the delta export of every module of a library, from
which `qed-verify name-table` builds the library name table. Those formats, the canonical form the
kernels read and the reader's answer are in [export-format.md](export-format.md) (ADR 0056). QED
takes such exports only in environments that `QED_EXPORT_CHECKS` names, and it names none by default.
The reader keeps the export kernels' rule for unsafe declarations above: the `_unsafe_rec` Lean adds
for a safe recursive definition is left out of the canonical export when no kept declaration
mentions it, and the `_unsafe_rec` of a `partial def` is refused. A new private constant that
prints as a library constant is accepted only when it is the same declaration as each one it prints
as and every name it mentions resolves to one declaration across the whole image (ADR 0056,
amended 19 Dec 2026 with the owner's acceptance).

**Determinism, measured.** For the same input and import order the export is byte-identical across
runs: a small file, a pair, and the full v4.36 `Init` export (SHA-256 equal on repeated runs). One
quirk: the exporter shares expressions up to `Expr.eqv`, which ignores binder info, so binder info
(implicit, instance-implicit, strict) can differ between exports of the same declaration in
different import orders. QED's hashes therefore leave binder info out. The sha256 of every export
is in the attestation, and exports are stored (content-addressed) up to `QED_KEEP_EXPORTS_UP_TO`
bytes.

## Registry entries

ADR 0056, decision 6 (`qed_core::registry_entries`, `qed_core::db::registry_entries`,
`migrations/0450_registry_entries.sql`). Off by default: the worker records nothing unless
`QED_EXPORT_CHECKS` names the environment (a comma-separated list of environment ids), and every
lookup finds nothing while the tables are empty.

**Formats.** An entry (`qed.entry/v1`) is one Lean declaration that every counted kernel of its run
accepted: a definition, theorem or opaque, or an inductive block with its constructors and
recursors. Its key is the SHA-256 of the canonical JSON (RFC 8785) of everything stored of it: the
schema, environment, kind, universe levels, each constant's name, kind and type, value and
statement hashes, the canonical form, the SHA-256 of its canonical lines, the library constants it
names (module, name, `closure_sha256`, sorted by name), the keys of the entries it refers to (a
sorted set), its `closure_sha256`, its axioms (a sorted set) and its statement and copy flags. An
entry rests only on `propext`, `Classical.choice` and `Quot.sound`; a statement entry (a
challenge's statement, value `sorry`) also on `sorryAx`, and is a target, never a dependency. A
registry module (`qed.registry-module/v1`) is a run's entries as one module: environment, library
image, Lean module name, the header's imports in order (`{"library": ...}` or
`{"registry": <module_sha256>}`), and each entry's key and lines hash in order. Later submissions
import it by that hash. Loading a closure computes every entry's key and every module's hash again
from the stored rows, and a difference refuses the submission (`registry_entry_damaged`).

**Sealed runs.** What the registry records of a run is read from its sealed attestation, which must
hash to the digest it was sealed with, be the one the transparency log holds for the run, and
agree with the verification row: the environment, the
library image (`environment.images["environment"]`), the verifier, and each counted kernel step
(`kind: kernel`, `counts: true`), whose outputs name the registry module it checked
(`registry_module_sha256`), its binary (`binary_sha256`), its build (`kernel_build_sha256`) and its
export parser (`parser`). Every counted step names the same module. A module is recorded only from
a run that passed, whose counted kernels all accepted it and named its hash; a re-check only from a
run whose kernels named the module's hash, in the module's scope. A re-check is an acceptance only
when its run passed, and a rejection only when a counted kernel rejected; a run that failed
otherwise records nothing. A run is the check of one module. A run of a module the scope holds
already (the same file in another namespace) is recorded against it, with its check, its imports
and its namespace's names, and a retry of a recorded run gets what it recorded. A run recorded as
a re-check makes no module, also when its re-check is recorded while the module is.

**Names.** A declaration whose name is private (`_private.<Module>.<n>.<rest>`) must be private to
the submission's own Lean module. A namespace binds each name, and each display name (the name
without its private prefix, as Lean prints it), once whatever the scope, so no two entries of a
namespace print alike and a public binding never changes what a private one resolves to. A name
lookup reads the name's one binding on its key and checks its scope. A record binds its names in
display-name order, so two records into one namespace never wait on each other in a cycle. A
declaration name or library constant name the registry indexes is at most 1,024 bytes; a longer
one refuses the module by name.

**Scopes.** A public run makes public entries; a private run makes entries private to its
requester. The scope comes from the sealed verification, never from the caller. A public run
imports public modules only. A module is recorded once per scope, and so is an entry: a later run
of the same scope that repeats an entry lists the stored one again, so an entry may be in many
modules. Another account's identical private declaration is its own entry. Every read takes a
scope, and a module or entry lookup probes each scope it may see on its own index key, so another
owner's private module answers as a missing one does: same query, same response. A namespace
(`<account>/<rest>`) belongs to the account its first part names and binds each Lean module name
and each declaration name once, for good.

**Closure limit.** Decision 1's limits (16 MiB of canonical lines, 20,000 declarations, 256
registry modules, 256 imports) hold for the export and its whole transitive registry closure
together. Each module stores its closure as rows and its closure's sums when it is recorded, so
the limit is read from stored sizes and nothing recurses through imports. When the sum of the
imports' closure sums is within the limits, so is their union; otherwise one aggregate over at most
256 x 256 member rows decides. A refusal (`closure_too_large`) names the sizes and the limits.

**Counting.** A module counts in the environment `L` a submission is checked in when (1) it was
made in `L` or an earlier link of `L`'s chain, (2) no re-check anywhere rejected it (a `may_reject`
record excuses no rejection until a record's scope predicate is read, ADR 0052 Work 4), (3) some
acceptance of it in the chain rests on
no binary, kernel build, verifier, image or environment that an active `may_accept` record names,
where an acceptance is a check in which every counted kernel of its environment took part and
accepted, (4) one such acceptance was made with `L`'s library image, or else the acceptance of the
run that made it still holds and every library constant its entries name has the same
`closure_sha256` in `L`'s image, which declares none of its names (an acceptance made with a third
image never stands in for either), and (5) the trusted checks of decisions 2 to 4 under the current
verifier passed in `L` with `L`'s image, once per verifier and image, from stored data. An entry
counts where its module and
every module of its closure count. Counting is computed when asked, never stored: a `may_accept`
record takes back the modules it touches and everything whose closure holds one at once, and a
withdrawal gives back what no other active record holds. `touched_by` names, in keyset pages, every
run a record touches: the runs that recorded such a module and the runs whose registry imports hold
one, which `registry_run_imports` records; relist and the listing of a run of the export kind ask
`run_counting` of each. Only a defect record starts it: the runs a rejecting re-check or a change
of counted kernels touches are found by ADR 0052 Work 8's triggers, which are not built yet; until
then counting at intake still reads them live. A refusal is `entry_not_counted`, naming each
module and why. Until ADR
0052 Work 4 and 6 land, the caller passes the active defect records and the chain, and a record's
scope predicate is not read, so a record takes back everything its identities touch.

## Hashes

All hashes are SHA-256 over a tagged binary encoding of the export's expressions.

| Hash | Covers | Used for |
| --- | --- | --- |
| `type_sha256` | The type's structure: constants by name, universe levels by parameter name, literals; no binder names or binder info. A pair's theorem is hashed in the target's universe names (ADR 0049) | Finding a theorem by its type |
| `closure_sha256` | The declaration and, recursively, everything it refers to (a theorem: its statement only; a definition: its value too; inductive blocks whole; cycles of `partial`/`unsafe` definitions as one strongly connected component) | Showing that a definition a statement uses is the same |
| `statement_sha256` | `H("qed-statement/v1", universe parameters, type, sorted (name, closure) of every constant the type uses)` | Statement identity: two theorems with equal statement hashes state the same thing about the same definitions |
| `local_hash` | The declaration's own content, with references by name only | The core check |

Statement identity is the hash of the exported type and the closures it depends on, never the
display text. The text QED prints from the export is shown beside the hash.

## The core check

A submission can declare its own `prelude` and forge `Eq`, `Nat` or `propext`. Every environment
has a reference: the local hashes of every public constant of the toolchain's `Init`, exported in
the sandbox once per toolchain (`qed-verify reference`). In every run, each public constant whose
name is in the reference must have the reference's local hash. Private names (`_private.…`) are
skipped, because importers regenerate them. The attack `n01_prelude_forged_eq` ends in a fail.

## The pair check

From the challenge export: the target theorem and its type. From the solution export: the first
expected name (for example `X.solution`, then `X.disproof`) that is declared in the solution and not
in the challenge.

- It must be a theorem (`thm`), not an axiom, opaque or definition.
- Its type hash must be the target's type (a proof) or `Not` of it (a disproof). When the target is a
  definition of a `Prop`, its value or the constant itself.
- Its universe parameters are read as the target's, position by position, before its type is
  compared (ADR 0049). `theorem X.solution : type_of% @main` names them `u_1`, `u_2`, … in the order
  its type first uses them, so it matches a `main.{u, v}` that lists them in that order. A theorem
  with more or fewer parameters, at fixed universes, with a parameter named twice, or whose type
  uses the parameters in another order, does not match, and a renaming is refused when a name on
  either side is not one plain part. The run records the type and statement hashes in the target's
  names, and, only when there was a renaming, which names were read as which
  (`universe_parameters` in the analyze and comparator steps' outputs).
- Every constant its type uses must have the same closure hash as in the challenge (or as in the
  reference, for `Not` and other core constants). A redefined `Nat.add` or a local `Not` fails here.
- Its axioms must be a subset of `propext`, `Classical.choice`, `Quot.sound`. Axioms are compared by
  full name: `QED.propext` is not `propext`.
- Challenges with `comparator.json` or `formalization.yaml` use the same-name style: each named
  theorem of the challenge must appear in the solution with the same statement, and any extra axioms
  the config permits are listed in the attestation.

`lake comparator` runs in addition where the profile counts it. Because it compares by name, the
candidate declaration is moved to the end of the solution export and renamed to the target first.
When its universe parameters have other names than the target's, they are renamed too, in its type
and its proof, through new level and expression lines; lines other declarations share stay as
they are (ADR 0049). The copy reads names by their parts. It names the proof with the target's
name entry when the export has one, as it does when Lean added `main.match_1` for a `match` in the
statement, and refuses only an export that declares a constant of that name. Where the
comparator counts, a copy that cannot be made faults the step. An advisory comparator is then "not
applicable", except under the derivation canary (ADR 0035), where it faults.
The comparator starts from a fixed list of the kernel's primitives (`primitiveTargets` and
`builtinTargets` in its `Lake/CLI/Check.lean`) and the permitted axioms, and stops when one is
missing from an export. All 33 are added to both exports with `--also`; a toolchain test reads the
comparator's source and fails when the list grows. The comparator writes each kernel's
configuration to a temporary file, so its step has a writable `TMPDIR` of its own.

Every constant the comparator looks up in the challenge comes from the challenge's own declarations
or from that list. `Const not found in challenge` is therefore a gap in QED's export of the
statement and ends in a fault, never in a rejection of the solution.

## Kernels per toolchain

Each environment has a measured kernel profile. Only counted kernels decide the result. Advisory
kernels run, and their verdicts are in the attestation, but they do not decide.

### Lean v4.35.0, v4.36.0 and v4.37.1: `v4.35-five`, `v4.36-six`, `v4.37-four`

Each of these releases bundles six kernels. Each kernel runs on the export, in its own step:
`leanchecker --from-export` (Lean's kernel), `leanchecker-paranoid`, `lean4lean --import`, `nanoda`,
`con-leche`, `con-ron`; and `lake comparator` for pairs, counted. The profile names the release and
the number of counted kernels:

| Profile | Counted | Advisory |
| --- | --- | --- |
| `v4.35-five` | Lean's kernel and its paranoid mode and con-ron of v4.35.0; lean4lean `b3ad4b3` and con-leche `c11cd43`, which QED builds for v4.35.0 | nanoda 0.4.19; `lean4lean-bundle` and `con-leche-bundle`, the lean4lean and con-leche v4.35.0 ships |
| `v4.36-six` | the six kernels v4.36.0 ships | none |
| `v4.37-four` | Lean's kernel and its paranoid mode, nanoda and con-ron of v4.37.1 | `lean4lean-bundle` and `con-leche-bundle`, the lean4lean and con-leche v4.37.1 ships |

A kernel rejects with exit code 1;
`nanoda` rejects by panicking (101) and `lean4lean` by aborting (134). QED cannot tell those from a
crash without reading the log, so for those two any exit other than 0 is a fault: a run they reject
ends in a fault, never in a pass.

**lean4lean.** Lean's `src/CMakeLists.txt` builds the lean4lean of v4.35.0, v4.36.0 and v4.37.1
from one tag, `lean4-bundle-4.35` of Kha/lean4lean (`456abe5`), with the toolchain of that tag's own
`lean-toolchain`, `nightly-2026-09-06`. The three releases ship the same file, SHA-256
`baaec030…ad5ef97`. Its `Lean4Lean/Inductive/Add.lean` is that of `61ff34d`, so it lacks both fixes
of QED's lean4lean for v4.33.1: `ba5cc53` (a recursor that proves `False`) and `8a3735a` (the bound
on `Nat` numerals). A kernel counts on a toolchain only if it was built for it (ADR 0052,
decision 3). So:

- v4.35.0 counts lean4lean `b3ad4b3` of digama0/lean4lean, the last commit whose `lean-toolchain` is
  v4.35.0. It has both fixes. QED builds it with v4.35.0 and adds the export reader (`--import`) of
  upstream's branch `arena-v4.35.0` (`396a638`), which upstream wrote on `b73a4e7`, the first commit
  on v4.35.0. The three files the reader changes are the same at `b73a4e7` and `b3ad4b3`, and the
  image build checks that. It runs with the fuel of ADR 0050, `--config:whnf=1000000000` and
  `--config:lazyDelta=1000000000`, as on v4.33.1. The lean4lean that v4.35.0 ships runs beside it
  as advisory.
- v4.37.1: no lean4lean commit targets v4.37 (digama0/lean4lean's master is on v4.36.0), so the
  lean4lean it ships runs as advisory. With con-leche advisory too (below), four kernels count. They
  meet the listing rule: Lean's own checker, and nanoda and con-ron, two other families that each
  read the export with code of their own.
- v4.36.0 still counts the lean4lean it ships, a known defect. Every `v4.36.0-core` run names that
  binary's SHA-256 in its kernel step, `baaec030…ad5ef97` for all of them: the tarball pin has not
  moved since 2 Dec 2026. A defect record can select every such run (ADR 0052, "Before the defect
  records"). On `v4.36-six` the listing rule holds without lean4lean, so that record changes no
  listing. digama0/lean4lean `d0d21c1`, its master, targets v4.36.0 and has both fixes, and
  `arena-v4.36.0` (`932afa1`) has the export reader on `23fd034`, the commit before it.

**con-leche.** Lean's `src/CMakeLists.txt` builds con-leche at a pinned commit (the table below)
with `lake build con-leche`, and each pin was written for another release, by its `lean-toolchain`:
v4.35.0's `67f0463` for v4.35.0-rc3, v4.36.0's `b46cb0e` for v4.33.0, and v4.37.1's `b399852` for
v4.36.0. con-leche computes some `Nat` operations natively, and checks that the definitions behind
them are the ones it pins for its toolchain; where they differ it declines the export, exit 2, which
is a fault and never a pass (the trust-boundary review of stubbi/qed#299). It never sees a
`native_decide` proof: it checks the export without the declarations that rest on other axioms. The
owner decided on 19 Dec 2026 that con-leche counts only where it was built for the release, as
lean4lean does ("Advisory where not built for T", ADR 0052, decision 3):

- v4.35.0 counts QED's build of `c11cd43`, the last con-leche commit whose `lean-toolchain` is
  v4.35.0, built with v4.35.0's Lean by `lake build con-leche`, as Lean builds its own, with no
  network after the fetch: con-leche requires no package. The build stops unless the binary has
  the SHA-256 `2be093a3…` that `deploy/verify/keyed-binaries.sha256` names, as the smoke test
  checks the image. Upstream's CI passed on `d88e04e`, and
  `c11cd43` changes only three test scripts after it. The con-leche v4.35.0 ships runs beside it as
  `con-leche-bundle`, advisory.
- v4.37.1: no con-leche commit targets v4.37.1 (its master, `67bea99`, targets v4.37.0), so the
  con-leche it ships runs as `con-leche-bundle`, advisory, and the profile is `v4.37-four`.
- v4.36.0 still counts the con-leche it ships, until its own pull request counts QED's build of
  `442df7e`, the last commit on v4.36.0, with QED's lean4lean `d0d21c1` and nanoda advisory (below).

The smoke test prints, for each con-leche and lean4lean binary, the commits it holds that name a
Lean build, beside each toolchain's own commit (`lean --githash`). In CI run 50523211546, QED's
con-leche and lean4lean for v4.35.0 held `eb6cafb`, v4.35.0's own commit. The con-leche v4.37.1
ships held `611c117`, v4.36.0's commit, so it was built with v4.36.0's Lean. The con-leche of
v4.35.0 and of v4.36.0 held `470d5ce` and `3599050`, neither its toolchain's own commit, and the
lean4lean v4.35.0 ships held `c155094` and named `nightly-2026-09-06`.

**nanoda on v4.35.0.** nanoda 0.4.19, which v4.35.0 ships, runs as advisory (the owner's decision,
19 Dec 2026). The qualification's replay of v4.35.0's own `Lean` ended it by SIGKILL at 14.4 GB, on
a runner with 16 GB, where nanoda 0.4.31 of v4.37.1 took 930 MiB (below). Its nanoda_lib commit,
`3a24072`, also lacks three fixes to the checks of inductive types and `Quot` that came later:
`2dbe93c` (the field count of a restored nested inductive), `14a85b7` (a restored recursor is
checked in the current environment) and `c1155e8` (the `Quot` and unique temporary name checks).
v4.35.0 then counts five kernels: Lean's kernel and its paranoid mode, lean4lean `b3ad4b3`,
con-leche `c11cd43` and con-ron. They meet the listing rule of ADR 0052 decision 3 step 4: the
toolchain's own checker, and kernels of two other families. A declaration that rests on an axiom
outside the standard three, which the con kernels decline, has only Lean's kernel and lean4lean
left, and both read the export with lean4export's parser, so it is not listed on v4.35.0
([Readers](#readers)).

nanoda, con-leche and con-ron are built at the commit each release's `src/CMakeLists.txt` pins:

| Release | nanoda_lib | con-leche | con-ron |
| --- | --- | --- | --- |
| v4.35.0 | `3a24072` | `67f0463` | `dd8d821` |
| v4.36.0 | `4c544ed` | `b46cb0e` | `cb54c9a` |
| v4.37.1 | `8de7e0c` | `b399852` | `45af676` |

QED's changes to the kernels that replay modules (`deploy/lean/replay`: the module lookup, one
import for several modules, and the check of a name a module's imports have, stubbi/qed#176) are
patches to v4.33.1's `LeanChecker.lean` and lean4lean's `Main.lean`. On these profiles every kernel
reads the export, so neither patch applies. The export holds one constant for each name, the one
Lean's import keeps, and every kernel checks it. The project attacks `n27_redeclared_theorem` and
`n28_theorem_over_axiom` hold each profile to that.

Axioms, measured on a project: `nanoda` takes only the axioms named in its configuration and panics on
a declaration that uses any other, so a project run names every axiom the project declares (which
axioms a declaration rests on is the analysis's finding, never a kernel's). `con-leche` and `con-ron`
decline (exit 2) any export with an axiom outside the standard three, `sorryAx` included. They check
the export without the declarations that rest on such axioms (`standard_axioms_only` in the
environment file), and the step records how many it left out (`left_out`) and the SHA-256 of what it
checked. A verified theorem is accepted by every counted kernel, six, five or four; a conditional
one by all but the con kernels, which are recorded as declined for it (see [Listing](#listing)).

Unsafe and partial declarations, measured on the first project run: no kernel checks them. Lean's
checker and `lean4lean` skip them on replay, `nanoda` panics on them (an assertion in its parser),
and `con-leche` and `con-ron` decline them. When `qed-export` writes an own-declaration inventory,
it includes unsafe constants in the paired raw export with their actual safety flags. Both
upstream exporters omit them by default; the inventory and raw export must agree before the
trusted side lists or checks anything. Comparison targets must themselves be checked
declarations. Exports without an inventory retain their previous scope. Lean adds a partial
`f._unsafe_rec` for every recursive definition, so almost every project has some. Every export kernel therefore checks the export
without them. Lean's kernel refuses a safe declaration that mentions one, so what remains is
closed; QED checks that before writing the file, and an export where a kept declaration mentions
one is refused. The step records how many it left out (`left_out_unsafe`, `left_out_partial`) and
the SHA-256 of what it checked (`checked_export_sha256`). None of them is listed. A `partial def`
is listed by the safe opaque constant Lean makes for it, which the kernels do check.

**What each release ships.** Read from the release tarballs, each pinned by the SHA-256 that
GitHub's release asset digest also gives:

| Release | Tarball SHA-256 | nanoda | Sources that differ from v4.36.0 |
| --- | --- | --- | --- |
| v4.35.0 | `7289597a…97268f6d` | 0.4.19 | none of `LeanExport/Basic.lean`, `LeanChecker.lean`, `Lake/CLI/Check.lean` |
| v4.36.0 | `2b7ab1ed…b2dea6eb` | 0.4.17 | (the reference) |
| v4.37.1 | `dd354d8f…8873bea1` | 0.4.31 | `LeanChecker.lean`, `Lake/CLI/Check.lean` |

`qed-export` imports only `LeanExport/Basic.lean`, which is the same file in all three. In v4.37.1,
`LeanChecker.lean` changed only its `--fresh` replay, which these profiles do not use. The
comparator in v4.37.1 adds a JSON report (`--json`, which QED does not pass), passes
`LEAN_NUM_THREADS` to its children, and refuses an external kernel that has the name of one it
runs itself. Its list of primitives is the one of v4.36.0, and its exit codes have the same meaning.

**Measured on each release's own `Init`.** `qed-verify env-replay --root Init` exports all of `Init`
with the release's `qed-export` and runs each kernel of the environment on it, as a run does
(`scripts/qualify-environments.sh`, CI run 50370637035 on a GitHub-hosted 4-vCPU runner, the three
releases side by side). Every kernel accepted. Wall time, CPU time and peak memory:

| Step | v4.35.0 | v4.36.0 | v4.37.1 |
| --- | --- | --- | --- |
| export of `Init` | 18 s, 18 s, 964 MiB | 19 s, 18 s, 962 MiB | 16 s, 16 s, 1,012 MiB |
| `leanchecker` | 78 s, 78 s, 733 MiB | 55 s, 55 s, 739 MiB | 71 s, 71 s, 743 MiB |
| `leanchecker-paranoid` | 92 s, 92 s, 763 MiB | 63 s, 63 s, 766 MiB | 83 s, 83 s, 763 MiB |
| `nanoda` | 28 s, 48 s, 417 MiB | 24 s, 46 s, 465 MiB | 31 s, 53 s, 474 MiB |
| `lean4lean` the release ships | 103 s, 102 s, 665 MiB | 103 s, 103 s, 668 MiB | 91 s, 90 s, 669 MiB |
| `con-leche --jobs=2` | 62 s, 89 s, 468 MiB | 74 s, 110 s, 581 MiB | 34 s, 51 s, 455 MiB |
| `con-ron --jobs=2` | 29 s, 43 s, 610 MiB | 89 s, 130 s, 1,050 MiB | 25 s, 34 s, 422 MiB |

The runs shared four cores, so wall times vary by up to a third between runs; an earlier run of
v4.35.0 and v4.37.1 alone took 49 to 82 s for Lean's kernels and lean4lean. These runs predate
QED's lean4lean for v4.35.0 and the replay of `Lean`. The same CI job passes the corpus's good pair
and the project cases through every kernel and the comparator in each environment
(`scripts/smoke-image.sh`), and runs the attack and statement corpora in each
([Attacks](#attacks)).

**Measured on `Init` and `Lean`, one replay at a time.** CI run 50493876902 replayed the `Init` and
`Lean` of v4.35.0 and v4.37.1 with every kernel of their environments, on a GitHub-hosted runner
with 4 vCPUs and 16 GB, one replay at a time (`scripts/qualify-environments.sh`). Wall time, CPU time
and peak memory:

| Step | v4.35.0 `Init` | v4.35.0 `Lean` | v4.37.1 `Init` | v4.37.1 `Lean` |
| --- | --- | --- | --- | --- |
| export | 16 s, 15 s, 961 MiB | 40 s, 38 s, 2,416 MiB | 24 s, 16 s, 995 MiB | 53 s, 43 s, 2,478 MiB |
| `leanchecker` | 57 s, 57 s, 744 MiB | 122 s, 122 s, 1,452 MiB | 55 s, 54 s, 735 MiB | 117 s, 117 s, 1,464 MiB |
| `leanchecker-paranoid` | 68 s, 68 s, 768 MiB | 144 s, 144 s, 1,593 MiB | 61 s, 61 s, 779 MiB | 141 s, 141 s, 1,630 MiB |
| `nanoda`, advisory on v4.35.0 | 19 s, 34 s, 410 MiB | killed at 14,427 MiB after 136 s | 21 s, 38 s, 489 MiB | 50 s, 88 s, 930 MiB |
| lean4lean `b3ad4b3` | 82 s, 82 s, 732 MiB | 166 s, 159 s, 1,435 MiB | | |
| `con-leche --jobs=2` | 34 s, 63 s, 476 MiB | 82 s, 123 s, 1,078 MiB | 18 s, 36 s, 451 MiB | 36 s, 72 s, 867 MiB |
| `con-ron --jobs=2` | 17 s, 30 s, 599 MiB | 34 s, 58 s, 1,259 MiB | 11 s, 21 s, 407 MiB | 24 s, 42 s, 765 MiB |
| shipped lean4lean, advisory | 77 s, 77 s, 669 MiB | 172 s, 172 s, 1,383 MiB | 95 s, 95 s, 669 MiB | 181 s, 181 s, 1,390 MiB |

Every other kernel accepted. The kernels left out 522 and 3,039 partial declarations of v4.35.0's
`Init` and `Lean`, and 531 and 3,304 of v4.37.1's; the con kernels also left out one declaration
that rests on a non-standard axiom. nanoda 0.4.19, which v4.35.0 ships, was ended by SIGKILL on
`Lean` at 14.4 GB, close to the runner's 16 GB, with no QED memory limit set. In an earlier run
with v4.37.1's replay beside it, the same happened at 9.4 GB. nanoda 0.4.31 of v4.37.1 took 930 MiB on
the same library. A counted kernel that faults on `Lean` fails the qualification, so v4.35.0
would not qualify with nanoda counted. The attack and statement corpora passed in both
environments.

**v4.36.0 on `Init` and `Lean`.** CI run 50501666895 replayed v4.36.0's own `Init` and `Lean` the
same way, once, to measure its nanoda. Its profile, `v4.36-six`, is unchanged. Wall time, CPU time
and peak memory:

| Step | v4.36.0 `Init` | v4.36.0 `Lean` |
| --- | --- | --- |
| export | 13 s, 11 s, 950 MiB | 34 s, 30 s, 2,400 MiB |
| `leanchecker` | 49 s, 49 s, 735 MiB | 112 s, 112 s, 1,446 MiB |
| `leanchecker-paranoid` | 58 s, 58 s, 768 MiB | 136 s, 136 s, 1,600 MiB |
| `nanoda`, counted | 16 s, 30 s, 465 MiB | killed at 14,582 MiB after 136 s |
| lean4lean the release ships, counted | 70 s, 70 s, 671 MiB | 147 s, 142 s, 1,381 MiB |
| `con-leche --jobs=2` | 38 s, 67 s, 575 MiB | 96 s, 142 s, 1,421 MiB |
| `con-ron --jobs=2` | 47 s, 81 s, 1,042 MiB | 193 s, 255 s, 2,826 MiB |

nanoda 0.4.17 (nanoda_lib `4c544ed`), which counts on `v4.36-six`, was ended by SIGKILL on `Lean`
as nanoda 0.4.19 of v4.35.0 was. Every other kernel accepted both. The attack and statement corpora
passed. A run's export holds the closure of its own declarations, not the whole of `Lean`, and which
declarations take nanoda's memory is not measured. The qualification runs v4.36.0 again when a
change edits its environment file or a pin that builds its kernels, and that run fails while nanoda
counts there.

### Lean v4.33.1 (the catalogue's environment): `v4.33-module-replay+v4.36-advisory`

The v4.36 kernels cannot give a sound verdict on a v4.33.1 export, measured on the full v4.33.1
`Init` export (e31a7d1f…, 57,972 declarations):

| Kernel (from v4.36.0) | On the v4.33.1 `Init` export |
| --- | --- |
| `leanchecker --from-export` | accepts (86 s, 588 MB) |
| `leanchecker-paranoid` | accepts (98 s, 613 MB) |
| `con-leche --jobs=2` | accepts (80 s, 513 MB) |
| `con-ron --jobs=2` | accepts (86 s, 978 MB) |
| `lean4lean --import` | rejects: `at Nat.mod: unknown constant 'Decidable.intro'` |
| `nanoda` | panics (exit 101) |

The kernels' built-in support (GMP acceleration of `Nat.div`, `Nat.mod`, `Nat.gcd`, `Nat.land`,
`Nat.lor`, `Nat.xor`, `Nat.shiftRight`, `Nat.log2`; `String` and `Char.ofNat` literals; `Decidable`;
`Nat.decEq`; `autoParam`) is tied to the definitions of their own toolchain, and those changed between
v4.33 and v4.36. A kernel that accepts a foreign export may still be wrong about it. So:

- **Counted:** v4.33.1's own `leanchecker`, and `lean4lean` built for v4.33.1 (commit `8a3735a`, the
  last on that toolchain). It adds two fixes to `61ff34d`, which QED built before 19 Dec 2026:
  `ba5cc53` reads each constructor field of an inductive type from one normalization, where a
  field read as recursive in one check and not in another gave a recursor that proves `False`; and
  `8a3735a` bounds `Nat` numerals at 128 MB as Lean v4.33.1's kernel does (`LEAN_NAT_MAX_SIZE`,
  lean4#14849), with its messages `the kernel refused …` (stubbi/qed#298). A run checked by a
  `61ff34d` build names that binary's SHA-256 in its kernel step (`6ef5e1c9…` for the last one),
  so a defect record can select every such run (ADR 0052). lean4lean bounds its work with fuel
  (`Lean4Lean/FuelConfig.lean`): by default one `whnf` call unfolds at most 100,000 definitions at
  its head, and one lazy delta reduction takes at most 1,000 steps. Lean's kernel bounds neither
  when it replays a module. A `decide +kernel` search in continuation-passing style needs more of
  the first. Checking by definitional equality that entry 138 of a `![…]` vector is a given number
  needs more of the second. QED runs lean4lean with `--config:whnf=1000000000` and
  `--config:lazyDelta=1000000000`. At the measured 100,000 unfoldings per second, either bound
  outlasts the step's time limit (ADR 0050). The other fuel fields keep their defaults. A counted
  kernel that gives up on its own, as lean4lean does when a fuel counter runs out, exits 1. A
  run's kernel step records a rejection, and a library replay root records a fault; that is a
  known gap (ADR 0050). In the core environment both replay the run's whole import closure
  (`fresh`, below). With a library they replay the challenge's and the solution's own declarations,
  or every module of a project run, on top of their imports' compiled modules. Both run as QED's
  builds, `qed-leanchecker` and `qed-lean4lean`, which find the modules a name covers from that
  name's own file and directory instead of listing and resolving every file of the search path
  (ADR 0022). Under runsc, dropping the listing took a replay of one Mathlib module from 28.8 s to
  2.3 s for `leanchecker` and from 24.6 s to 2.0 s for lean4lean. Where the verifier descriptor
  declares `shared_module_imports` and the trusted worker has enabled the mode for the run,
  the kernel step is one process given every run module. By default it remains one process
  per module. The step records the selected mode in `module_replay_mode`. With shared mode,
  the process reads each imported file once and replays the modules one after another, each against the
  environment of its own import closure, which `finalizeImport` builds
  from exactly the modules a process of its own would list, in its order (ADR 0026). The image build
  compares the verdicts with those of upstream's programs run once per module, on chains, a diamond,
  unconnected modules, name clashes and forged modules, each in both orders
  (`deploy/lean/replay/same-verdicts.sh`). A capable descriptor names `{modules}` in the
  command; an older descriptor names `{module}`, and its binary always runs one process per
  module. This lets the worker and verifier images roll out in either order. ADR 0026
  requires separate hosted and production qualification before a general rollout.
  Under runsc, six modules that import `Lean.Meta` took 8.0 s instead of 34.3 s for `leanchecker`
  and 5.7 s instead of 31.7 s for lean4lean (`scripts/bench/kernel-replay`).
  Only the worker's own configuration enables the mode, never a request. `QED_SHARED_MODULE_REPLAY`
  selects exact pairs (`canary:`, by their input fingerprints, at most 128) or every pair run in
  one environment with one admitted library image (`env:`, ADR 0047), matched against the run's
  loaded environment ID and its bound library pin. Another environment, another library digest, a project and a
  source keep one process per module. Within that scope, `QED_REPLAY_MEMORY_CANARY=5Gi` runs a
  counted shared kernel at 5 GiB first. Any unsuccessful outcome there, a rejection included,
  runs the same command once more in full at 10 GiB, and only that result decides the check. A
  full shared attempt that runs out of memory replays the modules again one process per module
  at 10 GiB, and that result decides. Without enough time left for its retry, the step faults.
  The step's outputs record each attempt (`replay_memory_canary`, `shared_module_fallback`).
- **Advisory:** the five v4.36 export kernels that start, and `lake comparator` from v4.36. It
  accepts the corpus's good pair on v4.33.1 exports. Its kernels are v4.36's, so it does not count
  here.

This is the strongest configuration measured for v4.33.1. It is recorded in every attestation
(`environment.kernel_profile` and each step's `counts`). PISA could not help: its Lean side needs
v4.34.1 or later.

**What module replay leaves out.** In module replay the counted kernels re-check every module the
run wrote, the project's and its fetched packages'. Each has one part, under a root the environment
does not have ([What a run may bring](#what-a-run-may-bring)), and binds each name to the constant
the kernels check ([The names and constants of a module](#the-names-and-constants-of-a-module)).
The declarations of the environment's own packages come from the environment's compiled modules,
which QED builds from source into the environment image. For a `given` image, library constants
rest on QED's own build of the pinned sources, which Lean's kernel checked at build time; QED's
counted kernels do not check them again (ADR 0058). For a `replayed` image a run's declarations
are listed only when its attestation names a sealed replay of its image (see
[Library replay](#library-replay), ADR 0021, ADR 0048), which no run recorded since ADR 0058 does. Lean's reader of compiled files does not validate them; the kernels use it for the run's
modules too. The advisory export kernels re-check
the full closure of each pair (about 1,200 declarations for a typical statement) in every run.

**Whole-closure replay (`fresh`).** Neither counted kernel reads an export on v4.33.1. Both have
`--fresh`, which imports a module with Lean's own import and replays every constant it loaded into
an empty environment, so what they check is what importers load. It takes one module:
`qed-modcheck --root` writes `QedRoot`, which imports the run's modules, in the `check:modules`
step, and a kernel whose input is `fresh` replays `QedRoot` (no run module may have that name).
Measured on 2 shared vCPU:

| Run imports | Declarations | `leanchecker --fresh` | `lean4lean --fresh` |
| --- | --- | --- | --- |
| `Init` only | 63,937 | 65 s CPU (1 min 55 s wall) | 94 s CPU (2 min 1 s wall) |
| `Lean` | 195,376 | 124 s CPU (4 min 36 s wall) | 178 s CPU (5 min 24 s wall) |

The cost grows with the whole import closure, in every run. The core v4.33.1 environment uses
`fresh` for both counted kernels. A library environment takes the same profile with both counted
kernels in module replay, `v4.33-module-replay+v4.36-advisory`, with the module check (ADR 0021):
`fresh` replays the library in every run, and on the Formal Conjectures library `leanchecker --fresh`
did not finish within a step's 30 minutes.

### Checks of submitted exports

A check of a submitted export (ADR 0056) gives each counted kernel the reader's canonical export and
the entries of the registry modules it imports, through the kernel's export input: a binary of its
own (`qed-leanchecker-export` for `lean-4.33.1`, `qed-lean4lean-export` for `lean4lean-4.33.1`)
with a parser that shares no code with any other.
It imports the exact library closure the export names, adds the entries, has the kernel check every
new declaration, and fails unless its own writer writes the lines it read back byte for byte.
[Kernel input](kernel-input.md) gives the formats and the rules. `qed-verify export-check` is
the one-shot step command. Only exit 0 (accepted) and 1 (rejected) decide a proof. A refused
request (2), disabled checks (3), malformed input (4), a crashed kernel (5), a command error
(64) or a CPU timeout (124) gives no verdict. Each kernel process has 30 s of CPU from the moment it gets its input
(`kernel_time_limit`, decision 4). The image build stops unless both export inputs give every case
of `export-verdicts.sh` the module path's verdict and agree on every mutant of `differential.sh`.
Nothing runs them until `QED_EXPORT_CHECKS` names an environment.

## Mathlib cache safety

Ordinary runs build fetched packages from source ([Dependencies](#a-project-at-a-commit)).
A separately qualified public package profile can mount exact QED-admitted dependency artifacts
and seed a run-private stock Lake cache from their independently measured archives. It uses the
original Git lock, an exact build profile, immutable current signed admissions and a full counted
replay of all own and selected dependency modules. An unqualified dependency, unavailable archive
or failed registry build uses the ordinary source-build path. An upstream cache claim is never a
QED admission.
Environment images are built from source too (ADR 0005). In the export profile a forged `.olean`
would be caught anyway: the export contains the closure, and every kernel re-checks every
declaration in it from the export, so a forged proof in the library is rejected like one in the
submission (`a09_unchecked_declaration`). In the module-replay profile the kernels take the
environment's modules as given, so those modules must be QED's own build. The catalogue's
`v4.33.1-mathlib-0df444a3` environment was built with Mathlib's cache and must be rebuilt from
source before it serves runs.

## Listing

Each declaration is judged on its own, from a passing run (`crates/qed-core/src/listing.rs`).

| Status | Rule | Listed |
| --- | --- | --- |
| verified | Every counting kernel of its toolchain accepted it; at least two independent kernels accepted it, the toolchain's own checker and one of another family, and two of different families accepted it that read the run with different code ([Readers](#readers)); it rests only on `propext`, `Classical.choice` and `Quot.sound` | yes |
| conditional | The same, except that it rests on other axioms. The page names them and shows the statement of each one the run declared, `native_decide`'s axiom included (`Lean.ofReduceBool` before Lean 4.36, `…._native.native_decide.ax_1_1` from 4.36), with what it means. A source can give its own axiom that name. QED explains `T._native.native_decide.ax_1_1` as `native_decide`'s only when it states `Decidable.decide p = Bool.true`, `T` uses it, and its source line is inside `T`, at the tactic. A source's own axiom that `T` uses must come before `T`, and an earlier `T` cannot use a later axiom. For any other axiom the page says that the run's source declares it. A kernel that declined it because of those axioms counts as declined, never as accepted | yes |
| incomplete | It rests on `sorryAx` | never, and never indexed |
| unchecked | Fewer kernels accepted it than the rule needs. A run whose counted kernels took a library's compiled modules as given (`input: module` in a library environment) counts no kernel, unless QED takes its library image as given (`environment.library`, ADR 0058) or it names a sealed replay of its library image by the same kernel binaries that QED holds (ADR 0021, ADR 0048) | never |

Kernels of one family share an implementation: Lean's checker and its paranoid mode are one family,
con-leche and con-ron another. Two kernels that read a submitted export with one parser are one
family too (ADR 0056, decision 5, rule 2): a check of that kind names each kernel's `parser` in its
step outputs. Each environment file names every kernel's `family` and marks the
toolchain's own checker (`own`). Every declaration row stores which counting kernels accepted or
declined it (`declarations.kernels`), and the page and API show exactly that. A run that took a
library's compiled modules as given with no basis counts none; its page and the API's `note` say
why, and `kernel_verdicts` still shows what each kernel of the run did. A listed theorem whose
run's library QED takes as given says so under its kernels and in the API's `note`, and
`environment.library` names the image and the decision.

### Readers

A kernel reads a run before it checks it, and one bug in that reading could mislead every kernel
that shares the code. Lean's `leanchecker --from-export`, its paranoid mode and QED's lean4lean
`b3ad4b3` all read the export with lean4export's `parseStream`; nanoda, con-leche and con-ron each
have a parser of their own. Each kernel of the v4.35.0 and v4.37.1 environment files names its
`reader` (`lean4export`, `nanoda`, `con-leche`, `con-ron`), the kernel step records it, and a
declaration is listed only when two counted kernels of different families that read with different
code accepted it (`listing::enough`). The owner decided this on 19 Dec 2026 ("Require different
parsers", then "Export kernels now, 4.33.1 later"):

- v4.35.0: a declaration that rests on other axioms, such as `native_decide`'s, is not listed. The
  con kernels decline it, and Lean's kernel and lean4lean, which remain, share a reader. A verified
  declaration has the con kernels too.
- v4.37.1: Lean's kernel and nanoda 0.4.31 read with different code, so a conditional declaration
  lists when both accept it, and rests on nanoda as the one kernel that is not Lean's own.
- A step that records no reader reads as its family's own. So every run recorded before readers
  were, and every run of v4.33.1 and v4.36.0, whose files name none, is judged as before. v4.36.0
  has nanoda's parser beside lean4export's.

**A known gap: v4.33.1's one reader of compiled modules.** v4.33.1's two counted kernels,
`qed-leanchecker --fresh` and `qed-lean4lean --fresh`, both load the run's `.olean` files through
Lean's own import code, so they read with one reader, and the rule above is not applied there. The
owner's reason the risk differs from a shared export parser's: those files are written by QED's own
sandboxed compile, not supplied by the submitter. The follow-up is a second independent counted
kernel on v4.33.1 (ADR 0052, decision 3). ADR 0058 removed the library replay prerequisite.

For a pair, only the three standard axioms pass at all, so a listed pair is verified.

The declarations a project run lists are the theorems, definitions and axioms of its own modules'
describe lines whose names are constants of the export, without auxiliary declarations: a name with
a part that starts with `_`, a last part such as `match_1`, `proof_2`, `eq_1`, `rec` or `casesOn`,
or, except for theorems, a `«…»` part. An axiom is never auxiliary: it is a premise of the theorems
that use it. Names are built from their parts the way the export parser builds them, so a name with
non-ASCII or escaped parts (`Stmt.«théorème de l'addition»`) lists, searches and links as the export
writes it. A docstring is cut at 16 KiB; the title is its first paragraph.

**What a course draft records besides.** The job of a course draft on `/learn` (owner
`agent:qed-learn`) asks for two more things, and `analyze` records them from the export:

- each listed declaration's `closure_sha256`, the closure hash above;
- the module graph (`module_graphs`): every constant the run's own modules add, auxiliary and
  unlisted ones included, with the constants its type and value refer to directly. Its size is
  linear in the file's: a 64 kB region of chained definitions gives 17,599 names. Past 200,000
  names the graph is recorded empty and marked cut, and the course's rules fail closed.

The run's own constants are those of the describe file. The export step writes it, in its
sandbox, and runs no code the modules registered, so no learner code runs there. It writes a line
for every constant an own module adds, private and auxiliary ones included. Neither record is part
of the attestation's `declarations_sha256`, the same as `uses`. Other runs record neither. A
follow-up hardening, not yet done: fault on any constant of the export that does not come from the
toolchain and is not described in the run's modules or packages.

**Disproofs.** A pair whose solution proves `Not` of the challenge's target is listed under the
challenge's name as a disproof. Every surface says so: the page, title, preview card, badge
("disproved"), feeds and the API and MCP (`polarity: "disproof"`). The statement shown is the
solution's theorem, the negation, never the challenge's statement, with the solution's module and
line.

## Limits

| Limit | Local | Kubernetes |
| --- | --- | --- |
| Time per step | `step_timeout_secs` of the environment (1,800 s); process group killed | `activeDeadlineSeconds` |
| Memory | none (see above); a pair's analysis 1 GiB of address space (`--analysis-memory`) | pod limit (`QED_STEP_MEMORY`, requested at the limit); a pair's analysis `QED_ANALYSIS_MEMORY_MIB` of address space |
| Disk | file size rlimit | `ephemeral-storage` limit, `emptyDir.sizeLimit`, the run's volume (`QED_VERIFY_VOLUME_SIZE`), outputs copied back up to `QED_VERIFY_MAX_OUTPUT_BYTES` |
| Log | 4 MiB head + 1 MiB tail | same |
| Export | bounded line length and file size in the parser; the export the standard-axiom kernels check is written from the file a line at a time | same |
| Describe lines | 64 MiB per file, 8 MiB per line, 256 name parts; docstrings cut at 16 KiB, binder names at 256 characters, and a type with more than 4,096 binders shows none | same |
| Submitted export (ADR 0056) | at intake, while it streams: 16 MiB, 1 MiB a line, 20,000 new declarations, 256 imports; with its registry closure, 16 MiB, 20,000 declarations and 256 registry modules; the source 256 KiB; 2 uploads at once per site process | same |

## Re-verification

Housekeeping in every worker queues the sweeps that are due (`sweep.rs`): once per environment
the worker has, a sweep that re-verifies in that environment every verified or failed candidate
whose latest QED run used another environment of the same toolchain, except in an environment
whose runs take a library's compiled modules as given (ADR 0021, decision 4); and every
`QED_SWEEP_SAMPLE_SECS` (a day by default), a sample of `QED_SWEEP_SAMPLE_SIZE` (20) verified
candidates that a listed theorem rests on, each in the environment of that listing. Every six
hours, and once when a new worker or verifier starts, one more attempt for each candidate whose
last run ended in a fault: a fault is no verdict, so a candidate gets one once the infrastructure
works again. A candidate whose current inputs were refused under the input policy and the
sweeping worker's verifier is left out, since its inputs would be refused again ("Refusals"); a
new verify image runs it once more. Idempotency keys make each sweep
happen once however many workers run, and queue each candidate once per sweep.

A run of inputs that QED already gave a verdict, pass or fail, builds every challenge module from
source and reuses no module record, not even one its own earlier run made (ADR 0023). So the sample
re-checks QED's build of each listed pair: a statement module that does not compile again, or
compiles to a module whose kernels or statement differ, fails or changes the run as it would have
without reuse. A rebuild to other bytes than the module's record is logged and counted in
`qed_module_rebuilds_total{bytes="different"}`.

A run chooses its environment by the toolchain the candidate's submission recorded (the site reads
`lean-toolchain` at submission), or by the environment `submit-project --environment` or
`QED_DEFAULT_ENVIRONMENT` names. The worker does not read `lean-toolchain` itself, so an ingested
candidate or a `submit-project` without either is skipped, and so is a candidate whose toolchain no
environment serves, each with a reason that names the toolchains QED has.

A new run never edits an earlier one. What it changes is the listing:

- a passing run lists what it passed, but moves a theorem only to a run of the commit it rests on
  now or of a commit that descends from it. `fetch:source` lists the commit's ancestors
  (`git rev-list`, at most 200,000), and the theorem moves from commit A to commit B only when A is
  one of them. Commit dates are not used: a repository sets them. An older commit, submitted again
  or picked by the daily sample, adds a run to the theorem's history and never takes it back to
  that commit's statement. Where either side has no commit (a pair), the theorem moves only to a
  run of the same candidate or of one created later;
- a failed QED run of the same subject (commit or pair) in the same environment takes back every
  theorem whose latest verification was a pass of that subject there: the theorem shows `failed`,
  points at the new run, and leaves the sitemap, search and feeds. Its record then shows the failed
  run's verdicts and date, and `last_verified_at` says when it last passed;
- a fault, or a run in another environment, changes no listing. A run in another environment than
  the one a candidate last passed in does not change the candidate's state either: the sweep that
  queues it, the worker that starts it and the record that ends it leave the state as it was. So
  the candidate's submission stays finished, and the sweeps keep picking the candidate.

The verify job carries the candidate's input generation. Ingest advances that generation when it
changes the payload. A run already in progress can still record its attestation after the candidate
changes. The worker locks the candidate row before changing its listing or state and checks that
the run used the current inputs. A failure takes back a listing only when its subject digest and
environment match the pass behind that listing. Different explicit comparator sets have different
subject digests. A source that withdraws all its selections leaves a skipped candidate and keeps
the earlier evidence.

## Native source revisions

A standalone QED revision carries one Lean file, an exact Lean toolchain pin and an optional
artifact citation. The verifier validates its digest and checks the pin against the selected
environment. It generates a Lake configuration for the `Proof` library and a manifest with
no dependencies. In a sandboxed build, the prepared input is read-only and only `.lake`
is writable. The existing project export, kernel and axiom checks run on the result.
The attestation names the selected environment and any libraries it provided.

`qed-verify run --revision proof.qed.json --env environment.json --out attestation.json`
takes the revision file written by the CLI. The candidate form for a private worker job is
`{"kind":"source","revision":{...}}`. A passing native run records private verification
evidence and declarations. Publication creates a separate public listing from sealed evidence.
Draft candidates and runs stay private while verification is in progress.

## Publication sources

A client publishes a batch item that passed from a public GitHub repository and commit that hold
its files (ADR 0045). A `publish` job checks each repository and commit once, with one step that
the executor runs like any fetch step, in a pod with egress to the git hosts only. One job checks a
source at a time; another job of the same source waits without using an attempt, and a step the
cluster has no room for waits for room as a run does.

| Step | What it does | Network |
| --- | --- | --- |
| `fetch:publication-source` | `git ls-remote` of the repository, then `git fetch --filter=blob:none --depth=1` of the commit into a bare repository, then writes the raw commit object, every tree object of the commit (`git cat-file --batch`), and each root licence or notice file the commit has as a regular file, fetched by its blob id. A second fetch, into another bare repository, of the repository's branches and tags alone (`--filter=tree:0`), whose history `git rev-list --all` lists, says whether the commit is in it | git host only |

Hooks are off, redirects are not followed, git may use only HTTPS (`GIT_ALLOW_PROTOCOL`), nothing
is checked out, no submodule is fetched, and nothing from the repository runs. Every git command
that fails ends the step with its exit code; none is ignored. The lookup never names the commit to
git: in a partial clone git fetches a missing object by its hash, and GitHub serves a fork's
commits, and pull request heads, through the parent repository's URL
(`an_unknown_licence_and_a_commit_off_every_branch_are_refused` in `source_check.rs` reproduces
this with a local server). Both repositories are bare, so a branch named like git's default one is
fetched too (`a_commit_on_a_branch_gives_its_files_licence_and_notice` uses `main` and `master`).
The tests run with git 2.43 and with Debian's 2.39.5, the verify image's git
(`QED_TEST_GIT_EXEC_PATH`).

The worker then reads the step's files with bounded sizes (`qed_verify::source_check::read`,
`qed_core::git`):

1. the commit object must hash to the commit (`sha1("commit <n>\0" + bytes)`), and names the root
   tree;
2. the tree objects stream from the step's file: each must hash to its id, and every tree the walk
   from the root reaches must be present. The walk keeps the path and blob id of every `.lean`
   file and of the root's licence and notice files, and counts the rest. Links, submodules and
   names that are not a path part are never read as files, and a tree that names an entry twice
   is a fault. Each tree's bytes are dropped once the last directory that holds it was read. The
   bounds (`qed_core::git::LIMITS`) are 64 MiB of tree objects, 2,000,000 entries, 4,096 bytes per
   path, and 1,000,000 kept paths of 64 MiB together; a commit past one is refused as
   `repository_too_large`. At the bounds the walk peaked at 218 MiB (the worker has 1,536 MiB);
3. the first licence file at the root (`LICENSE`, `LICENSE.md`, `LICENSE.txt`, `LICENCE` or
   `COPYING`) must be a regular file of at most 1 MiB whose bytes hash to the blob id its path has,
   and all of its text must be one licence QED recognises (`qed_core::licence::recognise`): it
   matches the licence's SPDX template, with its variable and optional parts, once case, quotes,
   dashes, brackets, white space, rules, boxes of `*`, a URL's trailing `/` and the Free Software
   Foundation's addresses are made uniform, and nothing is left but copyright lines and a title.
   The Apache License may end with its boilerplate notice filled in and the appendix's
   instructions left out. A text that holds a licence and more is none. An `SPDX-License-Identifier`
   line counts when it names one recognised licence and the rest is its text or copyright lines;
4. if the root has a notice (`NOTICE`, `NOTICE.md` or `NOTICE.txt`), it must be a regular file of at
   most 64 KiB of UTF-8 without NUL whose bytes hash to its blob id. QED never confirms a source
   without its notice: a notice it cannot show refuses the source (`notice_unreadable`).

A root file the trees name that the step did not write, or that does not hash, is a fault, as are
a commit QED cannot fetch, objects that do not hash, or a step that faults: the source is tried
again. A repository that does not exist, is not public or has moved, a commit it does not have, a
commit on no branch or tag, and a licence or notice QED cannot read refuse the source, and every
item that waits for it, in one transaction. The first four describe what GitHub showed, which may
change: a later request for that source, a request for a new item or again for a refused one,
is checked again, unless the item was asked for at another source since. A later refusal of the
source for its own files also reaches its items refused before. An item refused at a source may
be published from another.

For each item, the worker takes the challenge files and the solution file from the item's
candidate, checks that they are exactly the inputs its sealed attestation names, each with the
SHA-256 and length the attestation gives the same path and role, computes its git blob id, and
compares it with the blob id of that path. Every file must match. Then the listing rule decides,
on the sealed private pass: a pass that took a library's compiled modules as given with no basis
waits (ADR 0021, ADR 0058), and any other judgement than `verified` is not listable. A pass
recorded before ADR 0058 names no basis and keeps waiting; the item is submitted again. A run
that reused a module another private run compiled names that run (ADR 0023) and is not published:
a public record never names a private run. An item whose files another item already published at
that source shares that publication and records nothing of its own run.

A published item's private verification is published as it is (ADR 0045). `record.rs`, with the
intent `Publication`, adds a public verification that carries the private one's sealed attestation
and its SHA-256, linked to a public candidate under the repository's own project, copies its
declarations, and lists the theorem with the listing rule. Its log entry seals a publication
record (`qed.publication/v1`, kept in `publication_records`): the attestation's SHA-256, the
repository, the commit, each file's path, role, git blob id and SHA-256, the licence's path, blob
id and identifier, the notice's path and blob id, and when QED read the source. So the binding of
the verified bytes to the repository and commit is in the signed log. Nothing runs again, and the
private verification, its run and its log entry stay as they are. The attestation's subject still
names the batch's source, `verification-requests`, and the item's private id; the `spec.json` QED
serves for the public verification names the same, so a witness reproduces that subject. Its steps
and their logs are the private run's. A publication that would list nothing is recorded in a
savepoint and taken back whole. A re-check of the public candidate runs the candidate's own spec,
and a rejection in the same environment takes the listing back, matched by the candidate.

What this trusts: SHA-1 as git uses it (a file made to collide with another would make QED name a
repository that holds other bytes; the verified bytes are still the attestation's, by SHA-256);
git's answer that the commit is on a branch or tag, which the trusted side cannot recompute without
the whole history; and the text that recognises a licence. None of them decides a verdict.

## Attestations

An attestation (`qed.attestation/v3`, `crates/qed-core/src/attestation.rs`) is canonical JSON:
RFC 8785 rules for keys (sorted by UTF-16 code units) and strings, integers only, no floats. Its
`attestation_sha256` is the SHA-256 of the canonical bytes with that field empty. It holds:

- `subject` records a pair and its file hashes, a project at a repository commit and optional
  directory, or a native revision. A project with explicitly selected comparators records their
  relative paths in `comparators` as a sorted set, including when a step faults. With default
  comparator discovery this field is omitted so earlier attestations keep their subject digests.
  For a native revision the subject records the revision digest, toolchain, source file hash and
  the hashes of the generated Lake configuration and manifest.
- `environment`: id, toolchain, packages with revisions, kernel profile, image digests, the
  reference's SHA-256, and `library` where QED takes the library image as given: `basis` (`given`),
  `image` (by digest, the image the run mounted), `decision` (the path of ADR 0058) and `note`
  ("Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at
  build time; QED's counted kernels do not check them again (ADR 0058)."). It is left out
  otherwise, so earlier attestations keep their digests;
- `tools`: every binary with its SHA-256;
- `steps`: every step as described above, with the SHA-256 of its log. A pair's build steps
  record each challenge module's `module_key`, and a reused one `reused_from`;
- `evidence`: each export's SHA-256, size and format version, the digest of the sorted declaration
  hashes, the reference constants count;
- `claim`: result, reason, polarity, theorem, target, axioms, conditional, the verdict of every
  kernel, and for a project each comparator configuration it compared with every named theorem's
  result;
- `run`: runner, operator, run id, start and end, host, limits;
- `library_replay`, only in a run recorded before ADR 0058 in a library environment whose replay
  was sealed: the replay set's SHA-256, the image, the kernel profile, `kernels_sha256`, each
  counted module kernel with the SHA-256 of its binary, and the number and SHA-256 of the image's
  modules (ADR 0048). It is left out otherwise, so earlier attestations keep their digests. A run
  recorded since names no set.

- `export_check`, only in a check of a submitted export (subject kind `export`): the check's id,
  where the request came from, the kernel time it asked for, every attempt of its counted kernels
  (path, why, the CPU limit, how each kernel ended and its CPU), the advisory mode, when the
  requester had the counted result, and for a known-declarations run the entries it reused. Such
  a subject records the module, the export as submitted and QED's canonical form of it, the
  imports, what the request asks, its namespace and visibility, and `library`: the image by
  digest, its name table's SHA-256 and the basis `given` (ADR 0058). It is left out of every other
  kind, so earlier attestations keep their digests.

`seal()` refuses an attestation whose result does not follow from its steps, whose
`library_replay` is not well formed, or whose `environment.library` is not `given`, has no digest,
decision or note, or names another image than the run mounted.

## The log

Every recorded verification appends one entry in the same transaction that writes the verification:
`entry_sha256 = sha256(canonical {attestation_sha256, prev, seq})`, starting from 64 zeros. A
transaction-level advisory lock serialises appends. A private run is logged by its hashes only.
The entry of a published batch item's public verification seals its publication record instead:
its `attestation_sha256` is the SHA-256 of the record's canonical JSON, and the record names the
attestation, which the private run's earlier entry sealed ([Publication
sources](#publication-sources)). The API marks such an entry `seals: publication` and shows the
record with the verification; `verify-log` and the backup check both.
The worker's database role may insert verifications and log entries but not update or delete
them, and may not write heads, anchors or keys; only the signer's role may append those (ADR 0016).

**Signed heads.** `qed-worker sign`, a process of its own that holds the key and runs no
verification, signs the head every `QED_HEAD_INTERVAL_SECS` (an hour by default) when it moved:
Ed25519 over `qed-log-head/v1\n{seq}\n{entry_sha256}`. It reads the whole chain from genesis in a repeatable-read snapshot, in pages of at most 1,024
entries. Every seal and link, including the old prefix, must verify. The last signed head must
name an entry of that chain and carry the current key's signature (ADR 0015). A dedicated
signer session lock is acquired before the snapshot; it never blocks the worker's append lock.
Retain the single Recreate signer deployment. Do not run an older sign-head binary alongside it,
since that binary does not take this lock. Only after the entire snapshot has passed does the
signer commit new heads together.

A new head is at most 4,096 entries beyond the last signed head (the maximum inclusion
suffix), with a final head at the end of the observed chain when space remains. At most eight
new heads are written on one pass. The next pass resumes at the latest committed head, including
after a restart. Existing historical intervals are not rewritten. The signature format and
one-hour default cadence are unchanged. The key id is `ed25519:` and the first 16 hex digits of
the SHA-256 of the public key. Public keys are published in `signing_keys` (PEM) and served by the site. `qed-worker verify-log` re-checks every link, that every stored
attestation still has the digest the log sealed (an attestation edited in the database is found),
and the latest head's signature.

**Rekor.** Each signed head is also submitted to the public Sigstore Rekor log as a `hashedrekord`
entry (Ed25519ph over SHA-512 of the head message). The worker stores the log index, the integrated
time and the inclusion proof, and checks the artifact, key, signature and proof (RFC 9162) before
it stores it. When anchoring is enabled, every unanchored stored head is first checked against
the full validated snapshot and current key. Each pass submits at most eight of the oldest
unanchored heads, sequentially, with a 60-second deadline per request. Each checked anchor
commits separately; a failure preserves both the signed heads and earlier anchors for the next
pass. Existing anchors are not submitted again. Before each external submit the signer commits an append-only attempt reservation in
`log_rekor_attempts`. The database confines its reservation function to the signer role,
serializes the rolling-hour count across database sessions and refuses a thirteenth attempt.
Failure, duplicate, timeout or cancellation still spends the reservation. A refused or uncertain
reservation never reaches Rekor. The existing anchor submission may fetch the checked existing
entry after a duplicate response; that read is part of the same logical attempt. The budget
relies on the synchronized database clock; future timestamps after a clock regression still
count. No worker or web role can reserve, write or erase attempts. Historic reservations are
kept for operations and audit. Every signed head remains pending until its exact checked anchor
is stored. The default one-hour interval and eight-attempt pass bound remain; the explicit
300-second cadence attempts at most one anchor per pass, with no catch-up tick queue. Only
activate after at least an hour of ledger coverage by the new unique signer and approved public
submission rate. Roll back the cadence by retaining the capped signer binary at the one-hour
setting. An older binary lacks the attempt gate and must not be run alongside it or used for
rollback with Rekor egress enabled. The client is behind the `TransparencyLog` port; `MemoryLog` is a fake with real Merkle proofs. Nothing was
submitted to Rekor in this work.

**Public mirror (design).** A static, append-only copy of the log in object storage: one file per
1,000 entries (`log/entries/000001.ndjson`, sealed when full, never rewritten), each attestation at
`attestations/sha256/<hex>.json`, and `log/heads.ndjson` with every signed head and its Rekor index.
Anyone can mirror the bucket and re-check the chain without the database.

## Witnesses

A witness is anyone who runs `qed-verify` on their own machine and submits a signed result. There is
no hosted runner and no witness repository.

1. `qed-verify witness keygen` writes an Ed25519 key. The witness registers the public key with a
   display name and an optional URL (`witnesses`).
2. `qed-verify witness run --spec … --key …` runs the same pipeline locally and writes a
   `SignedWitnessRun`: the payload (`qed.witness-run/v1`: witness key id, subject SHA-256, the full
   attestation, the declaration hashes, submission time) and an Ed25519 signature over
   `qed-witness-run/v1\n` + the SHA-256 of the canonical payload.
3. The run is submitted to `POST /api/v1/witness-runs` (the site exposes it; `qed-worker
   submit-witness-run` does the same against the database). The server verifies the signature, that
   the attestation's seal holds, that the subject digest matches, and refuses duplicates.
4. It is compared with QED's latest public run on the same subject: per step verdict and per hash
   (each export, the declaration digest, each declaration's type and statement hash). The result is
   `agree`, `partial`, `disagree`, `different_subject` or `no_qed_run`. A private run is never
   compared; with only a private run the result is `no_qed_run`.

QED may run a second witness on separate infrastructure; it is registered with `operated_by_qed`
and labelled QED-operated wherever it is shown.

## Trust model

What a reader has to trust, and how to check it instead:

1. **QED ran it.** The page shows QED's verdict, the attestation and the log entry. Trusting this
   means trusting QED's operators and machines.
2. **Reproduce it yourself.** Every attestation has the subject's file hashes, the environment, the
   tool hashes and the commands. `qed-verify run` on the same inputs gives the same export hashes and
   the same verdicts.
3. **The log cannot be rewritten quietly.** Every entry is chained, heads are signed, and each head
   is in Rekor, which QED does not control. Rewriting history would need a new head that contradicts
   one already in Rekor.
4. **Witnesses.** Independent people run the same check and sign what they saw. Agreement is shown
   per step and per hash; a disagreement is shown, never hidden.

What it does not say: that a formal statement means what its authors say in prose.

## PISA

PISA is not a verdict source, and it is not deployed at launch. Every verdict, pairs and comparator
included, comes from a `qed-verify` run that QED operates, one Job per step, with no service account
token and no secrets. The PISA client (`crates/qed-worker/src/pisa.rs`) sits behind a port with a
fake, is off unless `QED_PISA_URL` is set, and nothing that decides a verdict calls it. It may later
serve proof search or quick feedback that is labelled as such. Reasons: it would add a second
trusted code path, its sandbox is not ours to audit, and its Lean side does not serve v4.33.1.

## Scheduling

Jobs carry a cost class: S (core-only files), M (one pair against a library), L (a project), XL (a
whole library at a tag). Workers take classes by configuration (`QED_CLASSES=S=2,M=1,L=1,XL=0`),
with one loop per positive class. A class with zero slots or omitted from the configuration
is parked. The queue is `jobs` with `FOR UPDATE SKIP LOCKED`, leases renewed by heartbeat, an
idempotency key, backoff on errors, and `max_attempts`. When a lease runs out, the job is queued
again and the run it left behind is marked suspended or abandoned in the same statement; the
first 20 times that uses no attempt ("When the worker stops"). Verify jobs are leased
only while the cluster's quotas have room for their runs, and a run the cluster has no room for
waits without using an attempt ("Waiting for room").

### Interactive checks

A person waits at the screen for some runs: a course check, and a draft sent from the
workspace, the API or the MCP server. Their verify jobs are interactive: a priority below zero.
Batch work is queued at zero or more, from 50 for an operator's `submit-project` to 300 for a
sweep job; the registry's at 100. `prioritize-batch` takes 0 to 1000. Course checks were queued at
300 until 19 Dec 2026, behind every ready registry job. With about three runs at once and 25
batch runs an hour, a learner waited 2,070 s and more.

Two bands of interactive work, each first in, first out:

| Priority | What | Set by |
| --- | --- | --- |
| -100 (`jobs::INTERACTIVE_PRIORITY`) | a sender's jobs within their share | `native::enqueue`, `learn::submit` |
| -50 (`jobs::OVERFLOW_PRIORITY`) | a sender's jobs past their share | the same |
| 0 and more | batch work | the registry, sweeps, batches, operators |

A job that takes up a suspended run ("Taking up a run") goes before both bands and on batch work's
turn too, within the verify budget: its run already holds its memory and its volume.

A share is how many interactive verify jobs one sender may have queued or running at -100: three
for a draft's owner (`native::OWNER_SHARE`), two for a learner, guests included
(`learn::LEARNER_SHARE`). The course's identity owns every course draft, so a course check counts
its learner's checks, not the owner's. Past the share a job waits behind everyone else's share,
and still before all batch work. It is not queued as batch work: the elastic claim orders batch
work across classes by ready time, so it would wait behind the older registry backlog. One sender
can still hold back others' jobs past their share, which are first in, first out; that is the
trade-off of two bands over fair queueing per sender. The site's rate limits bound how fast a
sender fills the bands: an account's new drafts an hour, 20 by default and counted from their rows
(`drafts_per_hour`, `crate::account_limits::draft`), its MCP requests a minute, 300 by default, or
300 a minute per address without a token (`ratelimit::MCP`), and per address 60 course checks and
20 new guests an hour (`CHECKS` and `GUESTS` in `pages/learn.rs`). An account's limits are in
`account_limits` (docs/operations.md, "Limits per account").

When the same draft is sent again before its verdict, pass or fail, any queued verify job of it is
raised to the sender's band, its own or one a sweep queued; a course check also marks every
queued job of its draft to ask for what the course's rules follow (`course: true`). A sweep that
verifies a draft with its verdict again stays batch work, and a course check of such a draft
reads the verdict it has at once (`learn::finished`). The fault sweep (`retry_faults`) queues a
draft's next attempt as batch work: nobody is known to watch it, since a learner's check stays
open until its page is read again, and a draft that always faults would otherwise take a slot
ahead of new checks on every sweep. Migration 0438 moved the course checks and drafts still
queued to -100, and for an hour after it starts the worker moves those that site pods of the
earlier release queued after it (`jobs::RAISE_EARLIER_DRAFTS`).

The elastic claim takes a ready interactive job before batch work of every class, and lends it an
idle slot when a sweep or another small job holds the S reservation. A fixed loop takes it first
within its own class. One rule keeps batch work going: when no batch verify job runs and the
verify job that ended last was interactive, batch work goes first for that claim
(`jobs::BATCH_TURN`, read along `jobs_verify_ended`). The job's end counts, not its run's: a job
can end without a run, and a fault that is tried again is no end. A stream of checks therefore
keeps batch work at no run for at most the one check that ends next, and a check waits for at most
one batch job to end. With a room of one run, checks and batch work alternate. No slot is kept
empty for checks: one idle slot of about three would cost the registry a third of its runs.
The tests in `crates/qed-core/src/db/jobs/interactive_tests.rs` claim a check before 1,000 older
batch jobs, give it the next free slot when every slot runs batch work, and run a stream of checks
against a room of one and of three runs. Tests in `db/native.rs` and `qed-web/tests/learn.rs`
check that one owner's or one learner's many jobs wait behind another sender's first. Room may be
held for checks on the owner's decision ("Room held for checks"); none is by default.

### Waking a claim and following a check

ADR 0055, decision 1. A check is claimed by the rules of "Interactive checks"; two things make the
wait for it end at once instead of at the next look.

**Claim.** A trigger notifies `qed_interactive_job` with the job's id when a write makes an
interactive verify job queued: a new check, a raise of a draft's batch job, a retry (migration
0441). One listener per worker holds one connection of the worker's pool and wakes each job loop
(`crates/qed-worker/src/lane.rs`). A loop with a free run then claims the check at once. The loops
still look every 2 s, so a lost notification or connection costs at most 2 s
(`qed_interactive_listening` is 0 meanwhile). A connection the server ends (a restart, a failover)
is made again at once, and the loops are woken. One that dies without a word would leave the
listener waiting for good, so after 30 s without a notification the listener asks it `select 1`; one
that does not answer within 5 s is dropped and made again, and the gauge shows 0 until it is.

**Results.** A second trigger notifies `qed_check` with a candidate's id when the state of a private
candidate, of its interactive verify job, or of a step of its private run changes. The site holds one
listener per process (`crates/qed-web/src/live.rs`). `GET /learn/{course}/checks/{id}/events` and
`GET /api/v1/native/drafts/{id}/events` send the check or the draft as server-sent events: what the
JSON answers, at once and again when it changes, until the verdict, for 30 minutes at most. Each
stream reads the check with the JSON's query and privacy when its candidates are announced, every 2
s while it is queued and every 5 s otherwise. A stranger gets the JSON's 404, and responses are
`private, no-store`. The learn page follows a check this way and asks every few seconds where it
cannot.

Streams are bounded, since each reads the database for up to 30 minutes after one request
(`crates/qed-web/src/live.rs`):

- a learner or an account holds at most 4 streams, as many as the checks it may have in flight; one
  more answers 429 (`too_many_streams`);
- a process holds at most 256: they all read every 2 s at worst, 128 reads a second of a few
  milliseconds each, which keeps one or two of the site's 16 connections busy. One more answers 503;
- opening a course check's stream counts against the address's 600 reads a minute, as the API's
  streams do;
- every tenth read asks again whether whoever opened the stream still may: a revoked or expired
  token, an ended session or a guest who is gone ends the stream;
- a draft that is new or parked ends its stream, since it changes only when its owner sends it
  again or a sweep queues it;
- a process that stops ends its streams at once and opens no more, so a rollout does not wait for
  them.

A refused or ended stream leaves the page or client to poll, and each refusal sends `Retry-After`.

**Measured.** In CI on Postgres 18 with 7,900 queued batch jobs, a check's notification came
35 µs after its commit, and the claim it woke a median of 1.0 ms after (95th percentile 19 to 29 ms,
20 checks, `crates/qed-core/src/db/jobs/lane_tests.rs`). The worker's own loops, with batch runs in
part of the room, claimed six checks a median of 8.7 to 9.2 ms after their commit, in three runs
(`app.rs`, `a_free_run_takes_a_check_within_milliseconds`); before, a check waited for the next
look, up to 2 s (1.98 s measured). A draft's stream announced its run 2.4 ms after the commit and
its verdict 2.6 ms after; a course check's stream its claim 21 ms after
(`crates/qed-web/tests/live_check.rs`).

### Room held for checks

`QED_INTERACTIVE_RESERVED_RUNS`, 0 by default and the owner's decision. Above 0, that many of the
runs the room leaves are held for checks: a batch verify job is claimed
only while fewer than the room less the held runs batch verify runs run
(`jobs::claim_within_reserving`, `jobs::claim_elastic_reserving`). Checks still take any free run,
held or not, by the rules of "Interactive checks"; 0 is those rules unchanged. A job that takes up a
suspended run (ADR 0053) goes before every other job whenever there is room for it: a check in
any free run, a batch run only within batch work's part, so a held run stays free for a check. While the rest of
the room is full, a claim takes a check alone, along the partial index `jobs_interactive_ready`
(15 shared blocks to choose it beside 100,000 queued batch jobs and 100,000 ended checks). With two
of five runs held and batch work in the other three, two checks were claimed a median of 9 to 10 ms
after their commit; with none held, batch work filled the five runs and a check was not claimed.

A held run stays empty while no check waits, so it costs batch work a whole run, whatever the
check needs: the room counts runs of `QED_RUN_MEMORY` (20 GiB), `QED_RUN_STEPS` pods and as many
CPUs, since a run may be a draft that imports a library. In production on 19 Dec 2026 the quotas
leave three runs, bound by pods (18 after the image holders, six a run), and the library replay
kept one until ADR 0058 removed it. One held run therefore takes batch work from three runs to
two, and took it from two to one while the replay kept a run. A course check needs far
less than a run ("Step memory by environment"): 6.5 GiB, a third of a batch run's 20 GiB, which
today's quota has spare memory for twice over (19 GiB beyond three runs). Its pods and CPUs are
what the quota lacks. The worker does not count a held run by its check's need yet.

### Elastic small jobs

The optional `QED_ELASTIC_SMALL_CLASSES=on` uses the same class counts as reservations and
one task pool whose size is their sum (at most 4096 configured slots). It changes no quota, pod, resource limit, or verdict
path. A ready job within its positive class reservation comes before any borrowed slot.
All running jobs of that class count against the reservation, including non-verify work.
Inside each class the order is priority, ready time, then stable job ID. Across classes the
oldest ready class candidate goes first. Interactive jobs are taken as a band of their own, before
batch work ("Interactive checks"). This keeps newer work in another class from
continually replacing older ready class candidates when the cluster has less room than the
sum of reservations. Priority still governs work within a class.

If no reservable job can be leased, a ready S verification may borrow an idle slot. No
other class or job kind can borrow. Larger jobs reclaim the next available slots
non-preemptively: a newly queued M or L job can wait for an already borrowed S
verification to finish, but another S batch job cannot borrow ahead of it. An interactive one
can. The worker never cancels a run to reclaim a reservation. Delayed and parked jobs cannot reserve an idle
slot. All running verify jobs across workers, including unreleased expired leases, count
against the smaller of configured total slots and the current room budget. When room
is unread, there are no new verify leases; when room is unknown or unbounded, the
configured total still caps them. A room of zero permits only reservable non-verify work.

The existing advisory lock serializes the global running counts and each queue lease.
Both claim paths take it; their lease starts at the claim statement, after lock wait.
The elastic indexed claim selects at most one candidate per eligible class and kind before
ordering the small candidate set. It uses the ordinary heartbeat, retry, room wait,
shutdown and lease release paths.

Keep the setting off outside approved qualification. Before permanent activation,
measure 1/2/4-client load and reserved-class reclaim under the existing cluster capacity.
Enable only when every claim-taking
worker uses the same exact `QED_CLASSES` and elastic mode, and all old or fixed-mode
claimers are stopped. The existing one-replica Recreate worker deployment supports
this transition. Do not mix policies during rollout or rollback, run an independent
drain with a different policy, or change quota or pool size to qualify the feature.
Restore the unset setting through the same drained replacement if qualification fails.
The advisory lock alone cannot make unlike worker configurations share one global budget.

Local Postgres 18 tests with the eight-slot 1/6/1/0 configuration and 1, 2 and 4 simulated
clients lease eight distinct S jobs under twelve competing claimers, seven borrowed.
The actual worker loop with a room of four leases four S jobs and releases all four
on shutdown without charging attempts. A worker process using the worker database role
drains enabled work and leaves an omitted class queued. The fixed-class production observation saw one
running S verification despite available configured slots. A local query test on 100,000
same-ready-time queued jobs plus 100,000 ended jobs read 14 candidate blocks for a verify
claim and 26 for a non-verify claim, with 6 for the running count. A second local plan
measurement used the same query and fixture with the new combined index removed inside
a rolled-back transaction: candidate blocks increased from 27 to 5,182 for verify and
26 to 5,182 for sweep. These are scheduling qualification and query measurements only;
they are not a production throughput result.

## Checks of submitted exports

QED verifies; it does not need to compile. A client compiles its module, writes Lean's export of
the new declarations (`qed-export --delta`) and sends it with its source, which is shown and never
read (ADR 0056). QED's reader resolves the export against the pinned library image's name table
and the registry modules it imports, writes its canonical form, and QED's counted kernels check
that, each in a sandbox of its own, used once. This is the run kind `export`
(`crates/qed-worker/src/check_run.rs`, `crates/qed-core/src/db/export_checks.rs`). It is off until
`QED_EXPORT_CHECKS` names an environment, and it names none by default.

**Intake.** The REST, batch, MCP and CLI surfaces store the export and the source, check decision
1's limits, and call `export_checks::create`, the one function that makes a check. It refuses,
without a row, an environment the setting does not name (`export_checks_off`), one under an active
`may_accept` defect record (`environment_defect`, naming the record and the fix or the compile
path), and a batch item that asks for `kernel_time: "batch"` while its account's budget cannot hold
one reservation (`kernel_budget`, with the date the budget renews).

**Private until Work 9.** Every check is private, whatever its request asks: `create` stores the
request as private, and the run's verification is the owner's alone. No listing shows an `export`
verification, and no count includes one, until ADR 0056's Work 9 settles what a public one shows.

**In flight.** An account has at most `export_checks_in_flight` checks started at once that try
the lane: 4 on the `default` plan, or what the owner sets for the account with
`qed-worker limits set` (docs/operations.md, "Limits per account"). The checker reads the account's
limits from `account_limits` and `limit_plans` under the account's lock, uncached, so a raise holds
at once. A request over the cap is `queued`, first come first served, and starts when one of the
account's checks ends, in the same transaction. Every decision on an account's checks holds its
advisory lock, so requests at once never pass the cap. A batch item is never held by the cap: it
starts at once, and never expires.

**Two waits.** A check that is not running waits for one of two things, and its status says which
(`wait`, with a next step of its own):

- `cap`: the account has its cap of checks in flight, and all of them run. The check is `queued`
  for 60 s. If none of the account's checks ends in that time it ends with `in_flight_cap`, which
  names the cap and asks the requester to send it again when one ends, or to ask QED for a higher
  cap.
- `room`: QED's cluster has no place for it. That is a started check whose job waits for a place,
  or a queued check whose account has a check in flight that does. A busy cluster never ends a
  check with `in_flight_cap`: while one of the account's checks waits for room, the queued ones
  keep their place, and their deadline moves on by 60 s at each look.

A check whose kernels the cluster refuses for want of room (a quota, or no node) puts its job back
as every job waits for room (`jobs::wait_for_room_claimed`, "Waiting for room" above): the job is
queued again after a backoff without using an attempt, its run is abandoned, its reservation is
settled with what its kernels used, and the check stays `started`. The next claim runs it again
from the start. A job that waits longer than `QED_ROOM_WAIT_SECS` in all ends the check as a fault
with `no_room`, which judged nothing. No decision of ADR 0056 covers waiting for room; the batch
path (decision 12) inherits the executor's, and the lane does the same.

**Places in turn.** A check's job is ranked by how many of its account's checks on the same path
were in flight before it. An account's first lane check has priority -100, its second -99, up to
-1; its first batch item has 100, its second 101, up to 1099. Claims take the lowest priority
first, so each account's first check goes before any account's second, and every lane check before
any batch item. One account's thousand batch items do not hold back another account's first. A
check's job counts as a verify run in the room the worker leases (`jobs::claim_counted`): a lane
check may take the runs held for checks (`QED_INTERACTIVE_RESERVED_RUNS`), and a batch item may not. A
check with `kernel_time: "batch"` is of cost class `L` and takes at most a quarter of a worker's
places (`QED_EXPORT_CHECK_RUNS`), at least one, so checks without it always have places left.

**Paths and limits.** A request from REST, MCP or the CLI tries the lane: a warm slot that has the
library loaded. A batch item, a check no slot can take at once, a check while slots are off, and
a check whose lane attempt faulted run on the batch path, each counted kernel in a one-shot kernel
pod of its own. Each counted kernel has 30 s of CPU on every path, and so does each advisory step.
A kernel is judged, and charged, on the larger of its CPU time and its container's wall time:
Kubernetes reports no CPU time, and a kernel pod has one CPU, so its wall time bounds its CPU time.
A kernel pod's deadline is its limit to the second, with no floor. A kernel that reaches its limit,
or is ended at its deadline, ends the check as a fault with `kernel_time_limit` and is charged its
whole limit, unless the request asked for `kernel_time: "batch"`: it then runs once more on the
batch path with the step limit of 1,800 s. A pod whose deadline came before its container started
is a fault, not a time limit. Each attempt with the step limit reserves 2 x 1,770 s of the
account's `kernel_seconds_past_30s_per_month` (0 on the `default` plan) when it starts, only while
what is left holds it, and settles with what each counted kernel used past 30 s. A reservation
that a stopped worker left is charged in full by the next claim.

**Kernel pods.** A kernel pod is a bare pod with no volume claim, so a check spends no Hetzner
volume and none of the API calls one costs. It has one container that runs the kernel's export
input (`qed-verify export-check --request /dev/stdin`) with:

- the request (`qed.kernel-request/v1`) on standard input, which the worker writes through the
  pod's attach stream and closes; at most 64 MiB, twice decision 1's 32 MiB of canonical lines for
  an export and its registry closure, since JSON escaping at most doubles a canonical line;
- the library image as an image volume at the environment's root, read only;
- `/tmp`, an `emptyDir` of 128 MiB: the request and the kernel input written from it;
- one CPU, its request and its limit, a read-only root, no token, no restart, and the label
  `qed.so/step: kernel`.

For a library check, the worker and the verifier share the command definition and the image
loader. The pod reads the core profile from the verifier image (`--env`) and the mounted library
descriptor from `/opt/env/<id>/library.json` (`--library-id`). The descriptor supplies paths and
package pins. Only the core profile supplies executable paths. Both sides check the Lean build
and library identity. Each counted step names its parser, family and own-checker flag. The
attestation hashes the export-input binaries run for this check. The signed verifier image
includes the checksum of its own `/usr/local/bin/qed-verify` in
`/opt/qed/environments/qed-verify.sha256`. The image smoke test checks it against the installed
binary. The worker reads it from the image mount for both the attestation and the reuse key.
Missing or malformed checksums and other profile registration failures fault the check before
the reader runs. Reuse, known declarations and warm slots require the same registered profile.

This path accepts direct library imports only. It passes the reader's ordered library imports,
canonical lines and name-table digest to each kernel, after checking the canonical length, hash
and form. The reader must authenticate the table independently. Registry imports and statement
entry targets are unavailable until a qualified resolver checks visibility and the closure.

The Kubernetes executor waits for the named container to run and sends the request once. Attach
must report success after standard input closes. The worker watches the API server for the pod's
terminal status. At creation and every read, including after attach and before any private
bytes are sent, the worker checks the UID and compares the verifier image, command, environment,
library volume, mounts and sandbox settings to its original request. Only exits 0 and 1 of
`qed-verify export-check` can accept and reject, respectively. Exit 124 and a pod deadline after
the container started count as time limits. Other exits, a failed attach, a restarted container,
a missing clock or a different UID give no verdict. The worker keeps at most 64 KiB of diagnostic
log and never reads a verdict from it. It deletes the pod with a UID precondition after success
or failure. Each housekeeping pass also spends at most five seconds removing up to 32 kernel
pods of ended runs. It keeps each pod for the whole startup and execution window plus two minutes
before treating it as abandoned. The cluster must allow attach and admit this exact pod in
stubbi/cloud. Keep `QED_EXPORT_CHECKS` unset until the command, admission policy and environment pass qualification.

**The run.** A refusal by the reader (`name_unresolved` and the other codes of decisions 2 and 3)
ends the check without a run. So does a claim that is conditional or rests on an axiom besides
`propext`, `Classical.choice` and `Quot.sound` (`axiom_not_allowed`), and a library image that ADR
0058's table does not take as given (`library_not_given`). The library image is the mounted
environment's (`environment` in its images, by digest); a reader that resolved names against
another fails the check as a fault, and `seal()` refuses an `export` attestation whose image is not
the mounted library image or whose basis is not `given`. The analysis is a counted step,
whatever the reader says of it. Otherwise the check opens a run of kind `export`.

A pass needs exactly the environment's counted kernels, each accepting once. The checker matches
what a path reports to them by name: a kernel it did not report is a step of that name that
faults, and one it reported twice, or that is not a counted kernel of the environment, faults. A
run whose counted kernels did not all run is never a pass, and a step `kernel:none` stands for an
environment that has none.

A private request that repeats an earlier one is answered from #325's table without a run. Its key
(`export_check::reuse`, `qed.export-check-spec/v2`) is the canonical export, the imports, the
target, the expected names, the namespace and visibility, the library modules, the library image,
the verifier and its binary, and the counted kernels with their binaries. Only a pass or a fail is
recorded there, never a fault. A request whose new declarations are all registry entries already
runs no kernel, only when the entries cover every declaration by its `entry_sha256`, each with
exactly the environment's counted kernels by name and binary; the kernels of two entries are never
put together. The run names the entries and kernel results it reused. The run is sealed and
recorded with its verification and log entry in the transaction that ends the check. Until the
journal of decision 5 exists, the requester's answer is that end. No advisory kernel runs yet: the
run has a step `advisory:none` that faults and does not count, and the attestation's
`export_check.advisory` is `none`.

**Fences.** Every write of a started check is made under its job's claim, which must still hold
an unexpired lease; the worker renews it every third of the lease while the check runs. A worker
whose lease ran out writes nothing, and the next claim starts the check again with a run of its
own and abandons the earlier one. No kernel pod is made once the lease may have run out.

**Metrics.** On the worker:

- `qed_export_check_seconds` (by path and outcome; its p95 is the latency of a check, from its
  claim to its end), `qed_export_check_counted_seconds` (by path: from the request to the counted
  result, every wait included, by the database's clock);
- `qed_export_checks_running` (by path) and `qed_export_checks_waiting` (by `wait`, `room` or
  `cap`, and path), read every 5 s;
- `qed_export_check_refusals_total{at="check", code}`, and on the site
  `qed_export_check_refusals_total{at="intake", code}`;
- `qed_export_check_room_waits_total`, `qed_export_check_queue_expired_total` (ended
  `in_flight_cap`), `qed_export_check_queue_moved_total` (deadlines moved on while the wait was for
  room), `qed_export_check_finalize_seconds` (a generic slot's `finalizeImport` after its lease),
  `qed_export_checks_total`, `qed_export_check_fallbacks_total` (by why),
  `qed_export_check_budget_short_total`, `qed_export_check_counted_backlog_seconds`,
  `qed_export_check_advisory_trimmed` and `qed_export_check_listening`.

**Production wiring.** Direct library checks are available for qualification. The worker checks
the mounted image against ADR 0058 and the operator's separate `QED_EXPORT_NAME_TABLES` pin
(operations.md). The name table must be immutable and mounted read-only for the worker's lifetime.
The worker verifies its SHA-256, then an analysis child checks its image, environment and Lean
build. A missing or mismatched table faults the check. The child has 512 MiB of address space,
5 s of CPU and 15 s of wall time, at most two at a time. In-process analysis cannot read a delta.

This path accepts modules and `statement` pairs against a library constant. The child's comparison
determines proof or disproof from the theorem's type. An unknown target is refused. A statement
mismatch fails the run without starting kernels or creating reusable entries. Recording entries
after a mismatch (ADR 0056, decision 3) still requires the registry adapter. Checks with registry
imports, statement entries, challenges or `same_name` are refused. The lane, registry,
identical-input cache and advisory adapters remain pending. The answer waits for the seal.
Keep `QED_EXPORT_CHECKS` unset.

## Attacks

`crates/qed-verify/tests/attacks.rs` runs every attack in a real sandbox with a real toolchain
(`QED_TEST_ENV`). Each must end non-pass, and each test names the reason it expects.
`QED_TEST_SANDBOX` (`bwrap` or `bwrap-userns`) names the sandbox the steps must get; the corpus then
fails when that sandbox does not start, instead of running its steps unconfined.

CI runs the corpus in the verify image (`scripts/qualify-environments.sh`). The corpus process runs
as user 65534 with no capabilities and no new privileges, as a production pod does, and puts each
step in a nested bubblewrap sandbox (`bwrap-userns`, [Pair groups](#pair-groups)). The test
`step_identity` prints both identities into the CI log. This harness sits outside the trust
boundary: it runs on GitHub's ephemeral runners, never in production, and no verdict comes from it.
Its container lifts Docker's seccomp and AppArmor profiles and its masked `/proc` paths, which
bubblewrap needs to make a user namespace and mount a fresh `/proc` there.

One attack runs without a sandbox. `n10_dependency_adds_false` has a fetch step, and a nested
sandbox gives a step no network: only the root `bwrap` sandbox adds one through `slirp4netns`. CI
runs `n10` as user 65534 with no capabilities and no network at all, so it checks the verdict and
not the containment of a fetch step. A production fetch step's network is the pod's, under its
network policy ([Kubernetes (production)](#kubernetes-production)).

- The 26 attacks written against the prototype (`a01`–`a18` with variants) and the 7 proofs of
  concept of its first review (`p1`–`p7`), plus the review's three scratch files.
- New attacks: `n01_prelude_forged_eq`, `n02_guillemet_name`, `n03_log_injection`, `n04_trust_compiler`,
  `n05_axiom_named_propext`, `n06_own_not`, `n07_universe_disproof`, `n08_writes_outside_build`,
  `n09_theorem_keyword_macro`, `n22_universe_swapped` (the statement with its two universes used the
  other way round), `n23_universe_diagonal` (the statement at `main.{u, u}`),
  `n24_universe_alike_names` and `n25_universe_undeclared_lookalike` (universe names that QED's two
  readers of an export spell differently, or that look declared), `n26_target_name_taken` (a
  declaration under the target's name, which must not switch off a counted comparator), the passing
  pairs `good_match` and `good_match_pair` (honest exports that have the target's name),
  `n20_exits_as_if_killed` (a wrong proof that ends its own build with
  exit status 139; it must fault, never pass), `n21_exits_0_early` (a wrong proof that ends its own
  build with exit status 0 before Lean writes its module; it must fault, never pass); the project
  attacks `n10_dependency_adds_false`,
  `n11_module_name_left_out`, `n12_split_module_parts`, `n13_shadows_environment_root`,
  `n14_parts_written_during_build`, `n15_root_written_during_build`,
  `n16_comparison_weaker_statement` (a solution module that states less than its challenge under the
  same name), `n17_project_directory_is_a_link`, `n18_constants_swapped`, `n19_name_twice`,
  `n27_redeclared_theorem` and `n28_theorem_over_axiom` (a module that declares a theorem again
  where its import has the same name, type and universe parameters as a theorem proved with `sorry`
  or as an axiom, stubbi/qed#176) (`tests/fixtures/projects`,
  each made a git repository on the environment's toolchain; `n13` and `n15` run in the test
  environment with two packages of its own, compiled by the test); and, at the unit level, a forged `Quot.sound` against the core check,
  duplicate names and forward references in an export, cycles of unsafe definitions, an attestation
  edited in the database, a broken chain, a forged witness signature and a witness run for another
  subject.

Results are in [engine-status.md](engine-status.md).

## What cannot be made secure here

- Local runs do not limit memory (see above). Production relies on pod limits.
- In the module-replay profile, library declarations rest on the environment's compiled modules. The
  toolchain's (`Init`, `Std`, `Lean`, `Lake`) rest on the Lean release. For an image QED takes as
  given, library constants rest on QED's own build of the pinned sources, which Lean's kernel
  checked at build time; QED's counted kernels do not check them again (ADR 0058). One kernel
  checked them, unless a pinned source or package option turned its check off
  (`debug.skipKernelTC`, or a metaprogram that adds a declaration with `addDeclWithoutChecking`);
  a recorded one-time scan of the pinned sources for those supports the build-time check, as a
  signal and not a proof (ADR 0058, built in a later change). The compiled files and the build
  that wrote them are trusted. In every other library environment a module-replay run is listed
  only when its attestation names a passing environment replay (ADR 0021, ADR 0048), which no run
  recorded since ADR 0058 does.
  The counted kernels read the run's compiled modules with Lean's reader, which does not validate
  them. `qed-modcheck` makes the kernels and importers bind
  each name to the same constant; the `fresh` input of the core environment takes no compiled file
  as given (ADR 0005).
- A kernel bug shared by every counted kernel would pass. The counted sets are six kernels on
  v4.36.0, five on v4.35.0 and four on v4.37.1, and two on v4.33.1 (Lean's kernel and lean4lean),
  which is weaker, and the attestation says so. A declaration that rests on an axiom outside the
  standard three has fewer: the con kernels decline it. On v4.37.1 such a conditional listing rests
  on Lean's own kernel and one that is not Lean's own, nanoda 0.4.31. On v4.35.0 it would rest on
  lean4lean `b3ad4b3` alone besides Lean's own, and since both read the export with lean4export's
  parser, it is not listed there ([Readers](#readers)). On v4.33.1 every listing rests on Lean's
  kernel and lean4lean, which read the run's compiled modules with one reader.
