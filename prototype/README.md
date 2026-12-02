# QED

A registry of record for machine-checked Lean 4 proofs.

A proof that compiled once, on one runner, at one commit, is a claim. QED gives every proof a
content address and keeps the evidence: the exact statement, who proved it and with what, and
every verification run since, in a hash-chained log.

This repository is the whole product in portable form:

| Path | What it is |
|---|---|
| `qedlib/`, `tools/qed.py` | The registry tooling: lint, hashing, importer, verifier, attestation log. Python standard library only. |
| `policy/qed-strict-1.json` | The static lint policy, with every pattern spelled out. The same file drives the CLI (`qedlib/lint.py`) and the browser (`site/js/lint.js`). |
| `verifier/lean/QedAudit.lean` | The audit program. It loads a compiled proof as data and reports its axioms and whether its statement is the registered one, on elaborated terms. |
| `verifier/sandbox.sh` | The file system view an untrusted Lean process gets. |
| `verifier/env/` | The pinned Mathlib environment (Lean 4.33.1, Mathlib `0df444a3`). `verifier/env-core/` is the same toolchain without Mathlib, for the tests. |
| `verifier/fixtures/` | Inputs for the tests: five plain cases, the proof-of-concept attacks of the first review (`poc/`), and the attacks written against the current verifier (`attacks/`). |
| `tests/` | Unit and end-to-end tests. `tests/lint_cases.json` is the lint fixture both lints must agree on. |
| `tools/build_site.py`, `tools/check_data.py`, `tools/screen_content.py`, `tools/sample_sweep.py` | Build the site from the index and the log; check a build; screen imported text; pick ids for a sweep. |
| `attestations/` | `log.jsonl`, the hash-chained log the site is built from. `superseded/` keeps logs written by earlier verifier versions. |
| `site/` | The web app: static files that read `site/data/`. Hosts anywhere that serves files. |
| `.github/workflows/` | Verify-on-pull-request, the re-verification sweep, and a Pages deploy. |
| `docs/` | Attestation format and architecture. |

## Quick start

```bash
# 1. Lean (once). elan downloads the toolchain named in verifier/env-core/lean-toolchain on first use.
curl -sSfL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh | sh -s -- -y --default-toolchain none
export PATH="$HOME/.elan/bin:$PATH" ELAN_HOME="$HOME/.elan"
(cd verifier/env-core && lean --version)

# 2. Tests. Core Lean only, about 5 minutes. The sandbox tests need root; without it they are skipped.
sudo -E env "PATH=$PATH" ELAN_HOME="$ELAN_HOME" python3 -m unittest discover -s tests -v

# 3. Import the Left to Solve catalogue and build the site (about 2 minutes; no Lean needed)
git clone --filter=blob:none https://github.com/lefttosolve2/open-math-agents l2s
curl -sS https://lefttosolve.com/api/solved -o solved.json
python3 -I tools/qed.py ingest-l2s --repo l2s --feed solved.json --out site/data
python3 tools/build_site.py --log attestations/log.jsonl
python3 -I tools/check_data.py --repo l2s --log attestations/log.jsonl     # 0 problems, or it says which
python3 -I tools/screen_content.py site/data                              # read the hits before publishing
python3 -m http.server -d site 8000

# 4. Re-verify entries (Mathlib: about 7.6 GB of disk for the build cache, at least 8 GB of memory)
(cd verifier/env && lake exe cache get)
python3 -I tools/sample_sweep.py --out ids.txt                             # or write your own list, one id per line
sudo -E env "PATH=$PATH" ELAN_HOME="$ELAN_HOME" python3 -I tools/qed.py verify-l2s --env verifier/env --repo l2s \
    --ids-file ids.txt --out attestations/runs --log attestations/log.jsonl
python3 -I tools/qed.py log-verify attestations/log.jsonl
python3 tools/build_site.py --log attestations/log.jsonl
```

`python3 -I` keeps Python from importing anything out of the current directory. Use it whenever an
input is somebody else's file.

`build_site.py` also writes `site/publish-plan.json`: what to upload, in which order, and what to
remove, compared with `site/.published.json` (what the host serves now). After a publish, run
`python3 tools/build_site.py --log attestations/log.jsonl --mark-published`.

## Assurance levels

| Level | Meaning | Who ran it |
|---|---|---|
| A0 | Content-addressed; clean under the static lint | QED, at import |
| A1 | Accepted by the source's own CI | The source (imported claim, shown hatched) |
| A2 | Compiled in a sandbox against the registered statement. A separate audit program, which runs no code of the submission, finds the statement equal to the registered one on elaborated terms, finds the axioms within `propext`, `Classical.choice`, `Quot.sound`, and re-checks every declaration of the compiled module in the kernel | QED verifier, run with `--no-replay` |
| A3 | The same, with the kernel re-check done by `leanchecker`, a second process and the tool Lean ships for it | QED verifier (the default) |
| A4 | Comparator with an independent kernel | Planned runner |

A run ends as `pass`, `fail` (the checker examined the proof and rejected it) or `fault` (the run did
not reach a verdict: a time or memory limit, a statement that does not build, a broken sandbox). A
fault says nothing about the proof.

Statement fidelity (does the formal statement say what the problem says?) is tracked separately.
Lean cannot check it.

## Verifying untrusted proofs safely

`qed verify` and `qed verify-l2s` treat the proof as hostile, and every statement module that does
not come from the registry's own store as well. The lint is advice; the verifier assumes a
submission gets past it.

- Every Lean process runs in fresh pid, network, ipc and mount namespaces, as user `nobody`, with no
  capabilities, a read-only file system, private empty `/tmp`, `/var/tmp` and `/dev/shm`, and limits
  on time, file size and process count. When a stage ends, every process it started is gone.
- The proof is elaborated once. Its compiled module is the only thing taken out of that stage, and
  only as a regular file the compiler itself wrote.
- The audit and the kernel replay read sealed copies in directories no sandboxed process can write.
  The audit prints one report line that carries a random token; anything else on its output is ignored.
- A proof passes only as a `theorem`, declared by the submitted file, whose type is the registered
  statement (or its negation), where that statement is declared by the registered module.

This needs root (or equivalent). Without it the commands stop with a `fault` before any Lean process
starts. `--no-sandbox` runs without isolation and records `sandbox: none`; use it only on a machine
you can throw away. In any case run the verifier in a disposable container or CI job, never on a
machine that holds secrets. The toolchain and the Mathlib environment must not live under `/tmp`.

What level A3 does not exclude: a compiled module crafted to exploit a memory-safety bug in Lean's
own module loader. An independent checker that works from an export of the proof (A4) addresses that.

See `docs/ATTESTATION.md` for the record format, `docs/ARCHITECTURE.md` for the data layout and
what is deferred, and `NOTICE` for the credit and licences of imported content.
