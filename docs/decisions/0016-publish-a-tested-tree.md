# 0016. Publish a merge whose exact tree pull request CI tested

Status: accepted, 7 December 2026.

## Context

A change took about an hour from merge to production. Seventeen minutes of it was CI running
again on the merge commit, which the Images workflow waited for. Its gate
(`scripts/check-merged-pr.sh`) did not trust pull request CI: that CI tests GitHub's merge of
the head onto `main` at the time it ran, and a green head says nothing about which tree that
merge had. A merge can land on a `main` that moved since, and then the published tree is one
no CI saw.

## Decision

CI names the tree it tested. Its job `tree` reads `HEAD^{tree}` of the checkout every job of
the run uses, and its job `tested <tree>` needs every other job, so it exists only when all of
them passed on that tree. The gate's rule 4 accepts the pull request's CI run when it has a
successful job `tested <tree>` for the merge commit's own tree: the bytes that ship are the
bytes that passed. Otherwise the gate waits for CI on the exact `main` commit, as before.

Rules 1 to 3 do not change: the commit is the tip, something it publishes changed, and a pull
request merged it with every check and every required job green.

## Consequences

- When `main` did not move between the pull request's CI run and its merge, Images starts at
  the merge, about 17 minutes sooner. When it did move, nothing changes.
- CI still runs on every push to `main`, keeps `main` honest, and fills the build cache. A
  release that started before it imports the previous cache.
- The tree name comes from a run of the pull request's own code, like every other check the
  gate reads. The gate catches mistakes; it does not stop a writer who means harm
  (`docs/deployment.md`).
- `scripts/tests/test_check_merged_pr.py` covers the tested tree, another tree, a tested job
  that did not succeed, and a failed required job beside a tested tree; `mutate.py` checks
  those tests catch each weakening.
