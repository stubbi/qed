# 0054: A dense search lane in pgvector, in the one database

Status: proposed, 19 Dec 2026. Draft for the owner; nothing here is built. Builds on ADR 0001
(model output is a labelled opinion), the one-database rule of AGENTS.md ("One database until a
measurement needs a second store") and the benchmark of `docs/research/search-evaluation.md`.

## Context

**Search finds theorems by their words and constants only.** `theorems.search` is a `tsvector`
over the name, title, docstring and printed statement with the `simple` configuration, with
`pg_trgm` on names. Since migration 0439 a structural lane also ranks by the constants a
statement names (`qed_core::read::constants`). Neither reads meaning: "a left adjoint commutes
with arbitrary joins" shares no word and no constant with `GaloisConnection.l_iSup`.

**What the benchmark says.** On the pinned Lean v4.36.0 corpus with Mathlib, over the MathlibQR
queries whose answer QED lists (`crates/qed-search-eval`, workflow `Search eval`):

| Lanes | R@10 | MRR |
| --- | ---: | ---: |
| full text (main at `ad7fe07e`) | 0.124 | 0.091 |
| full text and constants (weight 4) | 0.332 | 0.243 |

The constants lift Lean statements most (R@10 0.221 to 0.628). Informal statements stay low
(0.059 to 0.235), and so do LaTeX (0.047 to 0.267) and slogans (0.143 to 0.250).
A public search index measured, on the same corpus and benchmark over every declaration kind,
R@10 0.434 for its lexical lane and 0.666 fused with a dense lane, 0.752 after its descriptions
were written again with Claude Haiku 5.5 (`docs/research/search-evaluation.md` has the caveats:
its lexical lane also indexes those descriptions). Most of the gap is the dense lane and the
descriptions behind it.

**What a dense lane needs.**

- Text that says in words what each statement says: its docstring when it has one, and a
  description a model writes when it has none. Production's libraries have no docstrings for most
  theorems.
- A vector per declaration from an embedding model, and the same model at query time for each
  query.
- An index that finds the nearest vectors: pgvector's HNSW in Postgres, or a vector store.

**The one-database rule.** QED keeps one Postgres until a measurement needs a second store.
Production runs CloudNativePG's `ghcr.io/cloudnative-pg/postgresql:18.6-standard-trixie`
(`stubbi/cloud`, `deploy/apps/qed/db.yaml`); CloudNativePG's standard images ship pgvector.

## Proposal

### 1. Vectors live in qed-db, in pgvector

- A migration creates the `vector` extension and a table
  `statement_vectors (declaration_id, model, text_sha256, embedding halfvec(512))` with an HNSW
  index (`halfvec_cosine_ops`). Like `statement_shapes` it is derived, holds no verdict and can be
  rebuilt; the site writes it.
- 512 dimensions in half precision is 1 KiB a declaration: about 0.5 GB for the corpus's 450,222
  declarations, and as much again for the index. Vectors of more dimensions are truncated to 512,
  which models trained for truncation allow; the public index above stores 512 dimensions.
- Before the migration, check on qed-db that the image has pgvector
  (`select * from pg_available_extensions where name = 'vector'`) and whether it is trusted. An
  untrusted extension cannot be created by the database's owner; CloudNativePG's `Database`
  resource creates it then, in `stubbi/cloud`.
- A second store (Qdrant, a search service) is not proposed. It would add a service to run, back
  up and keep in step with the registry, for a corpus that fits in qed-db's memory.

### 2. Descriptions are model output, labelled as such

A description a model writes is an opinion about a statement, as a review is (ADR 0001):

- It lives in its own table, `descriptions`, with the model, its version, the provider, the prompt
  version, the date and the SHA-256 of its inputs (statement, name, docstring, the definitions it
  names). Never in `theorems.title` or `docstring`, which hold the author's words.
- A page that shows one says "Description written by <model>, <date>", apart from the author's
  docstring, and the API returns it under its own field with the same facts. No page calls it the
  statement's meaning, and no verdict, count or listing depends on it.
- What is embedded is the name, the printed statement, the docstring and, when there is one, the
  description. `text_sha256` names the text, so a changed description or statement is embedded
  again.
- Mathlib's declarations get no model reviews (ADR 0001); a description is not a review, but the
  same caution applies: a description that leaves out a hypothesis misleads. A judge pass that
  checks each description for left-out hypotheses, as the public index runs, comes with it.

### 3. Where the descriptions and vectors come from

Two ways, and the proposal is the second:

- **Import the public index's store** (`aqora-io/pisa`, release `index-v4.36.0-54500a67`, MIT or
  Apache-2.0). Its descriptions of Mathlib include LeanSearch v2's, under Apache-2.0, whose NOTICE
  must travel with them; its vectors are Qwen3-Embedding-8B truncated to 512 dimensions and
  quantized to int8. Queries would then need Qwen3-Embedding-8B at query time, an 8-billion
  parameter model, served by a provider (each query leaves QED) or on a GPU QED does not have.
  Every imported row would carry its provenance (repository, commit, licence), which AGENTS.md
  requires, on every page that shows it.
- **Write and embed QED's own**, with a model QED can run. Descriptions with Claude Haiku 5.5 cost
  about $0.0005 each as the public index measured it, judge included: about $170 for the 344,271
  theorems of the corpus, a few dollars a month for what production adds. Embeddings with a small
  open model (Qwen3-Embedding-0.6B, Apache-2.0, 1,024 dimensions truncated to 512) run on the
  site's CPUs, for the corpus once and for each query in milliseconds; a hosted model costs cents
  per million tokens. These numbers are estimates until the benchmark measures them.

The second keeps queries inside QED, lets QED describe every library it lists rather than Mathlib
alone, and keeps the descriptions under the same rules as reviews. The public store stays useful
to measure against: the benchmark can load its descriptions to see what QED's own are worth.

### 4. Fusion and the gate

- Search fuses the lanes by reciprocal rank (`1 / (k + rank)` per lane, summed), so no lane's
  scores need calibrating against another's. The structural lane keeps its role in
  `find_statement`, which compares shapes and needs no vectors.
- `read::search::Lanes` gains a dense weight, 0 by default until the gate passes.
- The gate: on the test split of `qed-search-eval`, R@10 of the fused lanes beats full text and
  constants by more than the report's 95% margin, without lowering the statement lookup. In the
  same run, the fused lanes' p95 on MathlibQR is at most 1.5 times that of full text and
  constants, including embedding the query, and so are its times on the long queries. The gate
  compares times within one run, since the runner's speed varies: two runs of the same code
  measured full text alone at p95 148 and 266 ms, and full text and constants at 254 and 463 ms.

## Consequences

- qed-db grows by about 1 GB for a Mathlib-sized registry, and its backups with it.
- The site gains a model to load or a provider to call. If a provider: each query leaves QED, which
  the privacy page must say, and a provider outage turns the dense lane off without failing a search.
- A description budget joins the review budget, and descriptions are queued as jobs like reviews.
- A hit can come from a model's reading of a statement. Each hit should say which lane found it,
  so a reader can tell a word match from a model's reading.
- Licences: Qwen3-Embedding is Apache-2.0. Imported descriptions, if any, keep their NOTICE and
  their provenance per row.

## Open questions for the owner

1. Is a model-written description on a theorem page acceptable at all, labelled as above, or
   should descriptions only feed the index and never be shown?
2. A self-hosted embedding model in qed-web, or a provider?
3. The description budget per month.
