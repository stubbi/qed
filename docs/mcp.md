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

## Tools

The examples were run with `curl` against a development server seeded with `qed-seed`; their
verdicts are fixtures. Each request sent `Content-Type: application/json`,
`Accept: application/json, text/event-stream` and `MCP-Protocol-Version: 2025-06-18`.

| Tool | Title | `readOnlyHint` | What it does |
| --- | --- | --- | --- |
| `find_statement` | Has this been proved already? | true | A Lean statement or a type hash: exact matches by hash, then the same statement once the name, bound variable names and notation are set aside, then close statements with a score from 0 to 1. `parsed: false` says the text does not read as Lean |
| `search_theorems` | Search verified theorems | true | A name (whole, its start or its last part), words, or PISA's search by meaning in `similar_in_meaning`; without `query`, newest first. `project`, `field`, `status`, `first_verified_after`, `verified_after`, `sort`, `limit`, `cursor`. At most 2,000 matches by words are ranked (`total_is_lower_bound`) |
| `get_theorem` | Get a theorem | true | The search item and the statement, type hash, author's docstring, kernel verdicts, axioms, environment, runs, the constants it uses and the listed theorems that use it |
| `list_project_theorems` | List a project's theorems | true | A project's theorems by first verification or last run, with the date filters |
| `get_verification` | Get a verification run | true | Steps with status, exit code and duration; kernels; attestation; log entry; signed head; witnesses |
| `get_step_log` | Get a step's log | true | One step's output, `max_lines` lines from `start_line`, and whether more follow |
| `get_log_head` | Get the log head | true | Position, hash, signature, whether it checks out, Rekor entry |
| `list_sources` | List sources | true | Sources with verified theorems and candidates by state |
| `submit_repository` | Submit a repository | false | Queue a public repository at a full commit hash |
| `submit_pair` | Submit a challenge and a solution | false | Refused with `not_supported` until the worker can derive a pair's target from two files |
| `get_submission` | Get a submission | true | State, queue position, runs, listed and unlisted theorems, and `poll_after_seconds` while it runs |
| `check_lean` | Check a Lean file | true | PISA's check of one file. QED does not list or log the answer |

Every tool returns `structuredContent` that matches its `outputSchema`, and refuses arguments it
does not take. Every item in a list has the same fields over MCP and REST: `project`, `name`,
`slug`, `statement`, `status`, `first_verified_at`, `last_verified_at`, `nonstandard_axioms`, and
`verification` with its id. A failed call sets `isError` and returns `error` with `code`,
`message`, `next` (the tool to call next) and, where QED can tell, `did_you_mean`.

Every tool has `destructiveHint: false`. The submit tools are idempotent: the same repository and
commit, or the same pair, joins the existing candidate.

The examples send two headers, the content type and the `Accept` that streamable HTTP asks for:

```console
$ HEADERS="-H content-type:application/json -H accept:application/json,text/event-stream"
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
    | jq -r '.result.tools[] | "\(.name)\t\(.annotations.readOnlyHint)\t\(.title)"'
search_theorems	true	Search verified theorems
find_statement	true	Has this been proved already?
get_theorem	true	Get a theorem
get_verification	true	Get a verification run
get_log_head	true	Get the log head
list_sources	true	List sources
submit_repository	false	Submit a repository
submit_pair	false	Submit a challenge and a solution
check_lean	true	Check a Lean file
```

A tool answers with `structuredContent` (the same JSON as the REST API) and the same JSON as text:

```console
$ curl -s -X POST http://127.0.0.1:8791/mcp $HEADERS -d '{"jsonrpc":"2.0","id":3,"method":"tools/call",
    "params":{"name":"find_statement","arguments":{"statement":"theorem t : 2 ^ 10 = 1024"}}}' \
    | jq -c '.result.structuredContent | {answer, exact: [.exact[] | {name, project, match}]}'
{"answer":"Probably. QED has verified a theorem whose statement reads the same. Compare the type hash to be sure, since the same text can elaborate differently under other imports.","exact":[{"name":"QedExamples.two_pow_ten","project":"qed-dev-examples","match":"statement_text"}]}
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
an hour and 10 Lean checks a minute. A refused call returns `isError` with code `rate_limited`;
a refused HTTP request is a 429 with `Retry-After`.

## The MCP Registry

`qed-web server-json` prints the record for the official MCP Registry, named `so.qed/qed`, from the
configured origin; `/server.json` serves the same. CI publishes it with `mcp-publisher publish`.
`QED_MCP_REGISTRY_AUTH` serves the HTTP proof at `/.well-known/mcp-registry-auth` if the owner
chooses that over the DNS record.

```console
$ QED_BASE_URL=https://qed.so qed-web server-json
{
  "$schema": "https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json",
  "description": "Lean 4 theorems that QED built and re-checked in six kernels, with exact statements and axioms.",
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
