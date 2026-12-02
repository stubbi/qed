# Architecture

```
 sources                 registry (this repo)                           readers
 ───────                 ────────────────────                           ───────
 Left to Solve  ──▶  ingest ──▶ index (rows, detail shards, trees) ──▶  static site / JSON files
 (later: Palomar,        │                                                  ▲
  Lean Pool, uploads)    ▼                                                  │
                    verifier ──▶ attestations ──▶ hash-chained log ─────────┘
                    (sandboxed Lean)
```

* **Index**: static JSON, content-addressed. Rebuilt from sources; never edited by hand.
* **Verifier**: stateless. Input: statement module(s), proof file, pinned environment.
  Output: one attestation. Any party can run one; records from independent runners accumulate.
* **Log**: append-only, hash-chained. The only mutable state that matters.
* **Site**: static files. Dynamic features (queue, submissions, reports, sealed claims) go
  through one small store interface in the site's scripts.

## Data layout

`qed ingest-l2s` writes `site/data/`; `tools/build_site.py` adds the attestation files and
`site/js/boot.js`. Every data file is named by the first 8 hex digits of its SHA-256, so a name
changes exactly when its content does.

| File | Content |
|---|---|
| `meta.json` | Pins, counts, dictionaries, and `home`: everything the first screen shows |
| `entries.<h>.json`, `roots.<h>.json` | One row per proof (19 columns) and per problem (15 columns); column names in `meta.columns`, `meta.root_columns` |
| `d/<xx>.<h>.json` | 256 detail shards by the first byte of the proof's SHA-256. A record holds the statement, the source or its closing lines, and the index row (`r`) and problem (`rt`), so one shard is enough to show an entry |
| `t/<xx>.<h>.json`, `t/big/<root key>.<h>.json` | Reduction trees by problem key, 64 shards; a tree over 150 kB has its own file |
| `levels.<h>.json`, `att/<xx>.<h>.json`, `attestations.<h>.json`, `log.<h>.jsonl` | Best passing level per entry; run summaries per entry; counts and the latest 500 runs; the log itself |
| `manifest.json` | The names of all of the above for this build. The same object is in `boot.js` |

`boot.js` holds `meta`, the lint policy, the manifest, attestation counts and the latest 50 run
summaries. Its size does not depend on the number of runs.

Ids that appear in links do not depend on what else is in the registry: a proof is `p-` + 12 hex of
its SHA-256, a problem is `r-` + 10 hex of the SHA-256 of its id, a solver is their handle.

Publishing: upload the content-named files first (nothing refers to them yet), then every
fixed-name file in one last call, with `js/boot.js` and `index.html` at its end. A visitor gets the
old build or the new one, never a mix. `site/publish-plan.json` lists the uploads in that order,
split into calls of at most 256 files and 64 MiB, and the files to remove. Files that did not change
keep their names and are not uploaded again.

## The importer

`qed ingest-l2s` reads a checkout and the accepted-proofs feed. It executes nothing from the
checkout: files are read as bytes, hashed and scanned, and `git` is asked two read-only questions
with the checkout's own configuration switched off where it could run a program.

* A name `x.R1.H2` is a step only when the reduction file `x.R1` exists.
* The number of hypotheses of a reduction is read from `theorem main : H1 → ... → Hn → statement`
  inside the reduction's namespace and must agree with the definitions `H1 .. Hn`. Any other shape
  counts as zero hypotheses, and a reduction with zero hypotheses closes nothing. The import stops
  when such a reduction has registered step proofs.
* A problem is closed by reduction when it has no direct file and some reduction has every
  hypothesis closed by a registered proof (a registered disproof does not count) or by a reduction
  of its own. `tools/check_data.py --repo` recomputes this with code that shares nothing with the
  importer.
* The model label is the first model a solver names; the vendor is inferred from that label.
* The verifier's own planner decides which entries the Mathlib-only environment can check
  (`meta.counts.mathlib_only`, 13,135 at the import of 29 November 2026). The other 9,282 of the
  22,417 imported proofs need formal-conjectures, directly (1,952 proof files import it) or through
  their statement or reduction chain. They carry index flag 128.

Time: about 65 s on 2 cores for 1.28 GB of proofs (it was 152 s). Proofs are scanned in worker
processes, and one pass over each file finds lint tokens, command keywords and the tactic profile.

## Hosting

| Host | Static site | Store | Verifier |
|---|---|---|---|
| Claude artifact (live today) | published files, following `site/publish-plan.json` | artifact database, per-person write rules | a Claude session or scheduled task running `qed verify-l2s` and writing records |
| GitHub | Pages (`pages.yml` rebuilds the data, then deploys) | pull requests and issues | Actions (`verify.yml`, `sweep.yml`) |
| Own infrastructure | any CDN | Postgres or a KV store behind the same interface | container workers with a warm Mathlib |

## What a production deployment adds

1. Warm workers: keep Mathlib mapped and reuse it across checks. Today a check loads it once per
   statement module, once for the proof, once for the audit and once for the replay; the last two
   run at the same time.
2. The A4 runner: Comparator with an independent kernel, working from an export of the proof, in a
   network-less container. It is the answer to a compiled module crafted against Lean's loader.
3. Environments beyond Mathlib: formal-conjectures (needed by 9,282 of the 22,417 imported proofs,
   see above), CSLib, Tau Ceti.
4. Release sweeps: on each Lean and Mathlib release, re-verify everything and record what broke.
5. Accounts, API keys, metering and billing.
6. A signed log head and an outside timestamp.

## Before 100,000 entries

The registry holds 22,417 entries. The layout above is sized for that and for a few times more.
These changes are known, measured in the first scale audit, and deliberately not made yet:

| Limit | When it bites | What to do |
|---|---|---|
| `entries.<h>.json` is one file of about 204 bytes per row; a publish call takes files up to 32 MiB | about 165,000 entries (and `roots` at about 179,000 problems) | Time segments of 4,096 rows, newest first, in a leaner encoding (no statement key, id as a suffix of the problem id, derivable titles dropped, delta-coded times: 64% smaller). Listed in the manifest. Old segments never change, so an import uploads one or two files |
| The index is parsed, filtered and sorted on the page's main thread | around 100,000 rows: sorts near one second, the first keystroke of a search two seconds, 180 MB of heap at ten times today's size | Hold the index in a Worker (fetch, parse, search, filter and sort there; return 50 rows). A registry head file of 256 rows lets the default list paint before the rest arrives |
| Search scans a haystack of every title, id, solver and model | same point | The Worker scan first. A prebuilt token index only when the text itself (about 130 MB at 100 times today's size) can no longer be downloaded |
| The importer scans every proof on every run | import time grows with the registry: 65 s today, linear | Cache the per-file result (lint, tactic profile, flags, excerpt) by the proof's SHA-256, the policy revision and the digest of `lint.py`; an hourly batch then costs seconds. Only the cheap fixes are in: one pass per file, worker processes, a faster length count |
| 256 detail shards by key prefix: one hour of imports touches almost all of them | publishing cost, from about 5 times today's size | Time-ordered packs written once, plus a small locator from key to pack. The manifest already carries `detail.bits` so the page can follow a change in shard count |
| The largest reduction tree is 2.7 MB in one file | already slow on a phone | Split a large tree by top-level reduction and load a branch when it is opened |
| Per-user store documents hold a whole list and are rewritten whole | about 1,000 to 2,900 requests per person; 25,000 documents per artifact | An `updated` field, bounded subscriptions per view, pruning on write. Past about 2,000 active users this needs the portable deployment |
| Verification cost | a sweep of the 13,135 checkable entries is about 95 CPU-hours at the measured overhead, more for real proof sizes | Warm workers; one process for audit and replay; `sample_sweep.py` to measure on ordinary proofs first |

Not planned, because measured and found useless: a columnar JSON index without the leaner
encoding, a virtual list in place of paging, a trigram index.
