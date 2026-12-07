# 0005: The kernels load only compiled modules QED built

Status: proposed, 3 Dec 2026. Amended the same day after SEC3-01 and SEC3-02 (decisions 5 and 6).
Amended by ADR 0021: a library image's modules are not yet checked by any environment replay, so
runs that take them as given are not listed. Amended by ADR 0022: the counted v4.33.1 kernels run as
QED's builds of `leanchecker` and lean4lean, which find modules without listing the search path.

## Context

On Lean v4.33.1 the counted kernels (Lean v4.33.1's `leanchecker` and lean4lean `61ff34d`) replay
compiled modules: each module's own declarations are checked on top of its imports, which are loaded
as Lean's import loads them and are not checked again. Three times a submission got `False` and
`1 = 2` listed as verified on v4.33.1, each time through a compiled file the submission controlled:

- SEC-01 (round 1): modules of a fetched package, or with a name QED could not pass on, were on
  `LEAN_PATH` and never replayed.
- SEC2-01 (round 2): a module in three parts. Lean's import reads the first part when it says it is
  not a module-system file; `leanchecker` and lean4lean replay the last part they find. The first
  part held `Fake.bad : False`, the last did not.
- SEC2-02 (round 2): the run's library came first on `LEAN_PATH`, so a run module `Base` replaced the
  environment's `Base` for every import, the environment's own modules included. Their theorems were
  checked against the real `Base`.

Twice more it went through the table inside one module, which the rules below left open (round 3):

- SEC3-01: a module whose list of names and list of constants disagree. The kernels' replay
  (`replayFromImports` in v4.33.1's `LeanChecker.lean`, and lean4lean `61ff34d`) keys its map by
  `constNames[i]`, holds `constants[i]`, and checks each constant under the constant's own name.
  Lean's import (`finalizeImport`) binds the name `constNames[i]` to `constants[i]`. With
  `Fake.b := True` and `Fake.a := ¬Fake.b` swapped in the constant list, the kernels checked two
  harmless definitions, while every importer saw `Fake.b ≡ ¬Fake.b`, from which `False` follows.
- SEC3-02: a name twice in one module, first as a theorem `Fake.bad : False := True.intro`, then as
  an axiom of the same type. The kernels keep the last entry of a name and accept the axiom. Lean's
  import keeps the first, a theorem, so the export showed no axiom.

The export profile of v4.36 and later was not affected: its kernels check every declaration of the
export, which Lean's own import produced, from scratch.

### Whole-environment replay on v4.33.1 (evaluated; adopted for the core environment)

The class would go away if the counted kernels checked everything they rely on from scratch, as the
v4.36 kernels do from an export.

- Neither counted kernel reads an export. v4.33.1's `leanchecker` has no `--from-export`
  (`LeanChecker.lean` of the toolchain), and lean4lean `61ff34d` has no export reader (`Main.lean`).
  The v4.36 export kernels read v4.33.1 exports but are no sound judge of them: their built-ins
  follow v4.36's definitions, lean4lean v4.36 rejects the v4.33.1 `Init` export and nanoda panics
  (docs/verification.md, "Lean v4.33.1").
- Both have `--fresh M`: import `M` with Lean's own `importModules` (private level, no environment
  extensions, so no code of the run) and replay every constant it loaded into an empty
  environment. That checks what importers load, whatever the files are, and would remove the trust
  in module files. It takes a single module, so a run would need a root module that imports the
  run's modules, written by a tool QED trusts.
- Measured here (2 shared vCPU), on a module that imports only `Init`: `leanchecker --fresh` 65 s
  CPU (1 min 55 s wall); `lean4lean --fresh` 94 s CPU (2 min 1 s wall), 63,937 declarations. The cost
  grows with the whole import closure, not with the run: a project that imports `Lean` replays
  `Lean` too, and one that imports Mathlib replays Mathlib, in every run and by both kernels.
  On a module that imports `Lean` (195,376 declarations): `leanchecker --fresh` 124 s CPU
  (4 min 36 s wall), `lean4lean --fresh` 178 s CPU (5 min 24 s wall).
  docs/engine-status.md measured 0.9 s CPU per module for `leanchecker` on `Mathlib.Logic`, and
  lean4lean above 5.5 GB on 57 modules. Not measured with Mathlib (it was not downloaded).

So the two counted kernels can do whole-closure replay on v4.33.1, but not from an export, and not
within a step's limits for the catalogue's Mathlib environment. It is the way to remove the trust in
module files if the measurements on the qed-lean node show it fits, or for a core-only environment.

## Decision

The kernels load only compiled modules QED built from source in the run, or the environment's own:

1. **Nothing compiled comes in.** A checkout that holds a compiled Lean file (`.olean`, `.olean.*`,
   `.ilean`, `.ir`, `.ir.*`), a Lake trace, a native library or object, or a `.lake` or
   `lake-packages` directory is refused before the build. After the dependency fetch, which runs the
   packages' lakefiles with write access to the checkout, the checkout and every fetched package
   are scanned again; Lake's lakefile cache (`.lake/config`) is the one thing allowed, since it
   configures the build and is never on a module path. A package the environment links must still
   be the link to the environment's directory.
2. **Fetched packages are built from source.** No build cache is fetched (`lake exe cache get` is
   gone). Environment images are built from source too, so that only modules QED built are ever
   prebuilt.
3. **Module names are unambiguous.** The environment's libraries come first on `LEAN_PATH`. A run
   module whose root is `Init`, `Std`, `Lean`, `Lake`, a declared root of the environment, or the
   name of any module file or directory at the top of an environment library faults the run, and so
   does a root that two libraries of the run share. Pairs use the same set of roots. A package the
   environment provides at another revision is refused before the fetch.
4. **One part per module where module kernels count.** A run module with an `.olean.server`,
   `.olean.private`, `.ir` or `.ir.sig` part faults the run in a profile whose counted kernels
   replay modules, until both read parts as Lean's import does.

5. **Every module's names and constants agree.** Where counted kernels read modules, the counted
   step `check:modules` runs QED's `qed-modcheck`, built with `qed-export` for each toolchain. It
   reads every part of each run module with Lean's own reader and refuses a module whose two lists
   differ in length, disagree on a name (`constants[i].name ≠ constNames[i]`), or hold a name
   twice. It runs after the build and before the export, so the kernels and every importer read the
   same table. `qed-export` checks the modules it exports the same way, as a second line, in every
   profile. An environment whose counted kernels read modules and that has no `qed-modcheck`
   faults every run.
6. **Whole-closure replay where it fits.** A kernel's input may be `fresh`: `qed-modcheck --root`
   writes a module `QedRoot` that imports the run's modules, and the kernel replays everything
   Lean's import loads for it into an empty environment (`leanchecker --fresh QedRoot`). What the
   kernels check is then what importers load, whatever the files hold. The core v4.33.1 environment
   uses it for both counted kernels. The Mathlib environment keeps module replay with decision 5,
   since `--fresh` would replay Mathlib in every run and was not measured there. No run module may
   be named `QedRoot`.

Every module of the run is still replayed (round 1). The export parser refuses a reference to a
constant the export does not declare. That check does not catch SEC3-01: the export declares every
name it refers to, only with the constant the import bound to it.

## Consequences

- SEC-01, SEC2-01 and SEC2-02 are attacks `n10` to `n15` of the corpus, SEC3-01 and SEC3-02 are
  `n18_constants_swapped` and `n19_name_twice`. Each is refused on both toolchains, by the rule that
  stops it first; the rules overlap, so removing one leaves the others.
- What remains trusted in the module-replay profile: the environment's modules (checked once by the
  environment replay, and built from source), and Lean's reader of compiled files, which does not
  validate them. A run's build can still write any file into its own library. Each such module is
  read by `qed-modcheck`, the counted kernels and every importer with the same reader, and after
  decision 5 they bind each name to the same constant. With `fresh` input the kernels check what
  the import loaded, so no compiled file is taken as given, the toolchain's included.
- In the core v4.33.1 environment each counted kernel spends 65 s to 178 s of CPU (2 to 5.5 minutes
  of wall time) per run, growing with what the run imports (measured above).
- Projects that commit `.lake`, that use the module system on v4.33.1, or that pin an environment
  package at another revision fault with a reason that says so.
- A project whose packages are not in an environment builds them from source within the step's
  time limit. One that fetches Mathlib at a revision no environment has faults at that limit.
- The catalogue's `v4.33.1-mathlib-0df444a3` environment was built with Mathlib's cache. It must be
  rebuilt from source before it serves runs.
- The export step also exports and describes the fetched packages' modules, so that the statement
  text can tell their constants from the environment's (docs/verification.md, "Statement text").
