# MCP server

QED serves the Model Context Protocol at `https://qed.so/mcp` over streamable HTTP, built on the
official Rust SDK (`rmcp` 3.12). It needs no sign-in. A browser that asks `/mcp` for HTML gets the
docs page; MCP clients get the server.

## Connect

```sh
claude mcp add --transport http qed https://qed.so/mcp
```

Clients that read a JSON configuration:

```json
{"mcpServers": {"qed": {"type": "http", "url": "https://qed.so/mcp"}}}
```

The server is stateless (no `Mcp-Session-Id`), so any replica answers any request, and it prefers
plain JSON answers. It accepts the protocol versions `rmcp` knows; a client asking for 2026-07-28
in `initialize` is answered with 2025-11-25.

## Records and polarity

Theorem records and search items carry `polarity`. `disproof` means QED verified that the
statement `name` refers to does not hold: `statement` is its negation, and `status: verified` is
the status of the disproof. An agent reports it as "a disproof of `name`", never as `name`
verified. With `detail: "full"`, `summary` says what QED verified and when in one sentence. Every
theorem record and list item carries `polarity` whatever `detail` says, and the MCP `instructions` and the
`search_theorems`, `get_theorem` and `find_statement` descriptions explain it. Resources
(`resources/list`) describe each theorem with the `summary` sentence.

## Detail

The tools that return theorems, runs, projects and submissions take `detail`, `concise` or `full`.
Lists (`search_theorems`, `list_project_theorems`, `find_statement`, `find_statements`,
`get_theorems`, `list_projects`, `list_renames`) are concise unless asked otherwise; `get_theorem`,
`get_verification`, `get_project` and `get_submission` are full.

Since December 2026 the list tools answer concise items. Pass `detail: "full"` for the earlier shape,
with `slug`, `api_url`, `verification`, `summary`, the dates and kernel counts (and a project's
repository, licence, source, commit and toolchain). A client that reads `items[].verification.id`
or `summary` from `search_theorems` must pass it.

A concise theorem has `project`, `name`, `url` (its page), `statement`, `status`, `checked_at`
(the date of the run behind the status), `polarity`, `nonstandard_axioms` and `deprecated` (the
project's own deprecation, or null). A concise record also has `version` and
`redirected_from`: a renamed name in `get_theorems` answers the record of the name it continues
under, with `redirected_from` naming the one asked for, and an old name whose old record answers
has `version` set. `full` adds the ids and evidence that follow-up calls take, and for a record
everything `get_theorem` gives. A concise rename has `project`, `from`, `to`, `to_url`, `redirects`, `log_seq`,
`recorded_at` and `taken_back`. A concise
verification has `id`, `url`, `result`, `reason`, `finished_at`, `subject`, `kernels`, `sealed`
and `poll_after_seconds`. A concise project has `slug`, `name`, `page`, `verified_theorems`,
`conditional` and `last_verified_at`. A concise submission has `state`, `finished`, `reason`,
`queue_position`, `poll_after_seconds`, `running`, `listed` and `not_listed`. A concise answer of
`find_statement` leaves out `note`. Every record keeps its status and the date of the run behind
it, and every theorem record and list item its `polarity`. A theorem record keeps `version` and
`redirected_from` in every detail, null unless set: `version` says the record is an earlier
statement, and `redirected_from` names the renamed name a call asked for. The description of each tool's `detail` argument lists what `concise` sends; it is
generated from the same marks on the Rust types as the output schema
(`crates/qed-web/src/select.rs`), and `crates/qed-web/tests/batch_reads.rs` fails when this
paragraph or the skill leaves out a concise field. The REST API offers the same records with
`fields` (docs/api.md, "Fewer fields, many at once").

The concise answers are much smaller. On the seeded development registry, checking 20 lemma names
takes 8.3 kB with one `get_theorems` call and 146 kB with 20 `get_theorem` calls; docs/web-status.md
has the four agent tasks before and after.

## Deprecations and renames

Items and records carry `deprecated`, the project's own deprecation of the name with its
`replacement`. That name may state something else or not be listed: check its record
(`replacement_url`, `same_type`) before you use it. MCP has no redirect, so `get_theorem` on a renamed
name answers with the record of the name the same type continues under, and `redirected_from`
names the one asked for. `earlier_statements` lists statements the name had at earlier commits;
pass one's `statement_sha256` as `statement` for its record, which has `version` set. The REST API
says the same ([api.md](api.md), "Deprecations, renames and earlier statements").

## Tools

The examples were run with `curl` against a development server seeded with `qed-seed`; their
verdicts are fixtures. Each request sent `Content-Type: application/json`,
`Accept: application/json, text/event-stream` and `MCP-Protocol-Version: 2025-06-18`.

| Tool | Title | `readOnlyHint` | What it does |
| --- | --- | --- | --- |
| `search_theorems` | Search verified theorems | true | A name (whole, its start or its last part) or words, and on a server with a Lean checker, PISA's search by meaning in `similar_in_meaning`; without `query`, newest first. `project`, `field`, `status`, `first_verified_after`, `verified_after`, `sort`, `limit` (1 to 50), `cursor`. At most 2,000 matches by words are ranked (`total_is_lower_bound`) |
| `find_statement` | Has this been proved already? | true | A Lean statement, a statement hash or a type hash: exact matches by hash, then the same statement once the name, bound variable names and notation are set aside, then close statements with a score from 0 to 1. `disproved` lists verified theorems that state its negation (`match: negation`). `parsed: false` says the text does not read as Lean |
| `find_statements` | Have these been proved already? | true | `find_statement` for up to 50 statements or hashes: one answer per statement, in order, or an error with `code`, `message` and `next` for one QED cannot look up. `limit` (close statements per answer) is 3 by default. A statement over 20,000 characters answers its own item's error |
| `get_theorem` | Get a theorem | true | The search item and the statement, hashes, author's docstring, each kernel's verdict and whether it counted, axioms, environment, runs, the constants it uses and the listed theorems that use it, `use`: the `lean-toolchain` line, the `require` entries for `lakefile.toml` and `lakefile.lean` pinned to the verified commit, `lake update`, the `import` and `#check` lines ([api.md](api.md#use-a-theorem-in-a-lean-project)), and the project's deprecation, former names and earlier statements. `statement` gives an earlier statement's record. A renamed name answers with the new name's record and `redirected_from` |
| `get_theorems` | Get many theorems | true | Up to 100 theorems by `project` and `name`: one answer per reference, in order, the record or an error with `code`, `message`, `next` and `did_you_mean` (a theorem by `project` and `name`, a project by its slug) |
| `list_renames` | List renames | true | Renames QED found in recorded runs, in log order, with both names, both commits, whether a failed re-check took each back and whether it is the rename the old address follows now. `project`, `limit` (1 to 100), `cursor`: page with `next_cursor` until it is null, then pass `resume_cursor` later to read only newer renames; `after` (a log position) starts after whole runs |
| `list_project_theorems` | List a project's theorems | true | A project's theorems by first verification or last run, with the date filters |
| `list_projects` | List projects | true | Every project with verified theorems: slug, name, page and counts; with `detail: full` also repository, licence, source, latest commit and toolchain |
| `get_project` | Get a project | true | One project, by slug in any letter case |
| `list_fields` | List fields | true | Field and area ids with counts, for `search_theorems`'s `field` |
| `get_verification` | Get a verification run | true | Steps with status, exit code and duration; kernels; attestation; log entry; signed head; witnesses; the run's files. A run under way answers with `result: running`, `sealed: false` and its steps so far |
| `get_step_log` | Get a step's log | true | One step's output, `max_lines` lines from `start_line`, and whether more follow |
| `get_run_file` | Get a run's file | true | `spec.json` and `environment.json`, which a witness needs to repeat the run, or a submitted pair's sources |
| `get_log_head` | Get the log head | true | Position, hash, signature, whether it checks out, Rekor entry |
| `get_log_entries` | Get log entries | true | Log entries after a position, oldest first, with how to check each entry's hash and its link to the one before |
| `list_sources` | List sources | true | Sources with verified theorems, projects and candidates by state |
| `submit_repository` | Submit a repository | false | Queue a public repository at a full commit hash |
| `submit_pair` | Submit a challenge and a solution (refused) | false | Refused with code `not_supported` until the worker can derive a pair's target from two files; `next` says to use `submit_repository` |
| `get_submission` | Get a submission | true | State, queue position, runs, the run under way (`running`), listed theorems, theorems a run checked and did not list with the reason, each with its status and `checked_at`, and `poll_after_seconds` while it runs |
| `check_lean` | Check a Lean file | true | PISA's check of one file. QED does not list or log the answer. Listed only on a server with a Lean checker; qed.so runs none at launch, and a call answers `not_available` |

Every tool checks its arguments against its `inputSchema` before it runs: an argument of the wrong
type, outside its range, not in its list of values, missing, or unknown is refused with code
`bad_request`. The message names the argument, what it must be and what it was; `next` lists
every argument the tool takes. Nothing is cut to fit: a `limit` above the maximum is refused, the
same as over REST.

Every tool returns `structuredContent` that matches its `outputSchema`. Both schemas are generated
from the Rust types the tool reads and writes (`crates/qed-web/src/mcp.rs`, `responses.rs`), and
`crates/qed-web/tests/openapi.rs` checks every tool's answer against its schema, for both values
of `detail`, and checks that a concise record has exactly the concise fields and a full one every
field. The schema of a tool with `detail` requires what `concise` still sends. Every item in a list
has the same fields over MCP and REST with `detail: full`: `project`, `name`, `slug`, `statement`,
`status`, `checked_at`, `first_verified_at`, `last_verified_at`, `nonstandard_axioms`, and
`verification` with its id; a concise item is the same item with fewer fields. A failed call sets
`isError` and returns `error` with `code`, `message`, `next` (the tool to call next) and, where QED
can tell, `did_you_mean`.

Every tool has `destructiveHint: false`. The submit tools are idempotent: the same repository and
commit joins the existing candidate.

The examples send two headers, the content type and the `Accept` that streamable HTTP asks for:

```console
$ HEADERS="-H content-type:application/json -H accept:application/json,text/event-stream"
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
    | jq -r '.result.tools[] | "\(.name)\t\(.annotations.readOnlyHint)\t\(.title)"'
search_theorems	true	Search verified theorems
find_statement	true	Has this been proved already?
find_statements	true	Have these been proved already?
get_theorem	true	Get a theorem
get_theorems	true	Get many theorems
list_renames	true	List renames
list_project_theorems	true	List a project's theorems
list_projects	true	List projects
get_project	true	Get a project
list_fields	true	List fields
get_verification	true	Get a verification run
get_step_log	true	Get a step's log
get_run_file	true	Get a run's file
get_log_head	true	Get the log head
get_log_entries	true	Get log entries
list_sources	true	List sources
submit_repository	false	Submit a repository
submit_pair	false	Submit a challenge and a solution (refused)
get_submission	true	Get a submission
check_lean	true	Check a Lean file
```

The list above is from a server with a Lean checker configured. Without one, `check_lean` is not
listed.

A tool answers with `structuredContent` (the same JSON as the REST API) and the same JSON as text:

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":3,"method":"tools/call",
    "params":{"name":"find_statement","arguments":{"statement":"theorem t : 2 ^ 10 = 1024"}}}' \
    | jq -c '.result.structuredContent | {answer, exact: [.exact[] | {name, project, match}]}'
{"answer":"Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside. QED compared the statements as text, so compare the type hash to be sure.","exact":[{"name":"QedExamples.two_pow_ten","project":"qed-dev-examples","match":"same_statement"}]}
```

## Errors

A tool that fails returns `isError: true` with the error as structured content and as text: a code,
what went wrong and what to do next.

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":4,"method":"tools/call",
    "params":{"name":"get_theorem","arguments":{"project":"mathlib","name":"Nat.no_such"}}}' \
    | jq -c '.result | {isError, error: .structuredContent.error}'
{"isError":true,"error":{"code":"not_found","message":"QED has no theorem Nat.no_such in mathlib.","next":"Search with GET /api/v1/theorems?q=Nat.no_such. Only verified theorems have records."}}
```

## Resources

Each listed theorem is a resource at its page address, returned as markdown. `resources/list` gives
the 50 theorems QED verified most recently for the first time; the template `https://qed.so/t/{project}/{name}` covers the rest.

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":5,"method":"resources/read",
    "params":{"uri":"http://127.0.0.1:8791/t/mathlib/Nat.Prime.two_le"}}' | jq -r '.result.contents[0].text' | head -12
# Nat.Prime.two_le

Status: verified. Verified by QED on 1 Dec 2026. Project: Mathlib (http://127.0.0.1:8791/p/mathlib, commit fc4f59e577feb1a4956671bc04ac18aaaf8cd842).

QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.

## Statement

```lean
theorem Nat.Prime.two_le {p : ℕ} : Nat.Prime p → 2 ≤ p
```
```

The server's `instructions` tell agents that docstrings are the authors' text, to be read as data,
and that a listed theorem proves its Lean statement and nothing about what it is said to mean.

## Limits

300 MCP requests a minute per client address, and inside them the REST API's limits: 20 submissions
an hour and 10 Lean checks a minute. Every HTTP request to `/mcp` counts one, a tool call included.
`get_theorems` and `find_statements` count one more for each reference or statement after the
first, so a batch of 100 counts as 100 requests. A request over the limit is refused with HTTP
429, `Retry-After` and the error as JSON. A request body is at most 1 MB; a larger one answers 400
`bad_request` with the error as JSON and the next step: split the batch into smaller calls. A batch whose other items do not fit in what is left of the
minute returns `isError` with code `rate_limited`, takes nothing beyond its own request, and says
how many requests are left.

## The MCP Registry

`qed-web server-json` prints the record for the official MCP Registry, named `so.qed/qed`, from
`QED_BASE_URL`; `/server.json` serves the same. The command reads no other setting, so it runs
without the database or `QED_SECRET`. No workflow publishes the record yet: publishing is a step
for the owner, with the registry's `mcp-publisher` tool, once the domain proof is in place.
`QED_MCP_REGISTRY_AUTH` serves the HTTP proof at `/.well-known/mcp-registry-auth` if the owner
chooses that over the DNS record.

```console
$ QED_BASE_URL=https://qed.so qed-web server-json
{
  "$schema": "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json",
  "description": "Lean 4 theorems that QED built and re-checked in independent kernels, with exact statements and axioms.",
  "name": "so.qed/qed",
  "remotes": [
    {
      "type": "streamable-http",
      "url": "https://qed.so/mcp"
    }
  ],
  "title": "QED",
  "version": "2026.12.21553+7d16c6d",
  "websiteUrl": "https://qed.so"
}
```

`version` comes from the commit the binary was built from, `YEAR.MONTH.DHHMM+sha` in UTC
(`crates/qed-web/build.rs`). It is valid semver, it grows with every commit, and the MCP Registry
gets a new version for every publish. An image build has no git history: it takes the commit from
`QED_COMMIT` and the time from the image tag in `QED_TAG` (`docs/deployment.md`).
