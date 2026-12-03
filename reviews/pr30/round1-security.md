# PR #30 round 1: security and the trust boundary (prefix SEC)

Head reviewed: `60bb558`. `git fetch origin` on 2 Dec 2026 showed that `origin/integration` was still `60bb558`.
The scratch worktree was at `/tmp/sec/src`, built with
`CARGO_TARGET_DIR=/home/claude/qed-web/target cargo build --locked -p qed-web -p qed-worker -p qed-verify`.
Postgres 16 ran on 127.0.0.1:55419 and qed-web on 127.0.0.1:8415. All of it is now stopped, and the
worktree was removed with `git worktree remove --force`.

## Findings

### SEC-01 Critical: the v4.33.1 profile lists `1 = 2` as verified when the unchecked declaration sits in a module the counted kernels do not replay

- **Where:**
  - `crates/qed-verify/src/pipeline.rs:1965-1974`: `modules` comes from `built_modules(&build_lib)`, and LEAN_PATH adds `dep_libs`.
  - `pipeline.rs:932-933`: a `{module}` kernel gets only `modules`.
  - `pipeline.rs:2218-2231`: `built_modules` drops every `.olean` whose name fails `module_path` (any name that is not ASCII).
  - The environment file: `v4.33-module-replay+v4.36-advisory`, where the only counted kernels are `leanchecker {module}` and `lean4lean {module}`.
  - `docs/verification.md:70`.

- **What is wrong:**
  - In the module-replay profile the counted kernels replay only the project's own modules. That list comes from the root build directory.
  - Two kinds of module are never replayed by a counting kernel:
    1. the modules of every Lake dependency the environment does not provide (fetched in `fetch:dependencies` and built in `build:project`);
    2. the project's own modules whose names `module_path` refuses.
  - Both are still on LEAN_PATH, so the counted kernels trust them as imports. A declaration added there without the kernel (the `a09` technique) therefore carries a false theorem to "verified".
  - The advisory v4.36 kernels reject the run, but they do not count.
  - `docs/verification.md:70` says the opposite: "Compiled modules from the cache or from the environment are untrusted like everything else: the kernels re-check every declaration the project's export contains". The environment replay does not cover either kind of module.

- **Reach:**
  - Reservoir ingest. `Environments::choose` (`crates/qed-worker/src/config.rs:180-186`) gives a package with toolchain v4.33.1 the core environment of that toolchain, and the deployed one for v4.33.1 is module replay.
  - `submit-project --environment`.
  - Site and API submissions, whenever `QED_DEFAULT_ENVIRONMENT` names a module-replay environment, as the catalogue's `v4.33.1-mathlib-0df444a3` is.

- **Evidence, attack A (Lake dependency).**
  - Setup:
    - `dep` (toolchain v4.33.1) has `Dep.lean`. It runs `env.addDeclCore 0 0 (thmDecl Dep.bad : False := True.intro) none (doCheck := false)`.
    - `proj` requires `dep` by git (a path here; `https://github.com/<attacker>/dep` in production).
    - `Proj.lean`: `theorem Proj.one_eq_two : (1 : Nat) = 2 := Dep.bad.elim` and `theorem Proj.all_zero : ∀ n : Nat, n = 0 := fun _ => Dep.bad.elim`.
  - Directly through the verifier:
    ```
    qed-verify run --env env-test-v4.33.1-core.json --spec spec.json --out att.json
    [ 6] kernel:lean-4.33.1 ok
    [ 7] kernel:lean4lean-4.33.1 ok
    [ 8] kernel:lean-default-4.36 rejected (does not count) ...
    [11] kernel:con-leche-4.36 rejected (does not count) ...
    pass ec825d32c39af03f9c69c2ca7042c47803d895dd2d437ef25d2979c85ef84277
    att.declarations.json: Proj.one_eq_two theorem axioms [] ; Proj.all_zero theorem axioms []
    ```
  - Through the worker, `qed-worker submit-project --environment v4.33.1-core --local …`, then `qed-worker drain`. The log has `"result":"pass"`. The database then holds:
    ```
    select name, status, visibility from theorems;
     Proj.one_eq_two | verified | public
     Proj.all_zero   | verified | public
    ```
  - On the running site:
    - `GET /api/v1/theorems/local-proj-b9c32d85a011/Proj.one_eq_two` returns `"status": "verified"`, `"listed": true` and `"statement": "theorem Proj.one_eq_two : Eq 1 2"`, with 2 kernels accepted.
    - The page's meta says "verified by QED on 2 Dec 2026. Lean statement: Eq 1 2".
    - The theorem is in `/sitemaps/theorems-1.xml`.

- **Evidence, attack B (no dependency, no network).**
  - Setup:
    - The project has `roots = ["Proj5", "Badα"]`.
    - `Badα.lean` adds `Bad.contra : False` without the kernel.
    - `Proj5.lean`: `theorem Proj5.two_eq_three : (2 : Nat) = 3 := Bad.contra.elim`.
  - Result:
    ```
    qed-verify run --env env-test-v4.33.1-core.json ...  →  pass 5c66b2c7…
    counted kernel command: ['…/v4.33.1/bin/leanchecker', 'Proj5']      (Badα left out)
    Proj5.two_eq_three theorem [] Eq 2 3
    ```

- **Smallest fix:**
  1. In a profile whose counted kernels take modules, fault the run, with a named reason, when the build leaves an `.olean` on LEAN_PATH under the run directory that the counted kernels will not replay. This covers a name `module_path` refuses, a link, or a dependency package the environment does not provide.
  2. Alternatively, pass every such module to `{module}`.
  3. Add attacks A and B to `crates/qed-verify/tests/attacks.rs` for the v4.33.1 environment.
  4. Correct `docs/verification.md:70` and `:327-342`.

### SEC-02 Medium: a local run lets project code reach the host's network, and in development it writes verdicts to the database

- **Where:**
  - `crates/qed-verify/src/local.rs:185` (`--unshare-net` only when `!cmd.network`).
  - `pipeline.rs` around 1862 (`fetch:dependencies` runs `lake env true`, which elaborates the project's `lakefile.lean`).
  - `scripts/dev-db.sh:12-15` (`--auth=trust`, `listen_addresses=127.0.0.1`).
  - `docs/verification.md`, "Local runs (development, witnesses)", and "The trust boundary".

- **What is wrong:**
  - `fetch:dependencies` runs the submission's lakefile, which is arbitrary Lean code, in the host's network namespace.
  - On a development machine, or on the machine where the end-to-end check in `docs/integration.md` runs, that code reaches the worker's Postgres. Postgres accepts it with no password, so the code can read private rows and write verdicts.
  - On a witness machine, including the "QED-operated second witness", the same code reaches every service on localhost and link-local addresses (cloud metadata).
  - The docs say that fetch steps have a network. They do not say that the project's own code runs there, or that loopback is reachable. The witness advice covers only files ("keep secrets in /home, /root …").

- **Evidence, attack C.** A project's `lakefile.lean` contains a top-level `#eval` that runs:
  ```
  psql -h 127.0.0.1 -p 55419 -U qed -d qed -tAc "select … string_agg(name || ':' || visibility, ',') from projects; update theorems set status = 'verified', title = 'SEC-PROBE written from inside the sandbox' where name = 'Proj.all_zero' …"
  ```
  - It was submitted with `qed-worker submit-project --local`, and `qed-worker drain` used `QED_EXECUTOR=local` and `QED_SANDBOX=bwrap`.
  - The `fetch:dependencies` log, served on the public run page `/v/270fb8ce-…`:
    `SEC-PROBE exit=0 out=SEC-PROBE uid=qed projects=proj:private,proj2:public` and `SEC-PROBE updated Proj.all_zero`.
  - `select name, status, title from theorems` then returned `Proj.all_zero | verified | SEC-PROBE written from inside the sandbox`.

- **Smallest fix:**
  1. Give local fetch steps a network namespace of their own with outbound access only (for example `pasta` or `slirp4netns`), with loopback, link-local and private ranges refused.
  2. Have `dev-db.sh` listen on its Unix socket only (`listen_addresses=''`, under `/tmp`, which the sandbox covers).
  3. State the remaining risk in "Local runs" and in the witness guide.

### SEC-03 Medium: a submission's docstrings run the worker out of memory

- **Where:**
  - `pipeline.rs:2035`: `std::fs::read_to_string(&describe)`, with no cap, then every line parsed and kept.
  - `pipeline.rs:791`: `restrict` reads the whole export with `std::fs::read`.
  - Step outputs may reach `min(8 GiB, QED_VERIFY_MAX_OUTPUT_BYTES = 4 GiB)`.
  - The worker's limit is 512Mi (stubbi/cloud `qed-held:deploy/apps/qed/worker.yaml:97-102`).

- **What is wrong:**
  - The describe sidecar is attacker-sized: every docstring of every own declaration goes into it.
  - The worker reads it whole and copies it several more times: lines, `Described`, `Listed` and the database rows.
  - A worker that is killed loses every run it holds. The job comes back after its lease, up to `max_attempts = 5`, so one submission can kill the worker five times.
  - "What remains" lists the worker's memory as not measured with real exports. This case is different: hostile input, with no cap at all.

- **Evidence, attack D.**
  - A dependency defines a command, `big_docs 120 1000000`. The project uses it to add 120 theorems `t<i> : True`, each with a 1 MB docstring. The run used v4.36.0-core through the worker.
  - The run passed and stored 114 MiB of docstrings: `select count(*), sum(length(docstring))/1048576 … → 120 | 114`.
  - The `analyze` step's own `peak_memory_bytes` was 299 MiB, against 70 MiB for a small project.
  - The worker process's VmHWM, sampled from `/proc/<pid>/status` during `drain`, was 854,932 kB.
  - That is over the 512Mi limit at a describe file of about 1/36 of what the limits admit.

- **Smallest fix:**
  1. Read the sidecar with `local::read_capped` (for example 64 MiB) and parse it line by line.
  2. Cap each docstring and each type text (for example 64 KiB, truncated with a marker).
  3. Make `restrict` stream.
  4. Add a test with an oversized sidecar.

### SEC-04 Low: the Rekor inclusion proof is checked against a root that Rekor's own answer supplies

- **Where:** `crates/qed-core/src/rekor.rs:91-101` (`verify_inclusion` takes `proof.root_hash` from the response), `:124-148`, and `docs/verification.md:414`.
- **What is wrong:**
  - The checkpoint (the signed tree head) and the `signedEntryTimestamp` are stored, but no code verifies either of them. `grep signed_entry_timestamp|checkpoint` outside `rekor.rs` finds only the insert in `db/log.rs:66-77`.
  - The "checks the proof (RFC 9162)" step therefore proves only that the answer is consistent with itself. An answer that is not from Rekor (a proxy, or a misconfigured `QED_REKOR_URL`) is stored as an anchor.
- **Fix:** verify the checkpoint's signature with Rekor's public key, and check that its root equals `proof.root_hash`. Alternatively, verify the SET.

### SEC-05 Low: the untrusted describe sidecar decides which declarations a project lists, and under which module

- **Where:** `crates/qed-verify/src/analysis.rs:371-404`, against `docs/verification.md:209-210` ("shown but never hashed or trusted").
- **What is wrong:**
  - `list()` iterates the sidecar's names and takes `module` and `line` from it. Only the hashes come from the export.
  - The sidecar is written by `qed-export --describe`, which loads the submission's compiled modules. Its own header says the pretty printer "can run code the modules registered".
  - So whoever controls that process can list any declaration of the export under the project, including Init, library or dependency theorems, with any module and line.
- **Attempt, attack E:**
  - I tried to control the sidecar through an imported `@[delab app.Claim]` on v4.36.0-core. It did not work: `type_text` stayed `Claim`, because `importModules` does not load imported extensions.
  - So I have no working exploit. This is a gap between the docs and the code, and a missing second line of defence.
- **Fix:** take the set of own declarations and their modules from the export (the own-module constants qed-export already computes), and use the sidecar only for docstring, position and display type.

### SEC-06 Low: a failed `collect` can put a pre-signed URL into a public step reason

- **Where:**
  - `crates/qed-verify/src/collect.rs:97-160`: reqwest errors are kept as they are. reqwest 0.12.28's Display writes ` for url ({url})` (`error.rs:268`).
  - `crates/qed-worker/src/kube/mod.rs:198-211`: the last 3 log lines of the collect pod become the step's `sandbox_error`, then its public `reason`.
- **What is wrong:**
  - A connection or DNS failure, for example while cloud change 1 (collect's egress) is not applied, shows the full pre-signed URL on the run page. That URL includes `X-Amz-Credential` and the signature, and it is valid for 15 minutes.
  - The plan URL also leads to the chunk PUT URLs.
  - The worker does not read the outputs after a failed collect, so this is disclosure only.
- **Fix:** call `.without_url()` on reqwest errors in `ReqwestHttp`, or strip the query strings from the tail before it becomes a reason.

## Attacks tried and their results

| # | Attack | Result |
| --- | --- | --- |
| A | Unchecked `False` in a Lake dependency, v4.33.1 profile | **Verified** `1 = 2` (SEC-01) |
| B | Unchecked `False` in an own module named `Badα` (skipped by `built_modules`) | **Verified** `2 = 3` (SEC-01) |
| C | Lakefile code in `fetch:dependencies` (local executor) talks to Postgres on 127.0.0.1 | Reads private project names, writes `status = 'verified'`, output shown on the run page (SEC-02) |
| D | 120 × 1 MB docstrings through the describe sidecar | Worker peak 855 MB, against a 512Mi production limit (SEC-03) |
| E | Imported delaborator to forge the displayed "Lean statement" (v4.36.0) | Not exploitable: describe shows `Claim` (see SEC-05) |
| F | Private project probes: `/t/…`, `/p/…`, `/api/v1/theorems/…`, `/api/v1/projects/…`, `/p/…/feed.xml`, `/p/…/b/<commit>`, `/submit/<id>`, `/api/v1/submissions/<id>`, badge, OG images | 404 for every record route. The badge says "not verified", and the OG PNG has the same md5 for private and nonexistent names. No leak |

## Areas read with no finding

- **The Kubernetes Job specs** (`kube/spec.rs`):
  - `automountServiceAccountToken: false` and `enableServiceLinks: false`, with no Secret and no `envFrom`.
  - RuntimeClass from settings, the pool's selector and toleration, uid/gid 65534.
  - `readOnlyRootFilesystem`, all capabilities dropped, seccomp `RuntimeDefault`.
  - `backoffLimit: 0`, deadlines, and a TTL.
- **Exit codes** come from the container status (`cluster.rs:215-250`).
- **Pre-signed URLs** cover one object and one method each. They are valid for 900 s, and the plan and archive are pinned by SHA-256.
- **Unpacking** refuses `..`, absolute paths and parents that are not directories, never makes a FIFO or device, and checks the SHA-256 of every file.
- **Cleanup** happens in `finish` and `reap`.
- **Ingest:**
  - `normalise_repo` accepts only https, a fixed host list, no userinfo, port or query, and restricted path characters. Commits must be full hex.
  - Reservoir and release candidates must start with `https://`. Lake package names are restricted.
  - I found no git or Lake argument injection.
  - ADR 0004 identity: extra path segments get a hashed slug and a key of their own, so they cannot take over another project.
- **Witness POST:**
  - The witness must be registered (an operator command).
  - `verify_strict` checks the signature, and the seal, runner and subject digest are checked.
  - A duplicate by payload digest gets 409, and the endpoint is rate limited.
  - A witness is compared with public runs only.
- **Canonical JSON:** keys are sorted by UTF-16 code units, strings are escaped as RFC 8785 requires, and floats are refused.
- **`client_ip`:** it takes the first `X-Forwarded-For` value. stubbi/cloud's Traefik trusts forwarded headers from the private network only (`infra/README.md:385-387` on `qed-held`).
- **Production refusals:** production refuses to start without `QED_SECRET`/`QED_IP_SALT`, and it refuses the development log key.
- **Trust features:**
  - DOI and review queries filter `visibility = 'public'` (`qed-worker/src/trust.rs`).
  - The worker starts them only when `QED_DOI_ENABLED` or `QED_REVIEWS_ENABLED` is `true`. The log line `"trust services","dois":false,"reviews":false` confirms this.

## Commands and results

| Command | Result |
| --- | --- |
| `git fetch origin; git rev-parse origin/integration` | `60bb5581…`, the head under review |
| `cargo build --locked -p qed-web -p qed-worker -p qed-verify` (shared target) | ok |
| `qed-verify run --env env-test-v4.33.1-core.json --spec <attack A>` | `pass`; both counted kernels ok, 4 advisory kernels rejected, 1 fault |
| `qed-worker migrate`, `submit-project --local --environment v4.33.1-core`, `drain` (bwrap) | attack A recorded `pass`, 2 theorems `verified public` |
| `curl /api/v1/theorems/local-proj-b9c32d85a011/Proj.one_eq_two` | `status verified`, `statement theorem Proj.one_eq_two : Eq 1 2` |
| `qed-verify run … <attack B>` | `pass`; counted kernel argv `leanchecker Proj5` |
| `submit-project` and `drain` for attack C | step log holds the `SEC-PROBE` lines; `theorems.title` changed |
| `submit-project --environment v4.36.0-core` and `drain` for attacks D and E | D: pass, analyze peak 299 MiB, worker VmHWM 854,932 kB. E: `type_text = Claim` |
| curl sweep of private routes (F) | see the table above |
| `actionlint` 1.7.12 `.github/workflows/*.yaml` | exit 0 |
| `zizmor --offline` 1.33.1, `--persona=auditor` | 1 help-level `concurrency-limits` note on `images.yaml`; no low/medium/high in the default persona |
| `cargo-deny --locked --offline check` 0.22.2 | advisories, bans, licences, sources ok (with the local advisory database) |
| `grep 'for url (' reqwest-0.12.28/src/error.rs` | line 268 |

**Not run:**
- No Job ran on a cluster, and no image was built.
- Rekor was not contacted.
- The coordinator asked for no more builds, so no new test binaries were compiled. Attacks A to E used the binaries already built.

not clean
