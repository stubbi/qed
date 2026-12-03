# REST API

Everything the site shows is JSON under `https://qed.so/api/v1`. Reads need no key. The OpenAPI 3.1
document is served at `/api/openapi.json`. Its schemas are generated from the types the handlers
serialize (`crates/qed-web/src/responses.rs`). `crates/qed-web/tests/site.rs` fails when the
document and the router disagree, and `crates/qed-web/tests/openapi.rs` fails when an answer of a
seeded server does not fit its schema, or when an example below stops running or prints other
fields. The examples were run against a development server seeded with `qed-seed`, so their
verdicts are fixtures and their URLs start with `http://127.0.0.1:8791`.

## Endpoints

| Request | Returns |
| --- | --- |
| `GET /api/v1/theorems` | Listed theorems. `q` searches names and words; `project`, `field`, `status` filter; `sort`, `first_verified_after` and `verified_after` order and narrow a list; `limit` (1 to 100) and `cursor` page |
| `POST /api/v1/theorems/batch` | Up to 100 theorems by project and name: one answer per reference, in order, each the record `GET /api/v1/theorems/{project}/{name}` gives or an error |
| `GET /api/v1/theorems/{project}/{name}` | One theorem: statement, type and statement hashes, docstring (the author's), axioms, each kernel's verdict and whether it counted, environment, runs, dependencies, `use`: how to depend on it from a Lake project, and `cite`: its citation |
| `GET /api/v1/statements/find`, `POST /api/v1/statements/find` | Whether a statement has been proved already: exact matches by statement hash and type hash, then the same statement once the name, bound variable names and notation are set aside, then close statements with a score from 0 to 1. QED compares text and does not elaborate. `limit` is 1 to 50 |
| `POST /api/v1/statements/find/batch` | The same for up to 50 statements or hashes: one answer per statement, in order, with at most `limit` close statements each (3 by default) |
| `GET /api/v1/verifications/{id}` | One run: subject, environment, kernels, steps, attestation, log entry, signed head, witnesses, and its `files` |
| `GET /api/v1/verifications/{id}/steps/{n}/log` | One step's log as text; `X-QED-Log-Truncated` says whether QED kept all of it |
| `GET /api/v1/verifications/{id}/files/{name}` | A file of a run: `spec.json` (what the run checked) and `environment.json` (the toolchain, packages, images and kernels it used, read from its sealed attestation: each kernel's command, version and binary hash as it ran), which a witness needs, or a submitted pair's `Challenge.lean` and `Solution.lean`. A pair read from a repository links its files at the commit in the theorem's `pair_files` |
| `GET /api/v1/log/head` | The newest signed head, the signed message, whether the signature checks out, the Rekor entry |
| `GET /api/v1/log/entries` | Entries after `after`, oldest first, up to 1,000 at a time |
| `GET /api/v1/log/entries/{seq}` | One entry with its attestation hash and the hash of the entry before it |
| `GET /api/v1/projects` | Projects with listed theorems |
| `GET /api/v1/projects/{slug}` | One project |
| `GET /api/v1/sources` | Sources with candidates by state |
| `GET /api/v1/sources/{id}` | One source |
| `GET /api/v1/fields` | Field and area ids with counts |
| `POST /api/v1/submissions` | Queue a public repository at a commit. A challenge and a solution sent as text are refused with `not_supported` |
| `GET /api/v1/submissions/{id}` | Where a submission stands, its runs, what it listed, and what a run checked but did not list, with the reason |
| `POST /api/v1/check` | One Lean file checked by PISA, on a server that runs a Lean checker. QED does not list or log the result. qed.so runs none at launch: it answers 503 `not_available` (see PISA below) |
| `POST /api/v1/witness-runs` | A signed witness run (`qed.witness-run/v1`). `201` with the agreement; `422 unknown_witness` (the error's `next` says how to register a key) or `refused`; `409 duplicate` |
| `GET /api/v1/status` | Database, PISA, queue, workers, candidates and the log head |
| `GET /api/v1/version` | The version and commit the server was built from, and the images the deployment runs |

Every read of records takes `fields` (below). Theorem pages and project pages also come as
markdown: add `.md`, or send `Accept: text/markdown`. A listed theorem's citation is at
`/t/{project}/{name}/cite.bib`, `cite.ris` and `cite.csl.json` ([Cite a theorem](#cite-a-theorem)). The whole registry is at
`/data/theorems.jsonl` and the log at `/data/log.jsonl`.

## Search and read

```console
$ curl -s 'http://127.0.0.1:8791/api/v1/theorems?q=infinitely+many+primes&limit=2' \
    | jq -c '{total, matched, next_cursor, items: [.items[] | {name, project, status, kernels_accepted, verification: .verification.id}]}'
{"total":44,"matched":"some words","next_cursor":"czoxLjU3Mjg0MzQ3NzEyOTkzNjJfMDMwM2Y5OTEtZGU2Yy00M2ZkLWFjY2EtYWMwNmM1ODRjNWQx","items":[{"name":"Nat.exists_infinite_primes","project":"mathlib","status":"verified","kernels_accepted":6,"verification":"52817ea8-2f97-4fb7-a263-4d0211ee0a0a"},{"name":"Nat.not_bddAbove_setOf_prime","project":"mathlib","status":"verified","kernels_accepted":6,"verification":"52817ea8-2f97-4fb7-a263-4d0211ee0a0a"}]}

$ curl -s http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes \
    | jq '{name, status, statement, axioms, kernels: [.kernel_verdicts[] | "\(.name): \(.verdict)\(if .counts then "" else " (advisory)" end)"], last_verified_at}'
{
  "name": "Nat.exists_infinite_primes",
  "status": "verified",
  "statement": "theorem Nat.exists_infinite_primes (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p",
  "axioms": [
    "propext",
    "Classical.choice",
    "Quot.sound"
  ],
  "kernels": [
    "Lean default: accepted",
    "Lean paranoid: accepted",
    "nanoda: accepted",
    "lean4lean: accepted",
    "con-leche: accepted",
    "con-ron: accepted"
  ],
  "last_verified_at": "2026-12-01T22:40:00Z"
}
```

`kernel_verdicts` has one item per kernel of the run, with `counts: false` for an advisory kernel.
Which kernels count depends on the Lean version: all six on Lean 4.36 and later; Lean 4.33.1's own
kernel and lean4lean on Lean 4.33.1, where the five Lean 4.36 kernels run as advisory kernels. A
Lean 4.33.1 run therefore has seven items: Lean 4.33.1's kernel takes the "Lean default" place, and
Lean 4.36's own kernel follows the six as "Lean default 4.36". `kernels_advisory` counts every
advisory kernel that ran.

Every theorem record carries `status` and the date of the run behind it, and a `note` that QED checked
the Lean statement and nothing about its informal meaning.

`polarity` says what a record proves. `disproof` means QED verified that the statement `name`
refers to does not hold: `statement` is its negation, `theorem QED.disproof : ¬…`, and `status`
is the status of that disproof. Report such a record as "a disproof of `name`", never as `name`
verified. `proof` (a pair) or null (a project's theorem) means the record proves `statement`.
Every search item and record also has `summary`, one sentence that says what QED verified and
when, with the disproof and any extra axioms named.

## Use a theorem in a Lean project

A listed theorem's record has `use`, the lines its page shows under "Use it": the
`lean-toolchain` line your project needs, the `require` entry for `lakefile.toml` and for
`lakefile.lean`, pinned to the verified commit, the `lake update` command that fetches it, the
`import` of the module that declares the theorem, and a `#check` line. `note` says what to do with
them, in that order, and why a line is null. The `lakefile.toml` entry goes at the end of the file,
in place of any other entry that requires the same package: in `lakefile.toml` Lake would use the
last one it reads, and in `lakefile.lean` a second entry is an error.

```console
$ curl -s http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes | jq '.use'
{
  "package": "mathlib",
  "require_toml": "[[require]]\nname = \"mathlib\"\ngit = \"https://github.com/leanprover-community/mathlib4\"\nrev = \"fc4f59e577feb1a4956671bc04ac18aaaf8cd842\"",
  "require_lean": "require mathlib from git\n  \"https://github.com/leanprover-community/mathlib4\" @ \"fc4f59e577feb1a4956671bc04ac18aaaf8cd842\"",
  "update": "lake update mathlib",
  "import": "import Mathlib.Data.Nat.Prime.Infinite",
  "check": "#check @Nat.exists_infinite_primes",
  "lean_toolchain": "leanprover/lean4:v4.36.0",
  "library": true,
  "note": "Put lean_toolchain in your project's lean-toolchain file first. Then add require_toml at the end of lakefile.toml, or require_lean to lakefile.lean, and remove any other entry that requires package: in lakefile.toml Lake would use the last one it reads, and in lakefile.lean a second one is an error. Run update in the project's directory. Write import in a Lean file; check prints the statement. If your project already requires a package listed in environment.packages, Lake keeps your revision of it, which may differ from the one QED verified with."
}

$ curl -s http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes | jq -r '.use.require_toml'
[[require]]
name = "mathlib"
git = "https://github.com/leanprover-community/mathlib4"
rev = "fc4f59e577feb1a4956671bc04ac18aaaf8cd842"
```

`package` is the name the project's lakefile declares at that commit, as QED's reader found it:
the `name` in `lakefile.toml`, or the name after the `package` command in `lakefile.lean`. The
reader runs in the sandbox of the run's fetch step, before any of the project's code runs, and the
run records what it found ([verification.md](verification.md#the-trust-boundary)). QED never
guesses a package name. A run made before QED recorded it, or a lakefile whose name QED cannot
read, has `package`, `require_toml`, `require_lean` and `update` null, and `note` says where to
find the name. They are null too when the project has no repository address. In `require_lean` a
name is bare when Lean reads it as an identifier, and in `«»` otherwise, for example
`require «lean4-example»`. It is in `«»` always for a toolchain whose tokens QED has not listed
(`crates/qed-web/src/shell.rs`), since QED cannot tell there whether the name is a token. `update` is quoted for a POSIX shell. In `check`, a theorem name of one
part is always in `«»`, since a library the file imports may make any word a token.

`lean_toolchain` is the toolchain QED verified the project with, which is the line in the
project's own `lean-toolchain` file: Lake builds a dependency with your project's Lean version, so
set it before `update`. If your project already requires a package that the theorem's project
depends on, such as Mathlib, Lake keeps your revision of it, and `note` says so when
`environment.packages` lists such a package. `import` or `check` is null when Lean source cannot spell the module or the
name, and `note` then says so. For a challenge and solution pair, `library` is false and every line
is null: the files are not a library, and `pair_files` or the run's files hold them. A theorem that
is not listed has `use: null`.

`use` is a field of the record like any other: `fields=use` sends it alone with the fields every
theorem keeps, a batch sends it for each record, and MCP's `get_theorem` and `get_theorems` send it
with `detail: "full"`. It needs no query of its own.

## Cite a theorem

A listed theorem's citation comes in the formats reference managers read. Each is a file under the
theorem's page, and the page's own address answers the same when `Accept` names its type:

| Address | `Accept` | Format |
| --- | --- | --- |
| `/t/{project}/{name}/cite.bib` | `application/x-bibtex` | BibTeX `@misc`, which BibTeX and biblatex read |
| `/t/{project}/{name}/cite.ris` | `application/x-research-info-systems` | RIS, type `COMP`, lines ended with CR LF |
| `/t/{project}/{name}/cite.csl.json` | `application/vnd.citationstyles.csl+json` | CSL JSON: an array with one item of type `dataset` |

```console
$ curl -s http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes/cite.bib
@misc{qed:mathlib:Nat.exists_infinite_primes-x1,
  title        = {{Nat.exists\_infinite\_primes}},
  author       = {{Mathlib contributors}},
  howpublished = {Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe. Verified by QED on 2026-12-01},
  version      = {fc4f59e577feb1a4956671bc04ac18aaaf8cd842},
  note         = {QED verification 52817ea8-2f97-4fb7-a263-4d0211ee0a0a, log entry 2. QED checked the Lean statement only.},
  year         = {2026},
  url          = {http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes}
}

$ curl -s -H 'Accept: application/x-research-info-systems' \
    http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes | tr -d '\r'
TY  - COMP
ID  - qed:mathlib:Nat.exists_infinite_primes-x1
TI  - Nat.exists_infinite_primes
AU  - Mathlib contributors,
PY  - 2026
DA  - 2026/12/01/
ET  - fc4f59e577feb1a4956671bc04ac18aaaf8cd842
PB  - Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe. Verified by QED on 2026-12-01
LA  - Lean 4
DP  - QED
UR  - http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes
N1  - Verified by QED on 2026-12-01. Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe. QED verification 52817ea8-2f97-4fb7-a263-4d0211ee0a0a, log entry 2. QED checked the Lean statement only.
ER  - 
```

Every format names the authors, the project, module and commit, the status and the date of the run
behind it, the run and its log entry, and the address to cite: the DOI once QED registered one,
which leads to the page, and the page until then. The status and the date go where reference
managers and citation styles print them: BibTeX `howpublished`, RIS `PB` and CSL `genre`. pandoc
prints all three, BibTeX's `plain` style prints `howpublished`, and Zotero prints `PB` and `genre`
(its BibTeX import keeps `howpublished` in the Extra field). The title is the Lean name, "Disproof of" it for
a disproof, and for a conditional theorem ", conditional on" each axiom beyond the standard three,
as in "QedNative.fib_thirty, conditional on Lean.ofReduceBool": every style prints a title. The
notes (BibTeX `note`, RIS `N1`, CSL `note`) hold all of it, and the run.

The author is "{project} contributors": QED records no person behind a project. Every format keeps
it as one name: braced in BibTeX, ended by a comma in RIS (a family name with no given name),
`literal` in CSL JSON. Zotero, EndNote and pandoc read it so.

The key, which is also the RIS `ID` and the CSL `id`, is `qed:{project}:{name}`, unique for every
theorem and valid as it is in BibTeX, biblatex and pandoc. In the name, ASCII letters, digits and
`_` stay, and so does a `.` before one of them; any other character is `-` and its code point in
hex (`-27` for `'`, `-u03c0` for `π`). BibTeX compares keys without regard to case, so a name with
capitals ends in `-x` and a hexadecimal mask of its capital letters: `Fin.cast_eq_cast'` is
`qed:mathlib:Fin.cast_eq_cast-27-x1`. In CSL JSON the title is in `<span class="nocase">`, so that
no style changes the case of a Lean name; a title holding `<` or `>` goes without it, since CSL
processors read such text as markup and cannot print it as it is.

At the page's address, `Accept` must name the format. A wildcard such as `*/*` or
`application/*`, a type QED does not serve, or `q=0` gets the HTML page. Among the types the header
names, the highest `q` wins, then the more specific range, then the one listed first. These answers
carry `Vary: Accept` and `Content-Location` with the file's address. A theorem QED does not list
has no citation: its files answer `404` with a link to its page, and its page answers HTML whatever
`Accept` names.

Each file names the page in `Link: <page>; rel="describes"`. The page's own `Link` header follows
the FAIR Signposting profile, level 1: `cite-as` the address to cite, `type`
`https://schema.org/SoftwareSourceCode` and `https://schema.org/AboutPage`, `describedby` each
format and the JSON record (with the OpenAPI schema as its `profile`), and `license` the project's
licence as an SPDX address. The JSON record names the page back with `rel="describes"`.

The record's `cite` has the same: `text`, the plain-text citation the page shows, `bibtex`, `ris`,
`csl_json`, `cite_as`, and `files`, the three addresses. Like `use`, it is a field of the record:
`fields=cite`, a batch, and MCP's `get_theorem` and `get_theorems` with `detail: "full"` send it.
It is null for a theorem QED does not list.

```console
$ curl -s 'http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes?fields=cite' \
    | jq -c '{cite_as: .cite.cite_as, text: .cite.text, files: .cite.files}'
{"cite_as":"http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes","text":"Mathlib contributors. Nat.exists_infinite_primes. Lean 4 theorem in Mathlib (module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe). Verified by QED on 1 Dec 2026. http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes","files":{"bibtex":"http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes/cite.bib","csl_json":"http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes/cite.csl.json","ris":"http://127.0.0.1:8791/t/mathlib/Nat.exists_infinite_primes/cite.ris"}}
```

To add a theorem to a reference manager, import one of the three files. A reference manager that
saves the page itself gets the title, the date, the address and the status from its Dublin Core,
but no author: a group's name has no form there that reference managers keep whole
([seo.md](seo.md#citations)).

## Fewer fields, many at once

`fields` names the fields of each record to send, comma-separated. Every read of records takes it:
theorems, statements, verifications, projects, sources, fields, log entries and submissions. The
JSON bodies take it as the same comma-separated string or as an array that names each field once,
without commas; an empty array sends only the fields every answer keeps. Each record keeps
its status and the date of the run behind it whatever `fields` names: a theorem keeps `status`,
`checked_at` and `polarity`, a verification `result` and `finished_at`, a log entry `result` and
`logged_at`, a submission `state` and `finished` (and each theorem it names carries `status` and
`checked_at`). The list around the records (`total`, `next_cursor`, a statement's `answer`) stays
whole. `fields` selects top-level fields only, and is at most 1,000 characters long. `/api/v1/log/head`,
`/api/v1/status` and `/api/v1/version` do not take it: they are small, and the head's shape is
shared with the head inside every verification. The OpenAPI document lists each record's fields in
the enum of its `fields` parameter, generated from the type QED sends. Since December 2026 its record
schemas require only the fields each record always sends, because `fields` may leave out any
other; without `fields` every field is sent, as before.

`checked_at` is when the run behind `status` finished. For a listed theorem it is the run that
listed it; for a `failed` theorem it is the run that failed, while `last_verified_at` keeps the last
pass.

```console
$ curl -s 'http://127.0.0.1:8791/api/v1/theorems?q=infinitely+many+primes&limit=2&fields=name,statement' | jq -c '.items'
[{"checked_at":"2026-12-01T22:40:00Z","name":"Nat.exists_infinite_primes","polarity":null,"statement":"theorem Nat.exists_infinite_primes : ∀ (n : Nat), ∃ p, n ≤ p ∧ Nat.Prime p","status":"verified"},{"checked_at":"2026-12-01T22:40:00Z","name":"Nat.not_bddAbove_setOf_prime","polarity":null,"statement":"theorem Nat.not_bddAbove_setOf_prime : ¬BddAbove {p | Nat.Prime p}","status":"verified"}]
```

A field the record does not have is refused with `400 bad_request`. `next` lists every field the
record has and those it always sends, and `did_you_mean` names close ones:

```console
$ curl -s 'http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.exists_infinite_primes?fields=name,verified_at' | jq -c '.error | {code, message, did_you_mean}'
{"code":"bad_request","message":"There is no field verified_at in a theorem.","did_you_mean":["first_verified_at","last_verified_at"]}
```

The code follows the table under Errors: a value the endpoint does not take, in the query or in a
body, is `bad_request`, as for `sort`, `status` and `limit`. `invalid` (422) with `error.fields` is
the answer to a submission whose fields fail their checks.

`POST /api/v1/theorems/batch` reads up to 100 theorems by project and name. It answers one item per
reference, in the order sent: the record, the same one `GET /api/v1/theorems/{project}/{name}`
gives, or `{"error": {"code", "message", "next"}}` for a reference QED has no theorem for, with
`did_you_mean` where QED can tell: a theorem by `project` and `name`, a project by its slug. A
project is found in any letter case, as everywhere. A project slug longer than 200 characters, a
name longer than 1,000, or one holding a NUL character answers that reference's `bad_request`; the
others are answered. A miss longer than a search query searches near names with its last parts,
and `next` names that same search.

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/theorems/batch -H 'content-type: application/json' \
    -d '{"theorems": [{"project": "mathlib", "name": "Nat.exists_infinite_primes"}, {"project": "mathlib", "name": "Nat.infinite_primes"}], "fields": "name,statement"}' \
    | jq -c '{found: .items[0], missing: .items[1].error | {code, message, next}}'
{"found":{"checked_at":"2026-12-01T22:40:00Z","name":"Nat.exists_infinite_primes","polarity":null,"statement":"theorem Nat.exists_infinite_primes : ∀ (n : Nat), ∃ p, n ≤ p ∧ Nat.Prime p","status":"verified"},"missing":{"code":"not_found","message":"QED has no theorem Nat.infinite_primes in mathlib.","next":"Did you mean Nat.exists_infinite_primes? Search with GET /api/v1/theorems?q=Nat.infinite_primes. QED keeps a record of every theorem it has run, listed or not."}}
```

`POST /api/v1/statements/find/batch` asks "has this been proved already?" for up to 50 statements
or hashes, each `{"statement": …}`, `{"statement_sha256": …}` or `{"type_sha256": …}`. Each answer
is what `POST /api/v1/statements/find` answers, or an error for a statement QED cannot look up.
`limit`, the close statements per answer, is 3 by default here and 1 to 50, so that 50 answers stay
a size an agent can read.

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/statements/find/batch -H 'content-type: application/json' \
    -d '{"statements": [{"statement": "theorem t : 2 ^ 10 = 1024"}, {}], "fields": "name,project"}' \
    | jq -c '{first: .items[0].exact[0], second: .items[1].error.message}'
{"first":{"checked_at":"2026-12-02T09:41:12Z","match":"same_statement","name":"QedExamples.two_pow_ten","polarity":null,"project":"qed-dev-examples","status":"verified"},"second":"Give a Lean statement or a hash."}
```

A batch with no items or more than its limit, a body with an unknown key, an unknown field and a
body over 2 MB are refused whole with `400 bad_request`; they count one read, as a `GET` does.

## Has this been proved already?

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/statements/find -H 'content-type: application/json' \
    -d '{"statement": "theorem t (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p"}' \
    | jq -c '{answer, exact: [.exact[] | {name, match}], similar: [.similar[:2][] | .name]}'
{"answer":"Probably. QED has verified a theorem whose statement is the same once the theorem name, the names of bound variables and spellings such as Nat for ℕ are set aside. QED compared the statements as text, so compare the type hash to be sure.","exact":[{"name":"Nat.exists_infinite_primes","match":"same_statement"}],"similar":["Nat.Prime.two_le","Nat.Prime.one_lt"]}
```

The statement may come with or without `theorem name`, attributes and its proof; binders before
the colon and `∀` binders, `ℕ` and `Nat`, and the names of bound variables do not count. QED stores
each statement as Lean prints it (`∀ (n : Nat), n + 0 = n`) and looks the input's shape up in an
index, so short statements such as `theorem t (n : ℕ) : n + 0 = n` are found as well as long ones.

`disproved` lists theorems QED verified that state the negation of the statement (a pair's record
with `polarity: "disproof"`, or a theorem whose statement is `¬` and the same statement). Each has
`"match": "negation"`. When only `disproved` has items, the answer starts with "Probably
disproved": the statement does not hold as written.

`statement_sha256` or `type_sha256` instead of `statement` looks up a hash directly; a match there
is `"match": "statement_sha256"` or `"match": "type_sha256"`, and the answer starts with "Yes".
A hash that matches nothing answers "No match. QED lists no verified theorem with this hash." A
`limit` outside 1 to 50 is refused with `bad_request`. The site asks the same at
`/search?mode=statement`, and the MCP tool is `find_statement`.

## A run and its logs

`$ID` is a verification id, here the run of the `qed-dev-examples` fixture. Every list item carries
one as `verification.id`.

```console
$ ID=$(curl -s 'http://127.0.0.1:8791/api/v1/theorems?project=qed-dev-examples&limit=1' | jq -r '.items[0].verification.id')
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID \
    | jq -c '{result, steps: [.steps[] | {index, name, status, exit_code, seconds}][4:7]}'
{"result":"pass","steps":[{"index":5,"name":"Kernel: Lean default","status":"passed","exit_code":0,"seconds":0.696},{"index":6,"name":"Kernel: Lean paranoid","status":"passed","exit_code":0,"seconds":104.527},{"index":7,"name":"Kernel: nanoda","status":"passed","exit_code":0,"seconds":64.786}]}

$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID/steps/7/log
$ nanoda_bin nanoda.json
Checked 59994 declarations with no typechecker errors, 1 pretty printer errors: [
    "Unable to print axioms",
]
[exit 0 after 64.79 s]
```

The attestation's digest is SHA-256 over its canonical JSON without the `attestation_sha256`
field. With `jq` that is:

```console
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID | jq -cjS '.attestation | del(.attestation_sha256)' | sha256sum
89cba2afe562e7dd1fe2ee03ef29ecc333f5454935d9272fe51993847796f5a2  -
$ curl -s http://127.0.0.1:8791/api/v1/verifications/$ID | jq -r .attestation_sha256
89cba2afe562e7dd1fe2ee03ef29ecc333f5454935d9272fe51993847796f5a2
```

## The log

```console
$ curl -s http://127.0.0.1:8791/api/v1/log/head | jq '{seq, key_id, signature_valid, signed_message, rekor}'
{
  "seq": 16,
  "key_id": "dev-fixture-1",
  "signature_valid": true,
  "signed_message": "qed-log-head/v1\n16\n5f4283d1c85cdc6a21b62107e815b11a5a265633222d72c9e1ade580ed370f75",
  "rekor": null
}
```

`/log` gives the full check with `openssl`, which prints `Signature Verified Successfully` against
the development data, and a loop that recomputes every entry's hash and link. An entry's hash is
SHA-256 of `{"attestation_sha256":…,"prev":…,"seq":…}` with sorted keys and no whitespace.

## Submit

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/submissions -H 'content-type: application/json' \
    -d '{"kind":"repository","repository":"https://github.com/example/lean-proofs","commit":"0123456789abcdef0123456789abcdef01234567"}' \
    | jq -c '{state, already_submitted, status_url}'
{"state":"new","already_submitted":false,"status_url":"http://127.0.0.1:8791/submit/9962d771-e07e-4b8a-ac2f-771fed5be785"}
```

The answer is `202 Accepted`. The same repository and commit sent again gives
`"already_submitted": true` and a new submission id for the same candidate. QED does not run a
challenge and a solution sent as text: `{"kind": "pair", …}` is refused with `422` and code
`not_supported`. A submitted repository is checked as a project: each theorem against its own
statement, with no challenge to compare. To list a proof, put the theorem and its proof in a public
repository and submit that. QED sends no email: follow
a submission with `GET /api/v1/submissions/{id}` or the MCP tool `get_submission`. Its `not_listed`
names each theorem a run checked and did not list, with the reason. While a run is under way,
`running` names it: `GET /api/v1/verifications/{running.id}` answers with `result: "running"`,
`sealed: false` and the steps so far, and `.../steps/{n}/log` with each step's output, as the run
page shows them. Once the run is sealed, the same id answers with its verification.

## Errors

Every error is JSON with a code, a message and what to do next. The status matches the code:
`bad_request` 400, `not_found` 404, `method_not_allowed` 405 (with the methods the endpoint takes in
`next`), `invalid` 422, `not_supported` 422, `rate_limited` 429,
`unavailable` 503, `internal` 500. The first example below shows only the status line and the rate limit headers.

```console
$ curl -s -i http://127.0.0.1:8791/api/v1/theorems/mathlib/Nat.no_such
HTTP/1.1 404 Not Found
ratelimit-limit: 600
ratelimit-remaining: 592
ratelimit-reset: 51

{"error":{"code":"not_found","message":"QED has no theorem Nat.no_such in mathlib.","next":"Search with GET /api/v1/theorems?q=Nat.no_such. Only verified theorems have records."}}

$ curl -s -X POST http://127.0.0.1:8791/api/v1/submissions -H 'content-type: application/json' \
    -d '{"kind":"repository","repository":"http://example.org/x","commit":"main"}' | jq -c '.error.fields[] | {field, message}'
{"field":"repository","message":"The repository URL must start with https://."}
{"field":"commit","message":"The commit must be a full hash of 40 hexadecimal digits (or 64 for SHA-256 repositories)."}
```

`invalid` lists each field in `error.fields` with its own code, message and next step.

## Paging, limits and browsers

- Lists return `items`, `total`, `total_is_lower_bound`, `order` and `next_cursor`; send the cursor
  back as `cursor` with the same `q` and filters. A cursor is a keyset position (a search score and
  id, or a date and id), so it stays valid while theorems are added and a deep page costs the same
  as the first. With `q`, QED ranks at most 2,000 matches; `total_is_lower_bound` is true when more
  match. Without `q`, theorems come newest first and `total` is the project's, the field's or the
  registry's count when only one of those applies, else `null`. The log uses `after` and
  `next_after`.
- Each list item carries `verification` (its `id`, `url` and `api_url`) and `nonstandard_axioms`,
  so that one search call says what is proved, under which axioms, and where the evidence is.
- Per client address: 600 reads a minute, 20 submissions an hour, 10 Lean checks a minute, 120
  witness runs an hour. Every `GET`, and every `POST` to `/statements/find`, `/statements/find/batch`
  and `/theorems/batch`, counts one read before QED reads its body. A batch counts one read per
  reference or statement, the one its request counted included, so 100 references cost what 100
  calls of `GET /api/v1/theorems/{project}/{name}` cost. The server does no more work for them: one query
  reads every record of a theorem batch, and a record's other queries (its runs, dependencies, the
  theorems that use it, its DOI and model reviews) run only for the fields asked for; a statement
  batch runs the lookup of `statements/find` once per statement, one after the other. A batch that
  does not fit in what is left of the minute is refused whole with 429, takes nothing beyond its
  request's one read, and its message says how many reads are left. A search query (`q`) is at most
  300 characters, as the schema's `maxLength` counts them. A request body is at most 2 MB. Every
  response carries `RateLimit-Limit`, `RateLimit-Remaining` and `RateLimit-Reset`; a 429 adds
  `Retry-After`. Each server process counts on its own, so with two replicas a client can get up to
  twice a limit.
- GET answers any origin (`Access-Control-Allow-Origin: *`). POST carries no CORS headers.

## PISA

`POST /api/v1/check` and search by meaning call a Lean checker, the PISA server at `QED_PISA_URL`,
through the `Pisa` trait in `crates/qed-web/src/pisa.rs`. Without that variable the server has no
checker, and nothing offers what it would do:

- `POST /api/v1/check` answers 503 `not_available`, and MCP `check_lean` the same error;
- MCP `tools/list` does not list `check_lean`, and `/mcp` and `/mcp.md` do not name it;
- search answers leave `similar_in_meaning` out, and the search page and `/llms.txt` offer search
  by names and words only;
- `/api.md` marks `POST /api/v1/check` as not available;
- `GET /api/v1/status` says `"pisa": {"status": "not configured"}`.

qed.so runs no Lean checker at launch (ADR 0003: `qed-verify` is the only path to a verdict).

```console
$ curl -s -X POST http://127.0.0.1:8791/api/v1/check -H 'content-type: application/json' \
    -d '{"code": "theorem t : 1 + 1 = 2 := by sorry"}' | jq -c '.error | {code, message}'
{"code":"not_available","message":"This server has no Lean checker configured, so it cannot check a file."}
```
