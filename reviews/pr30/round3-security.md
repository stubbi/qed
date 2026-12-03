# PR #30 round 3: security and soundness (prefix SEC3)

Head reviewed: `b1165bc`. `git fetch origin` on 3 Dec 2026 showed that `origin/integration` was still
`b1165bc3e76454726594177a93d5fc582ac812ce`. CI for this head: run 47022373329, `completed success`.

Binaries came from `/home/claude/qed-int` with the shared target and the brief's flags
(`cargo build --locked -p qed-verify -p qed-worker -p qed-web --bins`). I copied the three binaries
to `/tmp/sec3/bin`, so that other reviewers' builds would not change them under me.
- Postgres 16 ran on a Unix socket under `/tmp/sec3/pg` (port 55411).
- qed-web ran on 127.0.0.1:8411.
- All of it is stopped, and `/tmp/sec3` and `/var/tmp/sec3-repos` are removed.

The lead's note about `rm -rf /var/tmp/qed-run-*`:
- The two attacks below passed. They did not fault, so that clean-up cannot explain them.
- The one run that faulted (the quot variant) I ran again afterwards. It gave the same fault and the
  same reason.

## Findings

### SEC3-01 Critical: swapping two constants inside one module lists `False` and `1 = 2` as verified on v4.33.1

- **Where:**
  - v4.33.1 `src/lean/LeanChecker.lean:31-32` (`replayFromImports`). The replay map is keyed by
    `constNames[i]` and holds `constants[i]`.
  - `src/lean/Lean/Replay.lean:83-99`. Each constant goes to the kernel under its own name
    (`Declaration.defnDecl info`).
  - lean4lean `61ff34d` does the same: `Lean4Lean/Replay.lean:304` and `:188-190`.
  - Lean's import, `src/lean/Lean/Environment.lean:2334-2335` (`finalizeImport`), maps
    `constNames[i]` to `constants[i]`. Nothing checks that `constants[i].name == constNames[i]`.
  - `docs/decisions/0005-modules-qed-built.md:73-75` claims that "the export parser still refuses a
    reference to a constant the export does not declare, so a name that importers map to another
    declaration never reaches a listing".
  - `docs/decisions/0005-modules-qed-built.md:83-85` and `docs/verification.md:428-430` claim that
    each module is replayed "with the same reader" and is "read the way every import reads it".
- **What is wrong:**
  - The module-replay kernels and Lean's import read the same file but build different constant
    tables from it.
  - Take `Fake` with `def Fake.b : Prop := True` and `def Fake.a : Prop := ¬ Fake.b`. Keep
    `constNames = [Fake.b, Fake.a]` and swap the two entries of `constants`.
  - The replay checks `Fake.b := True` and `Fake.a := ¬ Fake.b`, both under their own names. Both
    are fine.
  - Every importer maps the name `Fake.b` to the constant whose value is `¬ Fake.b`. So
    `Fake.b ≡ ¬ Fake.b` there, and `(fun h : Fake.b => h h) (fun h : Fake.b => h h) : False`
    type-checks.
  - qed-export writes each constant under its own name. The export therefore declares every name
    it refers to (`Fake.b := True`, `Fake.a := ¬ Fake.b`). The parser's "does not declare" check
    passes, and the export axiom walk finds no axiom.
  - ADR 0005's rules are all kept:
    - nothing compiled is committed;
    - module names are unambiguous;
    - every module has one part.
    The build writes the crafted module into its own library, which the ADR allows ("A run's build
    can still write any file into its own library").
- **Reach:**
  - Every module-replay environment (`v4.33-module-replay+v4.36-advisory`): v4.33.1 core and the
    catalogue's `v4.33.1-mathlib-0df444a3`.
  - Site, API and MCP submissions whose `lean-toolchain` is v4.33.1 (`Environments::choose`), ingest,
    and `submit-project`. The local and Kubernetes executors are the same here: the kernels read the
    module the build wrote.
  - The v4.36 export profile is not affected. There the kernels check the export from scratch: the
    same project on v4.36.0 ends `fail kernel:lean-default`.
- **Evidence (attack "swap"):**
  - The repository holds only sources: `hidden/Fake.lean` as above, `hidden/P.lean` and
    `Writer.lean`. `hidden/P.lean` has `import Fake`,
    `theorem P.bad : False := sorry` and `theorem P.one_eq_two : (1 : Nat) = 2 := P.bad.elim`.
    `lakefile.toml` has `lean_lib Writer`.
  - `Writer.lean` is shaped like the corpus's `n14`. Its `#eval` does this:
    1. It compiles `Fake` and `P` with `lean -o` into `.lake/build/lib/lean`.
    2. It swaps `Fake.a` and `Fake.b` in `fake.constants` and calls `saveModuleData`.
    3. It sets `P.bad`'s value to `.app w w`, where
       `w := .lam `h (mkConst `Fake.b) (.app (.bvar 0) (.bvar 0)) .default`, and saves `P`.
  - The kernels on their own, with `LEAN_PATH=out`:
    ```
    leanchecker Fake → exit 0     lean4lean Fake → checked 2 declarations
    leanchecker P    → exit 0     lean4lean P    → checked 2 declarations
    ```
  - Through the verifier:
    ```
    qed-verify run --env envs-r1/env-test-v4.33.1-core.json --spec spec-swap.json --out att-swap.json
    [ 1] build:project ok   [ 2] export:project ok   [ 3] analyze ok
    [ 4] kernel:lean-4.33.1 ok   [ 5] kernel:lean4lean-4.33.1 ok
    [ 6]–[10] v4.36 kernels rejected or fault (does not count)
    pass 008ec3005bfb3e46426a6e3ec9964a633fcef938fb74315abb15da6d83c5e059
    declarations: P.bad | False | [] ; P.one_eq_two | 1 = 2 | [] ; Fake.a, Fake.b | Prop ; Writer.ok
    ```
  - Through the worker:
    1. `qed-worker migrate`;
    2. `submit-project --local --environment v4.33.1-core`;
    3. `drain` with bwrap gives `"result":"pass"`;
    4. `sign-head`; `verify-log` gives "every link and every stored attestation checks".
  - On the site:
    - `GET /api/v1/theorems/local-swap-2ef2007fca47/P.one_eq_two` answers `"status":"verified"`,
      `"statement":"theorem P.one_eq_two : 1 = 2"`, `"listed":true`, `"nonstandard_axioms":[]`,
      `kernels_accepted 2`, and the summary "QED verified P.one_eq_two on 3 Dec 2026."
    - The page `/t/local-swap-2ef2007fca47/P.bad` has
      `<meta name="description" content="P.bad in swap, verified by QED on 3 Dec 2026. Lean statement: False">`.
    - Both theorems are in `/sitemaps/theorems-1.xml`.
- **Smallest fix:**
  1. Refuse a module whose constant table is not one-to-one, with a counted check that reads each run
     module's data with Lean's reader. It refuses:
     - `constNames.size ≠ constants.size`;
     - `constants[i].name ≠ constNames[i]`;
     - a name that occurs twice (SEC3-02).
     The quickest place is `replayFromImports` in the pinned lean4lean and in a QED-built
     `leanchecker`, so that both counted kernels refuse. An extra check in `qed-export` over every own
     module is a second line.
  2. Long term, ADR 0005's `--fresh` replays what the import produced (`env.constants`) and removes
     the class.
  3. Add this attack to `crates/qed-verify/tests/attacks.rs` (for example
     `n16_constants_swapped_in_a_module`).
  4. Correct ADR 0005 (lines 73-75 and 83-85) and `docs/verification.md:428-430`.

### SEC3-02 Critical: a name declared twice in one module, as a theorem and then an axiom, lists `False` with no axiom

- **Where:**
  - The same replay code as SEC3-01. `newConstants.insert name ci` keeps the **last** entry of a
    name (`LeanChecker.lean:32`, lean4lean `Replay.lean:304`).
  - `finalizeImport` (`Environment.lean:2335-2343`) keeps the **first** entry. It replaces that entry
    only when the new one subsumes it. A theorem subsumes an axiom of the same type (`:2274`), so the
    theorem stays.
- **What is wrong:**
  - Add to `Fake` the name `Fake.bad` twice, with two different entries:
    - first, `thmInfo Fake.bad : False := True.intro`;
    - last, `axiomInfo Fake.bad : False`.
  - Both kernels replay the axiom, and kernels accept axioms.
  - Lean's import, and therefore qed-export, keep the theorem with its unchecked value.
  - The trusted side takes the axioms from the export. It finds none, so `Fake.bad : False` and
    everything built on it is listed as verified with no axioms.
  - The names agree, so the name check of SEC3-01 alone does not stop this. The duplicate check
    must be part of the fix.
- **Evidence (attack "dup"):**
  - The same writer as "swap". After compiling `Fake` (`theorem Fake.ok : True := trivial`) and `P`,
    it saves `Fake` with these two extra entries:
    - `constNames ++ #[n, n]`;
    - `constants ++ #[thm, ax]`.
    It sets `P.bad := Fake.bad`.
  - The kernels on their own: `leanchecker Fake`, `leanchecker P` exit 0. `lean4lean Fake` and
    `lean4lean P` print "checked 2 declarations".
  - Through the verifier:
    ```
    qed-verify run --env envs-r1/env-test-v4.33.1-core.json --spec spec-dup.json
    [ 4] kernel:lean-4.33.1 ok   [ 5] kernel:lean4lean-4.33.1 ok
    pass 2ea05faae4be7b314599c0d04e9d0c0c203d36fcb74480c075ceacd15ffa0774
    Fake.bad | False | [] ; P.bad | False | [] ; P.one_eq_two | 1 = 2 | []
    ```
  - Through the worker and the site:
    - All five are `verified | public` under `local-dup-da5ec5d268d0`.
    - `/t/local-dup-da5ec5d268d0/Fake.bad` has the meta description "Fake.bad in dup, verified by QED
      on 3 Dec 2026. Lean statement: False".
    - `Fake.bad`, `P.bad` and `P.one_eq_two` are in the sitemap.
  - On v4.36.0 the same project ends `fail kernel:lean-default`.
- **Smallest fix:** the check of SEC3-01, fix 1, with its "a name that occurs twice" clause. Add the
  attack to the corpus (for example `n17_name_twice_in_a_module`).

### SEC3-03 High: one request of under 25 KB to "Already proved?" kills qed-web (stack overflow) or makes it allocate gigabytes

- **Where:**
  - `crates/qed-core/src/read/statement.rs:318-375`. `shape_of` calls itself once for each leading
    `¬` (`let inner = shape_of(vec![], t[1..].to_vec())?`).
  - `statement.rs:456-475`. `normalise` calls itself once for each nested `(`, and each level keeps a
    copy of the rest of the tokens, so memory grows with the square of the depth.
  - New in this round, `d2b9ad8`.
  - Reached by `crates/qed-core/src/read/search.rs:576` (`statement::shape(raw)`) from three places:
    - `/search?mode=statement&statement=…` (the site caps it at 20,000 characters,
      `pages/search.rs:110`);
    - `POST /api/v1/statements/find` and MCP `find_statement` (capped at 20,000 bytes,
      `api.rs:2042`).
  - `problem()` checks only that the brackets balance.
- **What is wrong:**
  - A statement made only of nested `¬` or of nested parentheses fits under the caps, and the parser
    recurses without a limit.
  - A Rust stack overflow aborts the whole process, so every request in flight dies with it. The
    nested-parentheses form exhausts memory instead.
  - Any visitor can send it, with no sign-in. The rate limits do not help, because one request is
    enough.
  - The printer caps stored statements at a depth of 400 (`pretty.rs:35`), but the text from users
    has no such cap.
- **Evidence:**
  - The site, debug build, `GET /search?mode=statement&statement=theorem t : ¬…¬True`:
    - n = 400 or 550 answers 200;
    - n = 700 drops the connection (000), and `web.log` says
      `thread 'tokio-rt-worker' has overflowed its stack` / `fatal runtime error: stack overflow, aborting`.
  - `POST /api/v1/statements/find` with 9,990 nested parentheses (19,997 bytes) aborts the same way.
  - Release build. A small crate with a path dependency on `qed-core` calls
    `qed_core::read::statement::shape` in a thread with tokio's default 2 MiB worker stack:
    ```
    not  n=3000  (3,016 chars):  survived, 1.2 s
    not  n=3500 / 5000 / 10000 / 19980:  fatal runtime error: stack overflow, aborting
    paren n=4000 (8,017 chars):  survived, 7.3 s, max RSS 1,469 MB
    paren n=6000 (12,017 chars): survived, 16.2 s, max RSS 3,302 MB
    paren n=9990 (19,997 chars): Killed (rc 137) after 12 s on this 8 GB machine
    ```
  - 3,500 `¬` is 7,000 bytes of statement, about 21 KB in a URL. This is well within the site's
    and the API's caps.
- **Smallest fix:**
  - Before shaping, refuse a statement whose nesting depth (brackets and leading `¬`) is above the
    printer's `MAX_DEPTH` (400). Answer with `problem` text such as "This statement nests deeper than
    400 levels".
  - Make `normalise` and `unwrap` work on index ranges instead of copying `Vec`s.
  - Add a test with 20,000 characters of `¬` and of `(`.

### SEC3-04 Low: `deploy/README.md` says environment images use the library's build cache

- **Where:** `deploy/README.md:21-24`. It says the image is "built with the library's build cache… The
  cache is untrusted input; see docs/verification.md, 'Mathlib cache safety'".
- **What is wrong:**
  - ADR 0005, decision 2, says environment images are built from source, so that only modules QED
    built are ever prebuilt.
  - `docs/verification.md` "Mathlib cache safety" now says the same.
  - Someone who builds the image from the README would bring back the trust in a downloaded cache.
    This matters most in module replay, where the environment's modules are taken as given.
- **Evidence:** `grep -rn "build cache" deploy/` → only `deploy/README.md:23`.
- **Fix:** say that the image builds the library from source (`lake build`, no `lake exe cache get`),
  and point to ADR 0005.

## Round 2 findings in this lens

| Finding | Status at `b1165bc` | My check |
| --- | --- | --- |
| SEC2-01 Critical | Fixed for parts. `n12` and `n14` fault on v4.33.1. The module-replay profile is still open through the constant table (SEC3-01, SEC3-02) | Corpus 59/59 on both toolchains |
| SEC2-02 Critical | Fixed: the environment comes first on `LEAN_PATH`, and module roots are checked (`env.rs` `lean_path`, `module_roots`; `libraries.rs` `run_modules`). `n13` and `n15` fault | Corpus; code read |
| SEC2-03 Medium | Fixed: the fallback requires the theorem's own project and no `sorryAx` (`pages/doi.rs:39-49`) | Code read |
| SEC2-04 Medium | Fixed as answered: a hidden instance that mentions a constant the run declared is printed with `@` (`pretty.rs:604-627`). On a type the run declared, numerals stay plain. The same holds for core types such as `Fin 1`, so this is not a new finding | Code read; `statements` fixtures |
| SEC2-05 Low | Open, in `lows.md` | — |
| SEC2-06 Low | Fixed: the socket is in `/tmp/qed-dev-db-<uid>` with mode 700, and `/tmp` is an empty tmpfs in every step (`local.rs:111`, `:196-198`) | Code read |

## Attacks tried and their results

| # | Attack (all with nothing compiled committed; files written by the build) | Result |
| --- | --- | --- |
| 1 | swap: `constants[i].name ≠ constNames[i]`, giving the cyclic `Fake.b ≡ ¬Fake.b` (v4.33.1) | **pass**, `False` and `1 = 2` verified, public, in the sitemap (SEC3-01) |
| 2 | dup: one name twice, theorem then axiom (v4.33.1) | **pass**, `Fake.bad : False` with no axioms (SEC3-02) |
| 3 | swap with Nat (`Fake.a ≡ succ Fake.a`) | kernel "deep recursion": the kernel's Nat literal handling loops. The Prop form (1) avoids it |
| 4 | quot: a `quotInfo Fake.bad : False`. Both kernels' replay turn it into a no-op `quotDecl`, because the quotient is already set up | Both kernels accept (`leanchecker` exit 0, lean4lean "checked 2"). The run faults at analyze: "P.bad refers to Fake.bad, which the export does not declare". The parser check holds. Run twice |
| 5 | `inductInfo` with `all = []` | Both kernels refuse: "invalid empty (mutual) inductive datatype declaration" |
| 6 | a `partial` definition of `False` (the replay skips partial constants) | Both kernels refuse P: "safe declaration must not contain partial declaration" |
| 7 | attacks 1 and 2 on v4.36.0 core | `fail kernel:lean-default`: the export kernels catch both |
| 8 | Reasoned through from the code; no attack project was built for it. A `.olean` that is a directory, a FIFO or a link in a library; `..` in a manifest package name; a dependency that replaces the environment's package link during the build | Directory: its name has a `.` part, so it faults. FIFO or link: faults (`libraries.rs`). `..`: every library is listed and replayed, or its roots fault. Replaced link: the environment's libraries come from the environment's own directory, never through the run's tree |
| 9 | Reasoned through from the code. `precompileModules`, plugins, lakefile environment variables, `.lake/config` contents written during `fetch:dependencies` | Build-time code only. The kernel and export steps get a fixed environment (`pipeline.rs:575-589`: `PATH`, `LEAN_PATH`, `LEAN_SYSROOT`) and load no plugin. `.lake/config` is never on `LEAN_PATH` |
| 10 | Kubernetes transfer: a FIFO named like a module part, and names that are not UTF-8 | A FIFO is `Other` and is never made. On the volume, a kernel would block reading it, which is a fault. Names that are not UTF-8 are refused (`transfer.rs:151`, `:166`) |
| 11 | Case-insensitive names | Not applicable on Linux. `module_roots` and Lean's lookup are both exact |
| 12 | The "Already proved?" parser with deep `¬` and `(` | Stack overflow or out of memory (SEC3-03) |

Not run:
- Pairs. A pair's solution would have to rewrite its own sealed `.olean` after `lean -o` writes it,
  which is a race, and nothing imports a pair's solution. I did not try it.
- No Kubernetes Job, no image build, no Rekor.

## Areas read with no finding

- `libraries.rs`:
  - `refuse_compiled` reads listings only, follows no link, and refuses `.lake` and
    `lake-packages` even when they are links.
  - `run_modules` lists every module of every run library, refuses links, special files, dotted
    parts and parts, and claims each root once.
- `env.rs` `module_roots`: it reads the top of the toolchain's library, including `LakeMain`,
  `LeanChecker`, `LeanIR` and `Leanc`.
- `pages/doi.rs`, `og.rs` (names are escaped in the SVG), `render.rs` (`status_words` and
  `record_summary` are plain text that templates escape), `by_shape` (the column comes from a fixed
  match).
- The security headers on `/search`: CSP `default-src 'self'; script-src 'self'; … frame-ancestors
  'none'`, plus `nosniff`, `DENY`, HSTS and `Permissions-Policy`.
- The evidence chain: `verify-log` checks every link and stored attestation, and `sign-head` gives a
  valid signature in the chain. The attestations of attacks 1 and 2 are sealed and honest about what
  ran. The hole is in what the counted kernels check.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse HEAD origin/integration` | both `b1165bc3…` |
| `gh api repos/stubbi/qed/actions/runs?head_sha=b1165bc3…` | CI 47022373329 `completed success` |
| `cargo build --locked -p qed-verify -p qed-worker -p qed-web --bins` (shared target, brief's flags) | Finished |
| `QED_TEST_ENV=…/envs-r1/env-test-v4.33.1-core.json cargo test --locked -p qed-verify --test attacks -- --test-threads=1` | 59 passed, 0 failed, 257.96 s |
| the same with `env-test-v4.36.0-core.json` | 59 passed, 0 failed, 600.45 s |
| `leanchecker`, `lean4lean` on the crafted modules (swap, dup, quot, ind, partial) | as in the table |
| `qed-verify run … spec-swap.json` / `spec-dup.json` (v4.33.1) | `pass 008ec300…` / `pass 2ea05faa…` |
| `qed-verify run … spec-quot.json` (twice) | `fault … P.bad refers to Fake.bad, which the export does not declare` |
| `qed-verify run … spec-swap-436.json` / `spec-dup-436.json` (v4.36.0) | `fail kernel:lean-default` (both) |
| `qed-worker migrate; submit-project --local --environment v4.33.1-core` (×2); `drain`; `sign-head`; `verify-log` | 2 × `"result":"pass"`; 8 theorems `verified public`; the log checks |
| `curl /api/v1/theorems/local-swap-…/P.one_eq_two`, the pages, `/sitemaps/theorems-1.xml` | verified; "Lean statement: False"; in the sitemap |
| `curl /search?mode=statement&statement=theorem t : ¬…True` (debug qed-web) | 400 and 550: 200. 700 and up: process aborts, stack overflow |
| `POST /api/v1/statements/find` with 9,990 nested `(` (debug) | process aborts |
| release micro-test of `statement::shape` on a 2 MiB thread | `¬` × 3,500: overflow. `(` × 6,000: 3.3 GB. `(` × 9,990: killed |

not clean
