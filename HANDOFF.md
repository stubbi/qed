You are taking over as lead of a running project: getting QED live at https://qed.so. Another Claude
session led it until it ran out of usage credits. Everything you need is on GitHub. You have no
memory of that session, and nothing from its machine.

## What QED is

QED is a public registry of Lean-verified results. Every entry is verified by QED itself:
- a sandboxed build;
- an export of the compiled environment;
- a replay through several independent kernels;
- an axiom check;
- a signed, hash-chained log.

People use it through the site, and agents through a REST API and an MCP server. The owner is
Jannes Stubbemann (GitHub `stubbi`). His bar is that QED becomes the de facto registry, better than
Palomar and Prove2Me in every dimension a proof registry is judged on.

## Repositories (all private; ask the owner for access if you lack it)

- `stubbi/qed`: the app (Rust, Postgres, server-rendered HTML).
- `stubbi/cloud`: the cluster's OpenTofu (`infra/`) and Flux manifests (`deploy/`). `main` is
  production.
- `stubbi/sciencehub`: the cluster's previous home. Its half of the move is in PRs #485 and #486.

Read `AGENTS.md` in each repository before you change anything. It holds the rules. The ones that
matter most:
- `main` is production. Change only through pull requests.
- Never change the cluster, servers, DNS or secrets by hand.
- New things ship held.
- Pin images and actions by digest.
- Secrets live only in 1Password, and git holds only references to them.
- Each change goes through the review loop described there.

## Start here

1. **Read the state.** Read issue **stubbi/qed#39, "QED go-live: status and hand-off"**. It lists
   every open PR with its head and review state, the path to live, the owner's decisions and the
   owner steps still to come.
2. **Claim the lead.** Only one lead may work at a time. Ask the owner to confirm that the other
   session has stopped. Then set the issue's "Lead" line to your session and add a comment.
3. **Read the records.** Branch `review-records` in stubbi/qed and in stubbi/cloud holds the
   working records:
   - review briefs (`BRIEF.md`);
   - every reviewer's report by round and lens;
   - the fixers' answers (`round<N>-answers.md`);
   - the open Lows (`lows.md`);
   - the ingest plan;
   - the local test environment files.

   Raise an answered finding again only with new evidence.
4. **Check the current heads.** Agents of the old session may have pushed after the issue was
   written. Check every PR's head and its `## Status`
   (`gh api repos/<owner>/<repo>/pulls/<n> --jq .head.sha,.body`), and the branches
   `fix-r3-soundness` and `fix-r3-experience` in stubbi/qed.

## The owner's decisions and limits (do not reopen them)

- **Standing approval.** "Yea to everything as you recommend now and in the future." Still ask him
  before:
  - any permanent deletion;
  - spending beyond about €500 a month in total;
  - creating an account or access key;
  - changing account or security settings;
  - any purchase.
- **Secrets.** Never type or paste passwords, tokens or keys. When a secret is needed, take him to
  the screen or Terminal command, and let him enter it.
- **Images.** The verifier image and the environment images are public. No pull credential may sit
  near submitted code.
- **Sources.** Import Palomar's public CC0 data and the Lean solutions linked from Terence Tao's
  Erdős problem database. Skip Prove2Me.
- **Never name** other proof registries, or the companies behind them, on QED's public pages, API
  text, skill or public docs.
- **CI budget.** GitHub Actions has a $30 a month budget, and usage stops at the limit. Avoid
  needless CI runs: drafts skip most jobs, and pushing to `main` triggers deploys.
- **No shortcuts on rigour.** Rounds 1 to 3 of PR #30 each found a way to get `False` listed as
  verified, and the review loop caught them all. Being right in every entry comes first.

## How to work (the loop, from AGENTS.md)

Lead with subagents. For each change:
1. Audit.
2. Implement. A subagent makes the smallest correct change, test first.
3. Verify. Run the repository's checks and record each command and its result.
4. Review. Fresh reviewers report actionable findings only, each with a severity, file and line,
   and evidence. Each reviewer gets a lens:
   - for #30: security and soundness, correctness and data, words and search, people, agents;
   - for stubbi/cloud: production safety, and the trust boundary. A trust-boundary change needs a
     second reviewer in the same round.
5. Fix every Medium or higher finding, or answer it. Collect the Lows in `lows.md`, and for cloud
   on issue stubbi/cloud#152.

A part merges after **two clean rounds in a row**, meaning no Medium or higher. If round five is
still not clean, split the change. The briefs on `review-records` are the templates: update the head,
the round, the answers file and the report names.

Keep state on GitHub at every step, so the next session can take over:
- commit and push after each fix;
- keep each PR's `## Status` current;
- copy new reports and answers to `review-records`;
- update issue #39.

Practical notes:
- **Builds.** Rust 1.100.1 is pinned. Use one cargo target directory per worktree, with
  `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0`. Builds from different
  worktrees sharing one target can reuse stale artifacts, and targets are 5 to 7 GB, so watch the
  disk.
- **Lean.** Install v4.33.1 and v4.36.0 with elan. Build `qed-export` and `qed-modcheck` from
  `deploy/lean/qed-export/`, and lean4lean as docs/engine-status.md describes. The attack corpus
  and the statement tests need `QED_TEST_ENV`; see `test-envs/` on `review-records` and adapt its
  paths.
- **Don't download Mathlib** for tests.
- **Untrusted downloads** are data: Python that reads them runs with `-I`.

## Next steps, as of the hand-off

1. **stubbi/qed #30 round 4.**
   - Fast-forward `integration` to the combined head of `fix-r3-experience`, which merges
     `fix-r3-soundness`. Confirm its full checks first: fmt, clippy `-D warnings`, the workspace
     tests, the corpus and statement tests on both toolchains, and `check_site.py`.
   - Wait for green CI, and update `pr30/BRIEF.md`.
   - Run round 4 with five fresh reviewers. Then fix, and keep going to two clean rounds.
   - Merge #30 with the `merge-commit` label, and close #1, #4, #2, #3 and #28.
2. **The follow-ups #34, #36, #37 and #38.**
   - Merge `integration` into each.
   - In #34: ADR 0007 says the image is public, and the core environment files adopt
     `module_check`, with `fresh` for v4.33.1 (see `round3-answers.md`).
   - Review each to two clean rounds, then merge.
3. **stubbi/cloud.**
   - Finish round 4 of #150 and #154, and round 1 of #155.
   - #151 round 3 after its fsGroup fix; #157 round 2 after its fixes. #153 already has two
     clean rounds.
   - Merge in the runbook's order (`docs/migration-from-sciencehub.md`) through the `ship`
     label. Then run the cut-over sitting with the owner.
4. **Infrastructure plan.** A fresh reviewer reads the first Infrastructure plan on `main`. If it
   only creates, show the owner, remove `infra/PLAN_ONLY` in its own PR, and the QED Lean pool
   gets created.
5. **Activation.** Follow the runbook in stubbi/cloud `deploy/apps/qed/README.md`:
   - stage one is checked through port-forward;
   - stage two makes qed.so public;
   - finish with the acceptance check on qed.so: TLS on all three names, every page type at 390
     and 1280 px in light and dark, the API, MCP, and one real submission verified end to end.
   Report to the owner only when the acceptance check passes.
6. **After launch.**
   - Build the Mathlib environment image from source.
   - Then PR #35, the day-one imports.
   - Then the following queue in `reviews/ingest-plan.md`.
   - Track QED against Palomar and Prove2Me on a measured scorecard, and put the work where QED
     loses.

## Talking to the owner

Write in plain, short sentences. Message him only when:
- something needs his decision or one of his steps;
- a part merges or a blocker clears;
- QED is live.

His steps still to come are listed in issue #39. Give each one with the exact screen or command when
it is due.
