# Integration

How the component branches were brought together on branch `integration` (pull request #30), what
conflicted, how each conflict was resolved, and what was changed so that the parts work as one.
Newest step last.

## Order and heads

| Step | Branch | Pull request | Head merged |
| --- | --- | --- | --- |
| 1 | `docs-ambition-scale` | #1 | `4c0abf8` |
| 2 | `docs-product-direction` | #4 | `f119ef7` |
| 3 | `engine` | none | `565528c` |

Every step is a merge commit (`git merge --no-ff`); nothing was rebased or squashed.

## Step 1 and 2: the docs

No conflicts. #4 is stacked on #1.

## Step 3: engine

No textual conflicts. One clash of meaning:

- **Two ADRs numbered 0001.** The engine added `docs/decisions/0001-verification.md`; #4 added
  `0001-model-reviews.md` and `0002-dois.md`, which the owner accepted and which other docs cite as
  ADR 0001 and ADR 0002. The engine's record became `0003-verification.md`, and its three
  references (`docs/verification.md`, `crates/qed-worker/src/pisa.rs`, `docs/engine-status.md`)
  follow. Its open point about AGENTS.md's Checking row is closed: #1 changed that row to say that
  `qed-verify` Jobs give every verdict.
