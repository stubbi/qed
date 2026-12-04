# Model reviews of statements

Lean checks that a proof proves its formal statement. It does not check that the statement says
what the authors claim in prose. A model review asks two models from different providers that
question ([ADR 0001](decisions/0001-model-reviews.md)). The crate `qed-review` runs the reviews;
the worker calls it, and the site shows the results.

## A review is never a verdict

A review is an opinion. It never changes a theorem's status, its kernel strip, its attestation or
any count of verified results, and no page or API response calls it a check. The code holds this
in three places:

- `qed-review` reads theorems only through the `InputSource` trait that the worker implements, and
  writes only the four review tables. No other file of the crate holds SQL.
- `migrations/0202_trust_reviews.sql` creates no trigger, rule, function or view, writes no table
  but its own, and has foreign keys only between review tables.
- `crates/qed-review/tests/schema.rs` fails if the migration or the crate's SQL names another
  table. With `DATABASE_URL`, `tests/pg.rs` checks the live schema and runs two reviews that call a
  verified theorem unfaithful beside it; every table outside the review tables keeps its exact
  content and the count of verified theorems stays the same.

## The prompt

| | |
| --- | --- |
| Version | `statement-review/1` |
| File | `crates/qed-review/prompts/statement-review-v1.md` |
| SHA-256 | `7a52ef6dcd1f4d6d215fc0c4dc3d1a4b80b7250904220c7e69a569d5d40170a0` (`sha256sum` of the file) |
| Answer schema | `crates/qed-review/prompts/statement-review-v1.schema.json`, also printed in the prompt |

A prompt version is never edited. A test pins the SHA-256, so a change fails until it becomes a
new file and a new `PROMPT_VERSION`. Old reviews keep the version they were asked with. A queued
request for a version the build no longer runs fails with `prompt_retired`.

A review reads four inputs:

| Input | Source in QED |
| --- | --- |
| `statement` | the Lean statement QED checked |
| `definitions` | the Lean source of every definition the statement uses outside Mathlib |
| `notation` | notation, instances and coercions in scope declared outside Mathlib |
| `prose` | the authors' text: paper (with the theorem's number), README, docstring |

The user message puts each input in a block fenced by a boundary taken from the inputs' SHA-256.
An author cannot write that boundary into their own text, so text in the inputs cannot end a block
early. The prompt says that everything in the blocks is data and that instructions inside it are
not followed. A theorem without prose fails with `no_prose`: there is nothing to compare.

## The answer

```json
{"faithful": "no", "summary": "…", "issues": [{"kind": "extra_hypothesis", "explanation": "…",
  "quotes": [{"source": "statement", "text": "(h : 2 < n)"}]}], "confidence": "high"}
```

`faithful` is `yes`, `no` or `unclear`; `confidence` is `low`, `medium` or `high`. Each issue
has a kind (`extra_hypothesis`, `missing_hypothesis`, `different_definition`, `notation`,
`different_conclusion`, `different_object`, `other`), an explanation and one to five quotes.

Both providers are asked to follow the schema. `parse_output` checks again and refuses:

- anything other than one JSON object, such as a code fence or text around it;
- unknown or duplicate fields, missing fields, values outside the enums;
- an empty or overlong summary (1,000 characters), explanation (2,000) or quote (500);
- more than 20 issues, an issue without quotes, a `no` without an issue;
- a quote that does not appear in the block it names. White space may differ; nothing else may.

A refused answer is stored with outcome `off_schema` and its reason, because it was billed, and
the request is tried again. Refusals and answers cut off by the token limit are stored the same
way as `refused` and `truncated`. Readers see only outcome `valid`.

## Providers

| Provider | Request | Model version recorded from |
| --- | --- | --- |
| Anthropic | `POST https://api.anthropic.com/v1/messages`, `anthropic-version: 2026-10-21`, the answer schema in `output_config.format`. No `temperature`: that API version refuses it | the response's `model` |
| OpenAI | `POST https://api.openai.com/v1/responses`, the schema in `text.format` with `strict: true`, `store: false` | the response's `model` |

Each call has a timeout (`QED_REVIEW_TIMEOUT_SECS`, 300 s by default) and a 10 s connect timeout.
Answers that mean the provider did not process the request (429, 500, 502, 503, 529) are sent
again up to twice, after `Retry-After` or one to two seconds, at most 60 s. A timeout is never
sent again inside a call, because the provider may have billed it; the request is retried at its
next attempt instead. `FakeProvider` answers from a script for tests and a development stack.

## What a review record holds

`reviews` keeps every answered call: theorem and statement hash, provider, model, model version,
prompt version and SHA-256, inputs SHA-256 (canonical JSON, RFC 8785), outcome, `faithful`, the
parsed answer, the raw text, the error, input and output tokens, the cost, the provider's response
id, and when it started and ended. A new model, or a new prompt version, is a new request; old
reviews stay with their dates.

## Agreement

After each valid review, `agreements` compares the latest valid review of every provider for the
same statement and prompt version, in pairs. Two providers agree when their `faithful` answers are
equal. Each pair is stored once in `review_agreements` with both answers.

## The monthly budget

Amounts are whole micro-dollars (1 USD = 1,000,000). Before a call, the review holds its worst
case in `review_budget_months`: one input token per byte of prompt and message (Lean source is
full of three-byte symbols), plus `QED_REVIEW_MAX_OUTPUT_TOKENS`, at the configured list prices.
The hold and the request's move to `running` happen in one transaction, and only if spent plus
held plus the new hold fits in the month's budget. After the call the hold is replaced by the
billed tokens at the same prices.

- A call that failed without an answer that could be billed (refused key, 429, 5xx) costs nothing.
- A timeout, or an answer that could not be read, counts its whole hold as spent.
- A worker that stopped during a call leaves a `running` request; when its lease runs out, its hold
  counts as spent and the request is queued again.

A review that does not fit waits in state `waiting_budget` until the first day of the next month
(UTC), with the reason on the request, for example:

```text
budget_exhausted: the review budget for December 2026 is $100; $99.91 is spent and $0 is held by
running reviews; this review needs up to $0.179024. It waits until 1 January 2027.
```

With a budget of zero nothing runs. As an example at Anthropic's list price for
`claude-opus-5-5` on 2 Dec 2026 ($4 and $20 per million input and output tokens), a review with
5,000 input and 1,500 output tokens costs $0.05. Its hold before the call is $0.16 for 8,000
output tokens plus $0.000004 for each byte of prompt and message.

## States

| State | Meaning | Next |
| --- | --- | --- |
| `queued` | Due at `next_attempt_at` | A batch claims it |
| `waiting_budget` | The month's budget cannot hold its worst case | Tried again on the first of the next month |
| `running` | Budget held, the call is out | `done`, or `queued` again |
| `done` | A valid review answered it (`review_id`) | Nothing |
| `failed` | Out of attempts (`QED_REVIEW_MAX_ATTEMPTS`, 3), or an error that does not go away by itself | `ReviewService::request` queues it again with fresh attempts |

Every `failed` and `waiting_budget` request carries `code: message` in `reason`. The codes and
their next steps are in `crates/qed-review/src/error.rs`.

## The tables

`migrations/0202_trust_reviews.sql`: `review_requests` (one per theorem, statement, provider,
model and prompt version), `reviews`, `review_agreements` and `review_budget_months`. All are
written only by `qed-review`.

## Wiring it in

### The worker

Built in `crates/qed-worker/src/trust.rs`, run by `qed-worker serve`:

- At start-up: `ReviewSettings::from_lookup(|k| std::env::var(k).ok())`. `None` means reviews are
  off and nothing below runs. Otherwise `ReviewService::new(Arc::new(PgReviewStore::new(pool)),
  settings.providers()?, settings.prices, settings.service)`.
- Which theorems get a review is policy (ADR 0001): the main results of each project and every
  formalization QED makes itself, never Mathlib's own declarations. QED does not mark main
  results yet, so nothing is requested by itself: `qed-worker request-review --project … --name …`
  calls `ReviewService::request` for one listed theorem. It is idempotent.
- Every five minutes: `run_due(&registry, now)`. `Registry` implements `InputSource` with the
  statement QED checked, the definitions of the same run that the statement uses (the project's
  own, so outside Mathlib) with their types, and the docstring as prose. Definition bodies,
  notation, READMEs and papers are not recorded yet, so a review sees less than ADR 0001 asks
  for, and a theorem without a docstring fails with `no_prose`.
- Not built: metrics and alerts: reviews done, waiting and failed per run (`RunReport`), spend this
  month against the budget, a failed request with code `provider_unauthorized` or
  `provider_bad_request`, spend above 90% of the budget before the 25th. The runs log their counts.

### The site, the API and MCP

- The theorem page shows valid reviews apart from the verdict, below the statement and its kernel
  strip, under "Model reviews". Each names the provider, the model and its version, the prompt
  version and the date, with the model's summary, and the section says whether the providers
  agree. Not built yet: a link to the full answer.
- Words: "Model review", "the model says the statement appears to match" or "does not appear to
  match". Never "verified", "checked" or "confirmed" about a review.
- In the API and `get_theorem`, `model_reviews` (`note`, `agree`, `items`) sits beside `status`,
  never inside it. Search filters and verified counts ignore reviews. `crates/qed-web/tests/trust.rs`
  checks this.

### The cluster (`stubbi/cloud`)

- Egress from the worker to `api.anthropic.com` and `api.openai.com` on 443.
- 1Password items `qed-anthropic` and `qed-openai`, each with a field `api-key`, mapped to
  `QED_ANTHROPIC_API_KEY` and `QED_OPENAI_API_KEY` for the worker only.

## Configuration

Reviews are off unless `QED_REVIEWS_ENABLED=true`. Then every variable without a default is
required. The owner approved these starting values on 2 Dec 2026: a budget of $100 a month,
`claude-opus-5-5` from Anthropic, and an OpenAI model picked from OpenAI's pricing page when reviews
are turned on. At $0.05 a review, $100 pays for at most 2,000 Anthropic reviews a month, fewer with
the OpenAI review beside each.

| Variable | Default | Meaning |
| --- | --- | --- |
| `QED_REVIEWS_ENABLED` | `false` | |
| `QED_REVIEW_MONTHLY_BUDGET_USD` | none | `100` is the starting production value |
| `QED_ANTHROPIC_API_KEY`, `QED_OPENAI_API_KEY` | none | From `qed-anthropic` and `qed-openai` |
| `QED_ANTHROPIC_MODEL` | none | `claude-opus-5-5` in production |
| `QED_OPENAI_MODEL` | none | Chosen when reviews are turned on, from OpenAI's pricing page of that day. Required; the code has no default |
| `QED_ANTHROPIC_PRICE`, `QED_OPENAI_PRICE` | none | USD per million input and output tokens: `4:20` for `claude-opus-5-5` on 2 Dec 2026; OpenAI's from the same page as its model |
| `QED_ANTHROPIC_ENDPOINT`, `QED_OPENAI_ENDPOINT` | the providers' API hosts | Only `http://127.0.0.1` is accepted besides them, for tests |
| `QED_REVIEW_TIMEOUT_SECS` | `300` | Per call, at most 1,500 |
| `QED_REVIEW_MAX_OUTPUT_TOKENS` | `8000` | Also the output part of the hold |
| `QED_REVIEW_BATCH_SIZE` | `10` | Requests per run |
| `QED_REVIEW_MAX_ATTEMPTS` | `3` | |

## Turning reviews on

1. The owner creates the 1Password items `qed-anthropic` and `qed-openai`.
2. The OpenAI model and its price are read from OpenAI's pricing page on the day and written into
   the worker's configuration with the Anthropic ones.
3. The worker wiring is merged and deployed with reviews off.
4. `stubbi/cloud` gives the worker egress to `api.anthropic.com` and `api.openai.com`, and maps the
   keys and settings, with `QED_REVIEW_MONTHLY_BUDGET_USD=100`.
5. One review of a known theorem with a budget of a few dollars; its record, cost and agreement are
   read before `QED_REVIEWS_ENABLED=true` stays on.

## Not verified

- No call has reached Anthropic or OpenAI from this code. The tests use a local HTTP server built
  from the providers' API references (read on 2 Dec 2026). The first check is one review of a
  known theorem with real keys and a small budget.
- Whether the OpenAI model picked at enablement accepts the schema with `strict: true` as written.
  Step 5 above checks it.
