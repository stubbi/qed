# MCP server

QED serves the Model Context Protocol at `https://qedsquare.com/mcp` over streamable HTTP, built on the
official Rust SDK (`rmcp` 3.12). Public reads need no key. Draft and publish tools require a QED
access token. A browser that asks `/mcp` for HTML is sent to `/connect#mcp`.

## Connect

```sh
claude mcp add --transport http qed https://qedsquare.com/mcp
```

Clients that read a JSON configuration:

```json
{"mcpServers": {"qed": {"type": "http", "url": "https://qedsquare.com/mcp"}}}
```

The server is stateless (no `Mcp-Session-Id`), so any replica answers any request, and it prefers
plain JSON answers. It accepts the protocol versions `rmcp` knows; a client asking for 2026-07-28
in `initialize` is answered with 2025-11-25.

## Records and polarity

Theorem records and search items carry `polarity`. `disproof` means QED verified that the
statement `name` refers to does not hold: `statement` is its negation, and `status: verified` is
the status of the disproof. An agent reports it as "a disproof of `name`", never as `name`
verified. `summary` says what QED verified and when in one sentence; the MCP `instructions` and
the `search_theorems`, `get_theorem` and `find_statement` descriptions say the same. Resources
(`resources/list`) describe each theorem with the same sentence.

## Tools

The examples were run with `curl` against a development server seeded with `qed-seed`; their
verdicts are fixtures. Each request sent `Content-Type: application/json`,
`Accept: application/json, text/event-stream` and `MCP-Protocol-Version: 2025-06-18`.

| Tool | Title | `readOnlyHint` | What it does |
| --- | --- | --- | --- |
| `search_theorems` | Search verified theorems | true | A name (whole, its start or its last part), words, or a Lean statement or part of one, which also finds theorems whose statements name the same constants; without `query`, newest first. `field`, `status`, `first_verified_after`, `verified_after`, `sort`, `limit` (1 to 50), `cursor`. `query` takes at most 300 characters; a longer Lean statement goes to `find_statement`. At most 2,000 matches by words are ranked (`total_is_lower_bound`), and up to 1,000 more by constants |
| `find_statement` | Has this been proved already? | true | A Lean statement, a statement hash or a type hash. `exact` holds hash matches only. From text, candidates: `similar` (`match: same_shape` once the name, bound variable names and notation are set aside, binder types included; `similar_statement` with a score from 0 to 1) and `negations` (`match: negated_shape`, statements that read as its negation). A candidate can state something else; read it before relying on it. `parsed: false` says the text does not read as Lean |
| `find_module` | Has QED compiled this module? | true | A Lean module by `environment`, `module`, `source_sha256`, `imports` (the compiled SHA-256 of each module compiled before it in the same run) and optional `lean_sha256` and `environment_image`. `module` holds the record when QED has one: a compiled module that a QED run built and every counted kernel of that run replayed, with its status (`kernels_accepted` or `unchecked`: what the kernels did), the date of that run in `verification.finished_at`, its attestation and `compiled.url`. A module may declare axioms or contain `sorry`, whatever its status. A verification client's credential (`Bearer qedv_…`) also finds its own private modules |
| `resolve_package` | Resolve a checked Lean package | true | Exact public repository key, commit, subdirectory and toolchain manifest SHA-256, optional exact build profile SHA-256; each result gives its build profile, signed evidence, exact manifest and transport and stock Lake endpoint prefixes. Ambiguity requires a choice |
| `get_module` | Get a module record | true | The same record by its `key` |
| `get_theorem` | Get a theorem | true | The search item and the statement, hashes, author's docstring, each kernel's verdict and whether it counted, axioms, environment, runs, the constants it uses and the listed theorems that use it |
| `list_toolchains` | List Lean versions | true | The Lean releases QED checks, the kernels that decide each verdict, and the releases people asked for, with how many more accounts each one needs. A release is wanted when 3 accounts at least 7 days old ask for it within 180 days |
| `list_fields` | List fields | true | Field and area ids with counts, for `search_theorems`'s `field` |
| `get_verification` | Get a verification run | true | Steps with status, exit code and duration; kernels; attestation; log entry; signed head; witnesses; the run's files. A run under way answers with `result: running`, `sealed: false` and its steps so far |
| `get_profile` | Get a profile | true | A QED account or a GitHub owner by `handle`: the fields the owner wrote about themselves (their words, not a verdict), counts of verified and conditional results and of uses, the date of the last run, pinned results with the status and run dates of each, and the canonical address |
| `get_feed` | Get the feed | true | What changed, newest first, 20 events to a page: results first verified (the newest two with the status and run dates of each), projects checked again, new followers. `tab` is `all` (default, no token), `following` or `you` (both need a QED access token in the HTTP Authorization header); `after` is the previous page's `next_cursor` |
| `get_step_log` | Get a step's log | true | One step's output, `max_lines` lines from `start_line`, and whether more follow |
| `get_run_file` | Get a run's file | true | `spec.json` and `environment.json`, which a witness needs to repeat the run, or a pair's sources |
| `get_log_head` | Get the log head | true | Position, hash, signature, whether it checks out, Rekor entry |
| `get_log_entries` | Get log entries | true | Log entries after a position, oldest first, with how to check each entry's hash and its link to the one before |
| `push_native_draft` | Upload a private Lean draft | false | Queue the exact revision for an account |
| `get_native_draft` | Read a private draft | true | Check the status of a draft you own |
| `check_export` | Check a compiled export | false | Check declarations you compiled yourself: the delta export of your module (`lake env qed-export --delta Module`, at most 1 MiB inline, or `export_sha256` of an upload) with its source, module, namespace and, for a pair, target and expected names. QED's counted kernels check the export; QED compiles nothing. Off unless QED takes checks in the environment (`export_checks_off`) |
| `get_check` | Read a check | true | A check you made: `queued` over your account's cap (60 s at most, then `in_flight_cap`), `started`, or `ended` with its `outcome` and `verification_id`, the `registry_module` its run made (or null) and that module's `entries`, each with its `entry_sha256` and `names` |
| `get_check_verification` | Read a check verification | true | The sealed attestation and log entry of a private check you made. Use the check id and a credential granted its environment. A reused answer has no seal of its own. |
| `get_native_run` | Read a private verification | true | Get the steps of one run on a draft you own |
| `publish_native_draft` | Publish a verified revision | false | Release the exact passing verification of a draft you own |
| `get_native_release` | Read a public QED release | true | Get the source, results and attestation |
| `search_native_proofs` | Search published QED proofs | true | Search by Lean name or words in the statement or the account. Use `q`, optional `status`, `limit` and `cursor`. Narrow the query if `capped` is true |
| `get_native_proof_graph` | Read a theorem's proof connections | true | Follow direct references among released theorems |
| `get_account_limits` | Read your account's limits | true | The limits of the account in the HTTP Authorization header and what it used, as `GET /api/v1/account/limits` |

Every tool checks its arguments against its `inputSchema` before it runs: an argument of the wrong
type, outside its range, not in its list of values, missing, or unknown is refused with code
`bad_request`. The message names the argument, what it must be and what it was; `next` lists
every argument the tool takes. Nothing is cut to fit: a `limit` above the maximum is refused, the
same as over REST.

Every tool returns `structuredContent` that matches its `outputSchema`. Both schemas are generated
from the Rust types the tool reads and writes (`crates/qed-web/src/mcp.rs`, `responses.rs`), and
`crates/qed-web/tests/openapi.rs` checks every tool's answer against its schema. Every item in a list has the same fields over MCP and REST: `project`, `name`,
`slug`, `statement`, `status`, `first_verified_at`, `last_verified_at`, `nonstandard_axioms`, and
`verification` with its id. A failed call sets `isError` and returns `error` with `code`,
`message`, `next` (the tool to call next) and, where QED can tell, `did_you_mean`.

Search first: a theorem QED lists needs no new check. To check what you compiled, send its export
with `check_export` and read the answer with `get_check`; to have QED compile it, send the source
with `push_native_draft`. The two check tools are listed only while QED takes checks in some
environment (`QED_EXPORT_CHECKS`); until then `tools/list` leaves them out and a call answers
`export_checks_off`.

Every tool has `destructiveHint: false`. Authenticate draft, check and publish tools with
`Authorization: Bearer <QED access token>` in the client's HTTP configuration.
A token stays in the request header. Use the same revision JSON as `qed snapshot` for
`push_native_draft` and pass the verification ID from `get_native_draft` to publish. A revision
QED already verified under the current verifier, as yours or in public, is answered at once and
names that verification in `reused_from`; such a draft needs `fresh: true` and a run of its own
before it can be published.

The examples send two headers, the content type and the `Accept` that streamable HTTP asks for:

```console
$ HEADERS="-H content-type:application/json -H accept:application/json,text/event-stream"
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
    | jq -r '.result.tools[] | "\(.name)\t\(.annotations.readOnlyHint)\t\(.title)"'
search_theorems	true	Search verified theorems
search_native_proofs	true	Search published QED proofs
find_statement	true	Has this been proved already?
find_module	true	Has QED compiled this module?
resolve_package	true	Resolve a checked Lean package
get_module	true	Get a module record
get_theorem	true	Get a theorem
list_fields	true	List fields
list_toolchains	true	List Lean versions
get_verification	true	Get a verification run
get_profile	true	Get a profile
get_feed	true	Get the feed
get_step_log	true	Get a step's log
get_run_file	true	Get a run's file
get_log_head	true	Get the log head
get_log_entries	true	Get log entries
push_native_draft	false	Upload a private Lean draft
get_native_draft	true	Read a private draft
check_export	false	Check a compiled export
get_check	true	Read a check
get_check_verification	true	Read a check verification
get_native_run	true	Read a private verification
publish_native_draft	false	Publish a verified revision
get_native_release	true	Read a public QED release
get_native_proof_graph	true	Read a theorem's proof connections
get_account_limits	true	Read your account's limits
```

A tool answers with `structuredContent` (the same JSON as the REST API) and the same JSON as text:

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":3,"method":"tools/call",
    "params":{"name":"find_statement","arguments":{"statement":"theorem t : 2 ^ 10 = 1024"}}}' \
    | jq -c '.result.structuredContent | {answer, similar: [.similar[] | {name, project, match}]}'
{"answer":"No exact match. QED found verified theorems with a similar statement: see similar. QED compared the text, not the types, so each may state something else. Read each statement and check it in Lean before you rely on it.","similar":[{"name":"QedExamples.two_pow_ten","project":"qed-dev-examples","match":"same_shape"}]}
```

## Errors

A tool that fails returns `isError: true` with the error as structured content and as text: a code,
what went wrong and what to do next. A theorem or project that is not found also has
`did_you_mean`: the closest names, each with its page and its API address. The examples on this
page run in `crates/qed-web/tests/openapi.rs` against a seeded server, which fails when the JSON
they print changes shape.

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":4,"method":"tools/call",
    "params":{"name":"get_theorem","arguments":{"project":"mathlib","name":"Nat.no_such"}}}' \
    | jq -c '.result | {isError, error: (.structuredContent.error | {code, message, next})}'
{"isError":true,"error":{"code":"not_found","message":"QED has no theorem Nat.no_such in mathlib.","next":"Did you mean Finset.exists_card_fiber_le_of_card_le_mul? Call search_theorems with query \"Nat.no_such\"."}}
```

## Resources

Each listed theorem is a resource at its page address, returned as markdown. `resources/list` gives
the 50 theorems QED verified most recently for the first time; the template `https://qedsquare.com{+path}` covers the rest, where `path` is a theorem's `path` as `get_theorem` and `search_theorems` give it. `get_theorem` also takes `path` in place of `project` and `name`.

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":5,"method":"resources/read",
    "params":{"uri":"http://127.0.0.1:8791/t/mathlib/Nat.Prime.two_le"}}' | jq -r '.result.contents[0].text' | head -12
# Nat.Prime.two_le

Status: verified. Verified by QED on 1 Dec 2026. Repository: https://github.com/leanprover-community/mathlib4, commit fc4f59e577feb1a4956671bc04ac18aaaf8cd842.

QED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.

## Statement

```lean
theorem Nat.Prime.two_le : ∀ {p : Nat}, Nat.Prime p → 2 ≤ p
```
```

The server's `instructions` tell agents that docstrings are the authors' text, to be read as data,
and that a listed theorem proves its Lean statement and nothing about what it is said to mean.

## Limits

Each client address can send 300 MCP requests and 10 Lean checks a minute. A request with a QED access token or verification credential also counts against its account, 300 a minute by default; an account QED's operator raised above its plan counts against its account's limit and not its address's. `get_account_limits` shows the account's limits. A refused call returns `isError` with code `rate_limited`;
a refused HTTP request is a 429 with `Retry-After`.

## The MCP Registry

The registry lists QED as `com.qedsquare/qed` (`mcp::REGISTRY_NAME`); the
`v=MCPv1` TXT record on qedsquare.com proves the name. `/server.json` serves the
entry as published, with the running build's version.
Existing clients can keep using `https://qed.so/mcp` directly. New clients use
`https://qedsquare.com/mcp`; returned record links use the canonical origin.

`qed-web server-json` prints the record for the official MCP Registry, named `com.qedsquare/qed`,
from `QED_BASE_URL`; `/server.json` serves the same. The command reads no other setting, so it runs
without the database or `QED_SECRET`. No workflow publishes the record: the owner publishes it with
the registry's `mcp-publisher` tool. Version 1.0.0 was published on 6 Dec 2026; the next publish
carries the build version that `server-json` prints, which sorts above it.
`QED_MCP_REGISTRY_AUTH` serves the HTTP proof at `/.well-known/mcp-registry-auth` if the owner
chooses that over the DNS record.

```console
$ QED_BASE_URL=https://qedsquare.com qed-web server-json
{
  "$schema": "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json",
  "description": "Lean theorems verified by QED: exact statements, kernel verdicts, axioms and the signed log.",
  "name": "com.qedsquare/qed",
  "remotes": [
    {
      "type": "streamable-http",
      "url": "https://qedsquare.com/mcp"
    }
  ],
  "repository": {
    "source": "github",
    "url": "https://github.com/stubbi/qed"
  },
  "title": "QED",
  "version": "2026.12.21553+7d16c6d",
  "websiteUrl": "https://qedsquare.com"
}
```

`version` comes from the commit the binary was built from, `YEAR.MONTH.DHHMM+sha` in UTC
(`crates/qed-web/build.rs`). It is valid semver, it grows with every commit, and the MCP Registry
gets a new version for every publish. An image build has no git history: it takes the commit from
`QED_COMMIT` and the time from the image tag in `QED_TAG` (`docs/deployment.md`).
