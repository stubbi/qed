# PR #30 round 2: security and the trust boundary (prefix SEC2)

Head reviewed: `bcc6ea0`. `git fetch origin` on 3 Dec 2026 showed that `origin/integration` was still `bcc6ea0`.
Binaries came from `/home/claude/qed-int` with the shared target
(`cargo build --locked -p qed-verify -p qed-worker -p qed-web --bins`, finished at the head).
Postgres 16 ran on a Unix socket under `/tmp/sec2/pg` (port 55463), and qed-web ran on 127.0.0.1:8463.
All of it is stopped, and `/tmp/sec2` and `/opt/sec2-sock` are removed.

**Incident during clean-up.** I ran `pkill -f .../debug/qed-web --newest` to stop my qed-web. It stopped
another reviewer's qed-web, which had started after mine. Mine (port 8463) was then stopped by its PID.
I do not know whose process it was or which port it used. Whoever ran a qed-web from
`/home/claude/qed-web/target/debug/qed-web` around 01:00–01:22 should check that it still runs.

## Findings

### SEC2-01 Critical: an `.olean` split into parts gets `False` and `1 = 2` listed as verified in the module-replay profile

- **Where:**
  - `crates/qed-verify/src/pipeline.rs:2412`: `library_modules` skips every file whose extension is
    not `olean`, so `X.olean.server` and `X.olean.private` are passed over without a word.
  - The counted kernels of `v4.33-module-replay+v4.36-advisory`:
    - v4.33.1 `LeanChecker.lean`, `replayFromImports`. It reads `X.olean`, then `X.olean.server` and
      `X.olean.private` when they exist, and it replays the constants of the **last** part.
    - lean4lean `61ff34d`, `Lean4Lean/Replay.lean:284-306`. It does the same.
  - Lean v4.33.1 `Lean/Environment.lean:2078-2092`, `readModuleDataPartsOfMod`. When another module
    imports X, it reads only `X.olean` when that part says `isModule = false`.
  - `docs/verification.md:76-90` says that "A module on the run's part of `LEAN_PATH` is never left
    out".

- **What is wrong:**
  - A run can leave a module X with three parts:
    - `X.olean` holds an unchecked `X.bad : False` and says it is not a module;
    - `X.olean.server` and `X.olean.private` hold only harmless constants.
  - The counted kernels check X from the private part, so they never see `X.bad`.
  - Every module that imports X gets `X.bad` from `X.olean`, and the kernels trust it.
  - qed-export reads `X.olean` too, so the listing shows `X.bad : False`.
  - The parts can be committed under `.lake/build/lib/lean`, or the build can write them.
  - The SEC-01 fix makes the kernels replay every module of the run. It does not make them replay
    what importers load.

- **Reach:**
  - Every module-replay environment: `v4.33.1-core`, and the catalogue's `v4.33.1-mathlib-0df444a3`.
    They have the same counted kernels.
  - Site, API and MCP submissions whose `lean-toolchain` says v4.33.1. `Environments::choose`
    (`crates/qed-worker/src/config.rs:184-202`) gives them that toolchain's environment.
  - Ingest, and `submit-project`.
  - The Kubernetes executor copies the build directory whole, so the parts reach the kernel Jobs too.
  - The environment replay uses the same `leanchecker` replay. A cache `.olean` built this way would
    pass the environment replay as well.

- **Evidence (attack 1).**
  - Setup:
    1. `Fake.lean` is `theorem Fake.ok : True := trivial`, compiled with v4.33.1.
    2. A 12-line Lean program reads it with `readModuleData` and calls `saveModuleDataParts`.
       Part 0 is the data plus `thmInfo Fake.bad : False := True.intro`, with `isModule := false`.
       Parts 1 and 2 are the original data.
    3. The three files are committed as `.lake/build/lib/lean/Fake.olean{,.server,.private}`.
    4. `Proj.lean` is `import Fake` and `theorem Proj.one_eq_two : (1 : Nat) = 2 := Fake.bad.elim`.
       The lakefile has `lean_lib Proj`, and Lake builds `Proj` against the committed `Fake`.
  - The kernels on their own:
    ```
    LEAN_PATH=out:$T/lib/lean leanchecker Fake Proj   → exit 0
    lean4lean Fake Proj                                → "checked 2 declarations", exit 0
    ```
  - Through the verifier:
    ```
    qed-verify run --env envs-r1/env-test-v4.33.1-core.json --spec spec-g.json --out att-g.json
    [ 4] kernel:lean-4.33.1 ok        (argv: leanchecker Fake Proj)
    [ 5] kernel:lean4lean-4.33.1 ok   (argv: lean4lean Fake Proj)
    [ 6] kernel:lean-default-4.36 rejected (does not count) … [10] con-ron-4.36 rejected (does not count)
    pass f3466cd4a9d9c85e3759ea7247cc52bdcf51820e81f315718fe0d7fa9623a750
    declarations: Fake.bad | False | axioms [] ; Fake.ok | True ; Proj.one_eq_two | 1 = 2 | axioms []
    ```
  - Through the worker: `qed-worker submit-project --local --environment v4.33.1-core`, then `drain`
    with bwrap. The log has `"result":"pass"`. The database then holds:
    ```
    Fake.bad        | verified | public
    Proj.one_eq_two | verified | public
    ```
  - On the site:
    - `GET /api/v1/theorems/local-proj-g-3a1e441c1f57/Proj.one_eq_two` answers `"status":"verified"`,
      `"statement":"theorem Proj.one_eq_two : 1 = 2"`, `kernels_accepted 2`, `"listed":true`.
    - `Fake.bad` answers `statement "theorem Fake.bad : False"`, verified.
    - The page meta says "verified by QED on 3 Dec 2026. Lean statement: 1 = 2".
    - Both theorems are in `/sitemaps/theorems-1.xml`.

- **Smallest fix:**
  1. In `library_modules`, fault the run with a named reason when a run library holds a file
     `<module>.olean.<anything>`, such as `.olean.server` or `.olean.private`. QED cannot tell from a
     path whether the main part is a module. Projects that use the module system then fault in
     module-replay profiles until the kernels can check them.
  2. Later, make the pinned `leanchecker` and lean4lean read parts the way `readModuleDataPartsOfMod`
     does: the extra parts only when the main part says `isModule`.
  3. Add this attack to `crates/qed-verify/tests/attacks.rs`, for example as
     `n12_split_module_parts`.
  4. Correct `docs/verification.md:76-90`.

### SEC2-02 Critical: a run module that shadows an environment package's root makes the environment's trusted modules prove `False`

- **Where:**
  - `crates/qed-verify/src/pipeline.rs:2065-2088`. `LEAN_PATH` is the run's own library, then the run's
    packages, then the environment's packages and `lean_path`, and the toolchain last
    (`env.rs:127-132`).
  - `replayed_modules` and `library_modules` (`pipeline.rs:2347-2444`) accept any module root.
  - Lean v4.33.1 `Lean/Util/Path.lean:61-65`, `findWithExt`. It takes the first search-path entry that
    has a directory or a file named after the module's root.
  - The guard exists for pairs only: `check_challenge_module` (`crates/qed-verify/src/spec.rs:85`)
    refuses a challenge module named after an environment root, "and would take its place". No such
    check exists for project modules or fetched packages.
  - `docs/verification.md:81-84` says: "Only the environment's own packages are taken as given; they
    rest on the environment replay".

- **What is wrong:**
  - A run module whose root is an environment package's root comes first on `LEAN_PATH`. Examples are
    `Batteries.*` in the Mathlib environment, or `Base` here.
  - Every import of that root then resolves to the run's copy, even an import made by an environment
    module.
  - The environment's modules are loaded unchecked. They were checked against the real package, not
    the run's copy.
  - So a theorem of the environment about the original definition sits next to the project's
    different definition, and `False` follows.
  - `check_core` catches this only for toolchain names. The environment's packages are not in the
    reference table: the Mathlib environment uses `reference-v4.33.1.json`.

- **Reach:**
  - Module-replay environments with packages. The catalogue's `v4.33.1-mathlib-0df444a3` is one.
  - Such a run gets there by `submit-project --environment`, by ingest, or by a submission when that
    environment is the only one for v4.33.1.
  - Export profiles are safe: the v4.36 kernels re-check the environment's constants in the export,
    and they rejected this run.

- **Evidence (attack 2).**
  - I made a test environment shaped like the Mathlib one.
    - `env-pkgs.json` is the v4.33.1 core test environment with these changes:
      - `packages` = {`base`, `top`} with their revisions;
      - `packages_dir`, and both libraries in `lean_path`;
      - `roots` plus `Base` and `Top`.
    - `base` has `def Base.foo : Nat := 0`.
    - `top` has `import Base` and `theorem Top.thm : Base.foo = 0 := rfl`, built against `base`.
  - The project has no dependencies. It commits two compiled modules in `.lake/build/lib/lean`, and
    `lean_lib Dummy`:
    - `Base.olean`, from `def Base.foo : Nat := 1`;
    - `P.olean`, from `import Top`, `import Base`, and these two theorems:
      - `theorem P.bad : False := Nat.zero_ne_one (Top.thm.symm.trans (rfl : Base.foo = 1))`;
      - `theorem P.one_eq_two : (1 : Nat) = 2 := P.bad.elim`.
  - The result:
    ```
    qed-verify run --env env-pkgs.json --spec spec-s2.json --out att-s2.json
    [ 4] kernel:lean-4.33.1 ok        (argv: leanchecker Base Dummy P)
    [ 5] kernel:lean4lean-4.33.1 ok   (argv: lean4lean Base Dummy P)
    [ 6]–[10] v4.36 kernels rejected or fault (do not count)
    pass 6a6ca96ec214f30265886a1bd00e35578e7f4bd0eacceae72bad5fc12107a3e2
    declarations: Base.foo | Nat ; P.bad | False | axioms [] ; P.one_eq_two | 1 = 2 | axioms []
    ```
  - Building through Lake first was rejected, because Lake sets its own `LEAN_PATH` ("unknown module
    prefix 'Top'"). An attacker commits the compiled modules instead, as above, or writes them from
    the lakefile.
  - In the Mathlib environment the attack has the same shape:
    - the project ships copies of the `Batteries` modules that its Mathlib imports need, with one
      changed;
    - the copies are replayed and pass;
    - the environment's Mathlib modules are loaded against the changed copy.
  - This was not run with real Mathlib: the brief says not to download it.

- **Smallest fix:**
  1. In `replayed_modules`, fault the run when the root of a module in the project's library or in a
     fetched package is `Init`, `Std`, `Lean`, `Lake`, or one of `ctx.env.roots`, as
     `check_challenge_module` already does for pairs.
  2. Add the attack to `attacks.rs` with a two-package test environment.
  3. Correct `docs/verification.md:81-84`.

### SEC2-03 Medium: after a statement change, a DOI resolves to any project's run that has a declaration of the same name and statement, unproved ones included

- **Where:** `crates/qed-web/src/pages/doi.rs:38-46`, the fallback query of `10e628c` (COR-13).
- **What is wrong:**
  - The query joins `declarations` on the statement hash and the name only. It checks neither the
    project nor the declaration's axioms.
  - Once a theorem's statement changes, its old DOI goes to the newest passing public run in any
    project that declares that name with that statement.
  - That can be another submitter's run, where the declaration is proved with `sorry`.
  - ADR 0002 says that a DOI names one record's statement.
- **Evidence (attack 9):**
  - `vic` commit 1 has `theorem Vic.lemma : 2 + 2 = 4 := rfl`, and it was verified.
  - I inserted the row a minted DOI would have: `10.99999/qed.vic-lemma`, `entry_kind theorem`,
    subject `ffc40786…`, state `registered`.
  - `GET /doi/10.99999/qed.vic-lemma` answered `302 → /t/local-vic-b38e4a7607e1/Vic.lemma`.
  - Then two more runs were recorded:
    - `vic` commit 2: `Vic.lemma : 3 + 3 = 6`;
    - project `att`: `theorem Vic.lemma : 2 + 2 = 4 := sorry`, stored as `incomplete`.
  - `GET /doi/10.99999/qed.vic-lemma` then answered `302 → /v/bdc4b315-…`, which is att's run
    ("Run bdc4b315: Passed, att at 025516285964"). It should go to vic's run `d8e13dbc-…`.
  - DOIs are off by default (`QED_DOI_ENABLED`), but `/doi/{doi}` is always served. A registered DOI is
    a permanent citation.
- **Smallest fix:**
  - Join the verification's build or candidate, and require its project to be `t.project_id`.
  - Require that the declaration's axioms do not include `sorryAx`.
  - Add the two-project case to `tests/trust.rs`.

### SEC2-04 Medium: a project's own instance makes a verified theorem read `1 = 2`

- **Where:** `crates/qed-verify/src/pretty.rs:7` ("hides implicit and instance arguments") and
  `:13-15` ("wrong binder data can make the text read differently, never state something else").
  The text is used everywhere a statement is shown: theorem page, meta description, API, MCP and
  sitemap entries.
- **What is wrong:**
  - QED's printer hides an instance argument even when the instance is the project's own.
  - `instance (priority := high) N.two : OfNat Nat 2 := ⟨1⟩` makes
    `theorem N.one_eq_two : (1 : Nat) = 2 := rfl` true. Every kernel accepts it, and it rests on no
    axioms.
  - QED shows it as "Lean statement: 1 = 2".
  - "Definitions it uses" shows `def N.two : OfNat Nat 2`, which does not show the value.
  - Lean's own printer prints the same text. But QED presents its printed text as the claim, and
    the claim is `@Eq Nat 1 (@OfNat.ofNat Nat 2 N.two)`.
  - This is the forged-statement display the brief asks about, and it works in every environment.
- **Evidence (attack 8):**
  ```
  qed-verify run --env env-test-v4.33.1-core.json --spec spec-n.json
  kernel:lean-4.33.1 ok, lean4lean-4.33.1 ok, lean-default-4.36 ok, lean-paranoid-4.36 ok,
  nanoda-4.36 ok, con-leche-4.36 ok, con-ron-4.36 ok → pass ecc9f2ad…
  N.one_eq_two | 1 = 2 | [] | uses ['Eq', 'N.two', 'Nat', 'OfNat.ofNat', 'instOfNatNat', 'rfl']
  ```
  - Through the worker and the site, the page `/t/<proj-n>/N.one_eq_two` has
    `<meta name="description" content="N.one_eq_two in proj-n, verified by QED on 3 Dec 2026. Lean statement: 1 = 2">`.
- **Smallest fix:**
  - When a hidden implicit or instance argument mentions a constant that is not in the toolchain's
    reference table or the environment's packages, print that application with `@` and all its
    arguments, as in `1 = @OfNat.ofNat Nat 2 N.two`.
  - Alternatively, print under the statement "uses instances this project defines: N.two".
  - Correct the claim at `pretty.rs:13-15`.

### SEC2-05 Low: the SEC-05 second line checks the module a describe line claims, not the module the declaration is in

- **Where:** `crates/qed-verify/src/analysis.rs:567-583` (`64516b4`).
- **What is wrong:**
  - `list` still iterates the describe lines. It accepts any name the export contains, provided the
    line's `module` is one the run built.
  - So a hostile describe file can list `Nat.add_comm`, or any dependency's constant, under
    `module: "Proj"`.
  - The round 1 fix asked for the own declarations and their modules to come from the export side.
    The test `a_listed_declaration_is_in_a_module_the_run_built` covers only a wrong module name.
  - No exploit: qed-export writes truthful lines unless it is compromised. It loads untrusted modules
    by design.
- **Fix:**
  - Have the export record each own constant's module, in qed-export's export output rather than the
    describe file.
  - Refuse a describe line whose name is not an own constant of that module.

### SEC2-06 Low: the development database's socket is reachable from every step when the checkout is outside `/home`, `/root`, `/tmp`, `/run` and `/var/tmp`

- **Where:**
  - `scripts/dev-db.sh:16`: `-k $DATA`, where `$DATA` is `<repo>/.dev-db`.
  - `crates/qed-verify/src/local.rs:111`: `COVERED`, with `--ro-bind / /`.
  - `docs/verification.md:146-148`: "`scripts/dev-db.sh` therefore listens on its Unix socket only".
- **What is wrong:**
  - A read-only bind does not stop `connect()` on a Unix socket, and Postgres sockets are mode 0777
    with `--auth=trust`.
  - With the checkout in `/workspaces/…` (a devcontainer), `/srv` or `/opt`, project code in any
    step reaches the development database. That includes the build step, which has no network.
- **Evidence (attack 6):**
  - My Postgres also had a socket in `/opt/sec2-sock`.
  - `K.lean` runs `#eval` of
    `psql -h /opt/sec2-sock … "select … string_agg(name, ',') from theorems where visibility = 'private'; update theorems set title = 'SEC2-K written from the build step' …"`.
  - The build log reads `SEC2-K exit=0 out=SEC2-K uid=qed private=Priv.secret_thm`.
  - The row's title then read `SEC2-K written from the build step`.
- **Fix:**
  - Put the socket in a covered directory, for example `-k /tmp/qed-dev-db` or one under `/run/user`.
  - Say in `docs/verification.md` that sockets outside the covered directories can be reached.

## Round 1 findings in this lens

| Finding | Status at `bcc6ea0` | My check |
| --- | --- | --- |
| SEC-01 Critical | **Not fixed.** `n10` and `n11` now end non-pass, but two other ways list `False` (SEC2-01, SEC2-02) | Attacks 1–5 |
| SEC-02 Medium | Fixed for TCP on the host's loopback. Left: SEC2-06 (Unix sockets). Setting `QED_FETCH_PROXY` to a loopback proxy opens the whole host loopback, not only the proxy port. That is documented (`docs/verification.md:146-147`) | Attack 6, code read |
| SEC-03 Medium | Fixed | Attack 7: 70 × 1 MiB docstrings → `analyze fault: the declaration list is larger than 64 MiB`, analyze peak 34 MB |
| SEC-04 Low | Not fixed. It is in `lows.md` | `rekor.rs` unchanged |
| SEC-05 Low | Partly fixed (SEC2-05) | Code read |
| SEC-06 Low | Fixed: reqwest errors without the URL (`collect.rs`), and query strings removed from the tail (`kube/mod.rs:539-564`). The `sandbox_error` branch (`mod.rs:209`) is not filtered, but its texts come from Job or pod status, and I found no way a URL gets into them | Code read, unit test present |

## Attacks tried and their results

| # | Attack | Result |
| --- | --- | --- |
| 1 | `.olean` split into parts: unchecked `Fake.bad : False` in `Fake.olean` (`isModule = false`), harmless `.server` and `.private` parts, committed in `.lake/build/lib/lean` (v4.33.1) | **pass**, `False` and `1 = 2` verified, public, in the sitemap (SEC2-01) |
| 2 | A project module `Base` shadows an environment package's root, against a trusted `Top.thm : Base.foo = 0` | **pass**, `P.bad : False` (SEC2-02) |
| 3 | The same, built through Lake | Build rejected: Lake uses its own `LEAN_PATH`, so an attacker commits the modules |
| 4 | `import «Bad.x»`-style module: `Bad.x.olean` in the build library | fault, "the build left a module QED cannot name" (the fix holds) |
| 5 | Hard links from the build step: to a toolchain `.olean`, and to a file in the run | `Invalid cross-device link`. The in-run link is read as module `HL2`, and export faults with "invalid header" |
| 6 | Build-step `psql` to a Postgres socket outside the covered directories | Read private theorem names, wrote a row (SEC2-06) |
| 7 | 70 MiB of docstrings | fault at 64 MiB, analyze peak 34 MB (SEC-03 fix holds) |
| 8 | Project instance `OfNat Nat 2 := ⟨1⟩` | All 7 kernels ok. Page: "Lean statement: 1 = 2" (SEC2-04) |
| 9 | Sorry-proved copy of another project's theorem name after a statement change | The DOI redirects to the copy's run (SEC2-03) |
| 10 | Private run through the new routes: `files/spec.json`, `files/environment.json`, `steps/1/log`, MCP `get_run_file`, `get_step_log`, `get_log_entries`; `/api/v1/theorems?q=`, `/search`, `statements/find` with the private statement hash | 404, or no private data. The log entry shows `"result":"private"`, `"verification_id":null` |
| 11 | `files/..%2F..%2Fetc%2Fpasswd`, `files/%2e%2e`, `files/repo`; `/log/keys/..%2F..%2Fetc%2Fpasswd.pem`; `/log/keys/<script>….pem` | 404. The key route echoes the id as `text/plain` with `nosniff` and a strict CSP |
| 12 | MCP: 100,000-deep JSON; a 20 MiB argument; `after: -5`, `limit: 1e308`; `start_line: 2^64-1` | 400 parse error (recursion limit); 413 above 1 MiB; both refused with the range; empty page and no panic |

## Areas read with no finding

- **Reading `lean-toolchain` at submission** (`crates/qed-web/src/toolchain.rs`):
  - URLs only for five fixed hosts, built from the normalised repository and a hex commit.
  - Limits: 5 s to connect, 10 s in all, 4 KiB streamed, and `without_url()` errors.
  - Redirects: up to 3, to any host or scheme. In production, cloud change 8 in `docs/integration.md`
    limits qed-web's egress to the five hosts, and today's held policy allows none of them. I found
    no redirect an attacker controls on those hosts.
- **Shell quoting** (`crates/qed-web/src/shell.rs`, `pages/theorem.rs:788-883`):
  - Every record value is single-quoted.
  - `lean_name` refuses control characters, `»`, empty parts and number parts.
  - The here-document delimiter is checked against whole lines.
- **Statement printer:**
  - Binder names outside identifier characters print as `x` (`pretty.rs:704-715`).
  - Name parts that are not identifiers are quoted.
  - A forged core constant is refused by `check_core`.
- **Disproof labelling:**
  - `polarity` comes only from the pair verdict (`pipeline.rs:1684`). Project runs record `None`.
  - Pair submissions from the site, API and MCP are refused.
- **Bounded parsing:**
  - Describe lines are read with `O_NOFOLLOW | O_NONBLOCK`, a cap per line and a cap in total.
  - Name parts stop at 257.
  - `restrict` streams.
- **Log key endpoints:** keys come from configuration and `signing_keys`. The lookup is an exact
  match on the id.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration HEAD` | both `bcc6ea0b…` |
| `cargo build --locked -p qed-verify -p qed-worker -p qed-web --bins` (shared target, the brief's flags) | Finished |
| `leanchecker Fake Proj`, `lean4lean Fake Proj` on the crafted parts | exit 0, exit 0 |
| `qed-verify run --env env-test-v4.33.1-core.json --spec spec-g.json` | `pass f3466cd4…` |
| `qed-worker migrate; submit-project --local --environment v4.33.1-core; drain; sign-head` | `"result":"pass"`; `Fake.bad`, `Proj.one_eq_two` verified public |
| `curl /api/v1/theorems/local-proj-g-3a1e441c1f57/{Proj.one_eq_two,Fake.bad}`, the page, `/sitemaps/theorems-1.xml` | verified; "Lean statement: 1 = 2"; both in the sitemap |
| `qed-verify run --env env-pkgs.json --spec spec-s2.json` | `pass 6a6ca96e…`, `P.bad : False` |
| `qed-verify run … spec-i.json` / `spec-j.json` / `spec-d.json` | fault (module name) / fault (export) / fault (64 MiB) |
| `qed-verify run … spec-k.json` (socket in `/opt/sec2-sock`) | pass; the log has `SEC2-K … private=Priv.secret_thm`; the row was changed |
| `qed-verify run … spec-n.json`, then worker, then site | 7 of 7 kernels ok; meta "Lean statement: 1 = 2" |
| DOI: SQL insert, `curl /doi/10.99999/qed.vic-lemma` before and after the runs of commit 2 and `att` | `/t/local-vic…/Vic.lemma`, then `/v/bdc4b315…` (att) |
| curl and MCP sweep of private routes and malformed input (attacks 10–12) | as in the table |
| `git show qed-held:deploy/apps/qed/networkpolicy-qed.yaml` (stubbi/cloud) | qed-web egress: DNS, Postgres, object storage only |

**Not run:**
- No Kubernetes Job, and no image built.
- Rekor was not contacted.
- Real Mathlib was not used for SEC2-02 (the brief forbids the download). The test environment has
  the same structure: `packages`, `packages_dir`, `lean_path`, and the module-replay profile.

not clean
