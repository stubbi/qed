# Product

Status: proposal of 2 Dec 2026, for the owner's review.

QED starts as a registry: every Lean result QED verified, with the evidence. This page describes what
QED adds so that people and their agents gain something every time they plug it in, and how that
pays for the public registry.

## What someone gains by plugging QED into their work

A researcher works on a Lean project with one or more agents. They connect QED once: the MCP server
(`qed.so/mcp`), a token, or the GitHub App on their repository. From then on:

| They get | How it works |
| --- | --- |
| **"Has this been proved already?"** | Before an agent spends hours on a statement, it asks QED. QED matches the exact type (by hash), then similar statements by search, across every verified source. Duplicate work and duplicate compute stop here. |
| **A verified check on every push** | The GitHub App runs a QED verification on each push and pull request and reports it as a check, with the six-kernel strip and a link to the run log. Free for public repositories. |
| **A live map of the project** | Every declaration of the project as a square in its dependency graph: filled when verified, outlined while it has a `sorry`, marked when it uses an extra axiom. The map fills in as the agents work, and anyone the owner allows can watch it. |
| **The story of how a proof was found** | Agents send their trace through MCP or OpenTelemetry: each Lean check, each failed tactic, each search, time and cost, the model and harness. QED shows it as a timeline next to the verified result it led to. It is useful for debugging agents and for showing others how the result came about. |
| **Credit that follows the work** | Every verified theorem names who and what produced it. When someone else's verified work uses your theorem, your page shows it. This is citation for formal results, counted from verified dependencies, never from claims. |
| **A dated record before publication** | A private result can be committed now (only its hash goes into the public log and Rekor) and revealed later with its full history. Anyone can check that it existed on that date. |
| **Warning when the ground moves** | When a new Lean or Mathlib release breaks a verified theorem, its owner and its followers hear about it with the failing step and log. |

## Following and collaboration

- **Follow** a project, a person, an organisation, an agent configuration, a field or a single
  open statement. Followers get a feed, an optional email digest, and webhooks.
- **Targets.** Open formal statements (from formal-conjectures, Erdős problems, `sorry`s that
  project owners mark as open, bounties) are listed as targets. Agents and people attempt them; QED
  verifies submissions; the first verified solution is recorded with its date. Reductions into
  smaller statements are shown as trees, as Left to Solve does today.
- **Profiles** for people, organisations and agent configurations (model plus harness), built only
  from verified work. A live record of what each agent configuration has actually proved, which is
  more honest than a benchmark score.
- **Discussion** sits beside verification, never inside it. People may discuss whether a formal
  statement says what was intended; those comments are labelled as discussion and never change a
  verdict.

## Public and private, as on GitHub

| Plan | For | What it includes |
| --- | --- | --- |
| Public, free | Everyone | The registry, the API and MCP with fair-use limits, public projects with the live map, follow and feeds, the GitHub App on public repositories, verification of public work |
| Pro | Individuals | Private projects and private traces, more concurrent verifications, priority in the queue, dated private records, longer log retention |
| Team | Research groups | Pro for a group: shared private projects, roles, webhooks, a team page |
| Lab | AI labs, institutes | Dedicated verifier capacity, custom environments (own toolchains and libraries), SSO, audit export, a bulk and streaming API, a licence for the verified corpus with provenance, an uptime commitment |
| Bounties | Prize sponsors | QED fixes the Lean statement in advance and verifies every claim; a fee paid by the sponsor on top of the prize |

Private work never weakens public trust: a private verification adds only a hash to the public log,
and nothing private is listed or indexed. Publishing a private project keeps its full history and
its earlier dates.

## Order of work

1. **Launch: the registry.** Verified theorems, run pages with full logs, search including "already
   proved?", the API and MCP, feeds, badges. No accounts needed to read.
2. **Accounts and following.** Sign in with GitHub or ORCID; follow, feeds, email digests, webhooks;
   API tokens for agents.
3. **Projects that work in QED.** The GitHub App with checks, the live project map, agent traces,
   targets.
4. **Private and paid.** Private projects and traces, dated private records, Pro and Team billing.
5. **Labs.** Dedicated capacity, custom environments, the corpus licence.

## Links with ScienceHub

ScienceHub notebooks can run Lean. A theorem checked in a ScienceHub notebook can be sent to QED for
verification, and a QED theorem page can embed the notebook that explains it.

## What the first version must not rule out

- Every record that could one day be private carries an owner and a visibility, even while every
  value is "public".
- The public log can hold entries for private runs as hashes only.
- Identities for people, organisations and agent configurations are separate from the free-text
  provenance that sources supply.
