# Native projects

QED owns the project namespace, revision history and verification records. A researcher
starts with a Lean file or Lake project and can publish from the browser, the CLI or the
API. A Git import runs on the contributor's computer and produces the same source input.
Existing records keep their source links, and scheduled ingestion can keep fetching upstream
libraries and catalogues.

## Source and verification

A revision records the exact source, the Lean release and, for a Lake project, its dependency
lock. QED serves the retained source and pinned dependency artifacts needed for reproducibility.
Citations identify a paper or research artifact, its version and the result within it. Credits
and licences travel with an import. An artifact reference is provenance for a Lean declaration.

A push stores a draft revision for its owners and queues the existing verification pipeline.
Each step runs in its own isolated job. The run records the source identity, environment, logs,
kernel verdicts, axioms and attestation. Publication selects an exact revision and only lists
results with QED verification evidence. Publication and later re-verification use the same
visibility checks for pages, APIs, feeds, search, source downloads and graph edges.

## Collections and releases

A collection groups work across QED projects. A collection release is a named, immutable
manifest of exact project revisions or theorem records. It carries a date, release notes,
source citations and a stable URL. An organization can publish a collection with projects
on different Lean versions. A lab can group results that live in one Lean library or across
several projects. Each entry shows its own verification status and evidence. An unformalized
manuscript can appear as a linked research artifact with its own explicit status.

A project release names a single revision for reproducible reuse. Projects can resolve a
dependency to a released QED revision, and retain its resolved digest in the lockfile.
A paper citation or a reference to another theorem records a relationship independently
of the build dependency lock.

## Dependencies and derivation

| View | Relationship | Evidence |
| --- | --- | --- |
| Project dependencies | Requires and is required by | The resolved dependency lock for an exact revision |
| Theorem dependencies | Uses and is used by | Declaration references extracted from verified Lean artifacts |
| Project lineage | Derived from an earlier project revision | The source identity saved when a contributor creates the derived project |
| Collection contents | Included in a research release | The collection release manifest |

Start each view with immediate neighbors and let the reader expand the branch they need.
The list view uses the same records and remains available on small screens and to readers
using the keyboard. When comparing revisions, surface changes to statements, axioms and
downstream verification before showing source changes.

## Delivery order

1. A portable single-file revision and local tooling. `qed snapshot` and `qed import` produce
   the same format, and `qed restore` recreates the Lean file and toolchain pin from it.
2. Native project ownership, uploads and private draft runs. Add source delivery to the
   existing verifier, record the revision identity in the attestation, and verify read access
   across all surfaces. Authenticate CLI writes through a QED token.
3. Publish the verified revision from the browser, API and CLI. Replace repository URL
   submission in the same rollout. Keep existing run and theorem URLs valid and keep
   scheduled ingestion on its existing adapters.
4. Versioned collection releases, reusable project releases and dependency views. Add
   project lineage after creation from a pinned source revision works end to end.

The release smoke test starts from a fresh directory with one Lean file, a versioned paper
citation and a supported toolchain. It pushes a draft, checks that a second account cannot
read the draft or its artifacts, observes the verifier verdict, publishes the exact revision
and downloads it from an account with no Git credentials. The downloaded input must have
the same digest. An unsuccessful run must never produce a publicly listed theorem.
