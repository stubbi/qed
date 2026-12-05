# Faster web deployment

The user accepted the dedicated web path and persistent build caching proposed after QED #82,
and requested implementation. The target is a measured routine web deployment near five minutes.
The approved landing page stays visually unchanged.

## Approach

Use the existing CI and signed GitOps release pipeline. Keep every Rust and pipeline check.
A conservative classifier recognizes only changes confined to web assets and qed-web, plus
non-runtime documentation. Unknown paths, shared code, build policy and uncertain history take
the full image path. CI may reuse unchanged image checks only after proving that its ancestor
base passed the complete main CI job contract. Publication compares against the last successful
release, so a failed handoff cannot silently omit an image.

Persist compiled Cargo outputs in the existing main-written Actions cache. Separate Docker
Rust dependencies with pinned cargo-chef and use branch-scoped GitHub Actions BuildKit caches.
PRs import caches; only trusted main CI exports them. The signing workflow imports the main
cache and still builds, smoke-tests, signs and attests the exact main revision.

Validate the dispatch App permission in a main-only preflight before expensive publication.
The user explicitly authorized the existing App's Actions write grant on stubbi/cloud.
The installation remains scoped to that repository. No secret changes are needed.

Cloud changes are a separate PR: cancel obsolete read-only CI, and reuse only proven unchanged
OpenTofu and alert checks for exact generated image pins. Manifest, policy and signature checks
remain mandatory. Every uncertain case runs full validation.

The alternative of merely parallelizing full verifier builds still leaves web changes waiting
for kernel replay. Skipping checks without an input/baseline proof is rejected.

## Validation

Behavioral and mutation tests cover base ancestry and failed/skipped/wrong-branch CI, unknown
and deleted paths, PR cache writes and missing runtime credentials. Run all pipeline checks,
obtain required independent reviews and ship through PRs. Warm caches and measure a real,
nonvisual web change through public qed.so. Report cold and warm timings. Never claim the
five-minute target without the observed run.
