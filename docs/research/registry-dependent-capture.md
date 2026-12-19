# Dependent public package capture

The pure Lean 4.33.1 profile can use independently admitted public Git packages with plain Lake TOML
configuration. The consumer resolves at most eight lock pins. Dependent capture v3 is narrower:
five flattened pins, 16 own modules, at most 96 own and dependency modules, 2,048 loaded modules
and 10,240 observed regions. Existing cumulative evidence, declaration, archive and spool bounds
still apply. Failure to establish capture coverage does not change an ordinary verification.

## Exact dependency identity

The original lock order binds the per-run lineage. Every entry records its whole Git pin, build
key, manifest and Lake transport digests, verification and attestation, log entry, covering signed
head and signing key. A child's committed flattened roster must agree with the same selected
admission for every reachable descendant. A later admission of identical manifest bytes is not a
substitute. The child's covering head precedes the parent's log entry. The trusted collector
reconstructs the closure and stock Lake override from the staged raw lock and exact descriptors.

Each selected child has independently authenticated public evidence and a current reviewed source
entitlement. The consumer checks these before staging and again before a dependent capture. The
pending index and publisher reacquire the same immutable admission and raw lock bytes. They never
rediscover a replacement child. Parent evidence is signed before public admission.

## Observations and artifacts

Both independent observers measure the complete fresh replay root, including unused dependency
modules. Both also measure every own module in standalone mode. The dependent root layout is
ordered toolchain, own library, one distinct root for each flattened lock pin, and the synthetic
root in fresh mode. The dependent profile also pins the module-check helper to
`/opt/qed-export/v4.33.1/bin/qed-modcheck` in the qualified image. The ordinary import equality
checks retain their strict relative closure order,
ordered imports and all actual flags, exact part slots, lengths and digests, declaration identities
and effective data choices. Private challenge and leaf observation profiles are unchanged. Every
loaded ordinary module is included in the independently measured axiom roster and full counted
kernel replay.

A dependent capture uses `qed.registry-package-coverage/v3` and an own-module normalized view
`qed.ordinary-package-import-view/v2`. Coverage names both module rosters, root slots, exact lineage,
closure and actual override identities, the analyzed export and the preceding sealed steps.
Only the own package's files, modules, stock Lake mapping and restored archives enter its package
manifest and transport. Imported artifacts stay with their separate admissions. The existing leaf
coverage v2 and normalized view v1 remain unchanged.

Migration 0414 adds immutable flattened links to both pending captures and admitted runs. Each
link names the exact selected child admission and must agree with the sealed parent roster.
Delivery checks the complete bounded flattened roster under the active worker policy and the
reader's independent review, store and signing-key pins. Withdrawing Base also withdraws Mid and
Final from package resolution and every logical artifact delivery route. No verdict is edited.

## Local qualification

On 9 Dec 2026, the native test `dependent_package_full_fresh_views_and_own_stock_maps` ran both
pinned import observers and `qed-modcheck` with Lean 4.33.1 (commit `819816b…`). The Darwin arm64
release SHA-256 was `88c45aad985b5d2a8d925fe10bd1296bd35f66f408480ab182d3facccd065a9d`.
The synthetic test packages admitted no production files. Base and Alt each produced two own
modules; Mid imported Base and produced one own archive. Final used Mid and Alt directly and
inherited Base. It produced one own archive and replayed all six ordinary modules. The two fresh
observations were equal after the existing observer schema normalization. Both standalone
observations matched their fresh view. The repeated Base import retained two ordered entries.
The local fixture completed in 17.21 seconds. It exercised stock Lake staging and own mappings,
not production gVisor or full kernel timing.

This test's Final source deliberately uses an import order consistent with the complete sorted
fresh root. A different legitimate source order was observed to fail the strict relative order
check. The release retains that refusal. The ordinary consumer can still verify such source with
all counted kernels; it cannot publish dependent artifacts under v3 without matching views.
Extending that equivalence is separate measured work. The exact Git fixtures give the same
result: native Mid at `fc7057039db6f5d03626f75adbaadb7b5425d76b` matches both full and standalone
relative order, with 631 toolchain modules and four ordinary modules in the fresh root. Final at
`dcad7ca1ba2bf2946a792004647a8764b60bfef1` measures seven ordinary modules in the fresh root,
including Alt's unused module. Both fresh observers agree, but the standalone order traverses
Base and Mid before Alt. Strict capture must refuse this difference. This is a local source and
observer check, not a production verification.

Real PostgreSQL 18 tests use independently signed synthetic project attestations and exact
artifact selectors. They exercise the actual Rust pending writer, signature wait, restart, exact
readmission and public admission, including Mid and Final. Structural tests reject an omitted
nested child, changed attestation, late links, private/raw readers and link mutation. They check
all logical artifact types, archive inputs, both source selectors, contains and pending lookups
under child visibility and caller-only or worker review withdrawal. An unrelated leaf stays
available. Synthetic evidence is not native checker evidence.

The exact verifier image is part of the profile. A new release therefore independently verifies
Base and Alt at reviewed source revisions before Mid can capture against them. Final then consumes
Mid, Alt and inherited Base through their exact signed admissions. Production qualification still
requires green CI, separate trust-boundary reviews, GitOps rollout, independently observed ordinary
verdicts, signature inclusion and fresh external stock Lake restore. No cross-image compatibility
or replay omission is inferred. Nothing in the local tests grants publication rights for other
sources.
