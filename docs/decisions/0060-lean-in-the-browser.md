# 0060: Lean in the browser for the course

Status: proposed, 20 Dec 2026, from the owner's request of 19 Dec 2026. Amends ADR 0014
(consequences: what a check costs and when a learner hears back). Touches nothing that decides a
verdict: QED's own check stays the only one that counts. Work 2 moves the export parser into a
crate of its own, which is the trust boundary, so its pull request waits for the owner's review.

## Context

A course check today is a private native draft: the job queue, a sandboxed build, the export,
the kernels and the axiom check (ADR 0014). The page says a check "takes a minute or two"
(`web/static/learn.js`). A learner tries a proof many times, and a loop that long is too slow to
learn with. ADR 0055's interactive tier brings a server check down to seconds, which is still
too slow for a check after every edit, and every try would cost the servers a build.

The owner's direction (19 Dec 2026): two levels. Lean runs in the learner's browser and checks the
file as they type, as the Lean playground does. When the browser accepts it, the learner submits
it, and QED checks it again on its servers. Only that check counts. The playground at
live.lean-lang.org checks again on every edit too, but it runs Lean on its server and talks to the
page over a WebSocket.

What is known about Lean in WebAssembly, measured or read on 19 and 20 Dec 2026:

- Lean has published no wasm build since v4.16. Three open upstream pull requests bring it back:
  leanprover/lean4#16135 (the CI job), #16142 (Emscripten 6.0.13) and #16149 (a symbol table in
  the module in place of `dlsym`, which cuts the start from 236 s to 5 s and `lean.js` from 113 MB
  to 201 KB).
- cauli/lean4 `reinstate-wasm` (Apache 2.0) runs a pthread build of Lean 4.33 at lean.cau.li.
  Measured there in Chrome on a 12-core laptop: the library arrives in about 10 s (26 MB in four
  packs), importing `Init` (629 modules) and the first check take 127 ms, and each later check of
  a file of five or six theorems takes 14 to 106 ms. The page is cross-origin isolated.
- live-codes/browser-lean reports a build without threads, on a page without isolation. Its first
  check takes 54 to 79 s, because a task manager with no workers ran every queued task, 8 tasks and
  134 s, before it answered.
- The course's 54 Lean tasks without `needs` import only `Init`. The other 22 import Mathlib.

## Decision

### 1. Two levels, and only QED's check counts

The browser checks the file after each pause in typing and shows Lean's messages, the goal at
the cursor and whether the task's rules hold. That answer is advice. The learner's Submit sends
the region to QED, which checks it as today (ADR 0014, docs/learn.md "What counts as solved").
Progress, squares and certificates come only from QED's check. A browser that is wrong, slow or
missing never changes a verdict, and never stops a learner from submitting.

### 2. The same Lean, built for wasm32

The browser runs Lean at the course's toolchain (v4.36.0, 611c117b), compiled to wasm32 with
Emscripten 6.0.13. `deploy/lean-browser/build.sh` applies four patches, each one explained at its
top:

1. The wasm build of the three upstream pull requests, ported to v4.36.0.
2. C definitions whose parameters differ from their Lean declarations, which wasm turns into
   traps, and 8-byte scalar literals on a native 32-bit stage0.
3. QED's module: `QedBrowser.lean` and `qed_browser.c`, linked without a `main` into
   `qedlean.js` and `qedlean.wasm`.
4. For the build without threads: a task manager with no workers. A thread that waits for a task
   runs queued tasks until it has a value, the awaited task first. A task nobody waits for never
   runs.

`qed_init` imports what a file without a header imports, once. `qed_check` elaborates one file
from that environment, one command after another with `Elab.async` off, and returns the
messages, the goals at a position and timings as JSON. The file is the one QED checks:
`Course::file` composes it on the server (decision 4).

### 3. Two builds until the numbers decide

| build | memory | a page needs | known first check |
| --- | --- | --- | --- |
| `threads` | shared, 4 Lean workers | cross-origin isolation (COOP and COEP) | 127 ms (lean.cau.li) |
| `single` | not shared | nothing | 54 to 79 s, before patch 4 |

Cross-origin isolation breaks the episode's YouTube player in Safari and Firefox. Chrome and Edge
embed it with `<iframe credentialless>`. CI builds both and benches both (decision 6). The
owner chooses between them, and between isolating only task pages or every course page, with
those numbers in hand.

### 4. The rules in the browser are QED's rules

The browser's verdict must predict QED's, so it runs QED's own Rust code, compiled to wasm: the
course's file builders, the export parser and its hashes, and `learn_rules` up to (not including)
the kernel count. Lean in the tab adds the LeanExport NDJSON of the file to its answer, the same
export the verifier reads. Work 2 moves that code into a crate without IO, which QED's server
uses as well. A CI job checks every task's reference, solution and starter through both paths and
fails when a declaration hash differs.

### 5. How the page loads it

Lean loads when a learner first focuses or edits a Lean task, never with the page. The bundle
(module, library and `manifest.json` with every file's size and SHA-256) is served from
`/lean/{bundle-sha}/` with a one-year `immutable` cache, precompressed. It is built by CI and
published as an image of static files; an initContainer copies it next to qed-web. The CSP of
`/learn/` pages adds `'wasm-unsafe-eval'` to `script-src`, nothing else.

Without WebAssembly or a Worker, after a failed load, for a task with `needs` or when the
manifest's toolchain is not the course's, the page works as today: the learner submits and waits
for QED. Without JavaScript the forms still post.

### 6. Budgets

For the browser check to replace the wait, CI's bench (`deploy/lean-browser/bench.mjs`, every
course file twice in one session) must show, on a GitHub runner under Node.js:

- start, from loading the module to `Init` imported: 4 s or less
- a check: 1 s or less at the 95th percentile
- wasm memory: 1 GiB or less
- first download: 50 MB or less, compressed

The bench reports each one. A budget it misses is reported to the owner with the numbers before
the site work (Work 3) starts.

## Consequences

- A learner hears from Lean about a second after they stop typing, once Lean has loaded. Failed
  tries never reach the servers, so most course checks QED runs are proofs that hold.
- QED still checks every submitted file in full. Nothing about verdicts, squares or certificates
  changes.
- The first visit to a task downloads the bundle: about 45 MB for the build of lean.cau.li, cached
  afterwards. Phones are the open risk; Save-Data gets a button that names the size first.
- QED carries four patches on Lean until upstream ships a wasm build, and rebuilds the bundle
  when the course moves to a new toolchain. `build.sh` refuses a toolchain other than the
  course's.
- The 22 tasks that need Mathlib keep today's flow. Mathlib in the browser (community builds
  report about 460 MB) is a later decision.

## Alternatives considered

- **Only the interactive tier (ADR 0055).** Seconds per check, and a server build for every try.
  The tier stays, for the submit.
- **A Lean server per learner, as the playground runs.** Fast, and a process and its memory per
  open task on our side. That is the cost this ADR moves to the learner's machine.
- **A browser verdict that counts.** A page can be changed by its user, so it can only advise.

## Work

0. This ADR, docs/learn.md, and ADR 0014's consequences.
1. `deploy/lean-browser/` and `.github/workflows/lean-browser.yaml`: the patches, both builds, the
   bench over the course, and `crates/qed-web/examples/course_files.rs`, which writes the course's
   files as QED composes them. In this pull request.
2. `crates/qed-learn`: `learn_rules`, the export parser, the course listing, the file builders and
   `explain`, moved without change and built for `wasm32-unknown-unknown`, with
   `evaluate` split at the kernel count. Owner's review.
3. The site: `check.json` per task (never the solution), the bundle's route, the CSP, the worker
   and the page's states (docs/learn.md, "Checking in the browser").
4. Production: the bundle image, the initContainer in stubbi/cloud, and a rollout behind
   `?lean=browser` first.
