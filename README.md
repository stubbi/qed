# Review records for QED's go-live (not code; never merged)

This branch keeps the working records of the review loop for stubbi/qed, so that another session can
pick up the work after a crash or a hand-off (handbook ADR 0034 in stubbi/sciencehub; AGENTS.md
"Work survives a crash"). The lead updates it at the end of each round.

- `reviews/pr30/`: PR #30 review briefs (`BRIEF.md`), reports by round and lens (`round<N>-<lens>.md`),
  the fixers' answers (`round<N>-answers.md`), open Lows (`lows.md`) and evidence.
- `reviews/ingest-plan.md`: the plan for filling the catalogue after launch.
- `reviews/web-pass1/`, `reviews/platform-scan/`: earlier reviews of the web branch.
- `test-envs/`: the environment files the local tests used (`QED_TEST_ENV`). Their paths point at the
  old session's disk (`/home/claude/qed-tools`, `/home/claude/lean/elan`); rebuild the tools they name
  (Lean v4.33.1 and v4.36.0 with elan, `qed-export` and `qed-modcheck` from `deploy/lean/qed-export/`,
  lean4lean) and change the paths.

The current state of the work is in issue "QED go-live: status and hand-off" and in each pull
request's `## Status`.
