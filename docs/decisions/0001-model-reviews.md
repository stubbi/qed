# 0001: Model reviews of statements are labelled opinions, never verdicts

Date: 2 Dec 2026. Status: accepted by the owner.

## Context

Lean checks that a proof proves its formal statement. It does not check that the formal statement
says what the authors claim in prose. That gap is where most disputes about machine-made results sit:
a statement with an extra hypothesis, a definition that differs from the usual one, notation that
changes meaning. An audit cited in the Prove2Me paper found about 43% of proved statements faithful.
Readers want help with this question, and models answer it well enough to be useful and badly
enough to be wrong.

## Decision

- QED runs model reviews of statements as a separate layer. A review reads the Lean statement, every
  definition it depends on outside Mathlib, the notation in scope, and the authors' prose (paper,
  README, docstring), and says whether the statement appears to match, with its reasons.
- Every review names the model, its version, the provider, the prompt version, the date and a hash of
  its inputs. The full review is public for public entries.
- At least two models from different providers review each result that gets a review. The page shows
  each review and whether they agree. A review never changes the verified status, the kernel strip or
  any count of verified results, and no page calls it a check.
- Reviews run on QED's own worker as jobs, within a monthly budget the owner sets. Scope at first: the
  main results of each project and every formalization QED makes itself. Mathlib's own declarations
  are reviewed by Mathlib's maintainers and are not reviewed by models.
- A new model version may review again; old reviews stay with their dates.

## Consequences

- Principle 2 and the statement-fidelity rule in AGENTS.md change to allow labelled reviews.
- The schema needs a `reviews` table keyed by entry, model and prompt version, written only by the
  worker.
- Model keys live in 1Password; the worker's egress gains the providers' API hosts.
- Cost grows with the number of reviewed results; the budget caps it and the queue says when a review
  waits for budget.
