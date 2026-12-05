# Faster web deployment implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox syntax for tracking.

**Goal:** Shorten routine web deployments while preserving the verification and release guarantees.
**Architecture:** Conservative input classification with successful baseline proof, trusted build caches and an early dispatch preflight. Cloud optimizations remain a separate PR.
**Tech Stack:** Bash, Python standard library, Node built-ins, GitHub Actions, BuildKit and pinned cargo-chef.
**Spec:** docs/superpowers/specs/2026-12-05-fast-web-deployment-design.md

## Global constraints

- Full Rust formatting, clippy, tests and cargo-deny remain mandatory.
- Shared/unknown inputs and uncertain history require full image builds.
- Only trusted main runs may write reusable caches. The user authorized the existing dispatch
  App's Actions write grant on stubbi/cloud. No secret or repository-scope changes.
- Exact main revision, smoke tests, signatures, SBOMs and GitOps pins remain mandatory.

## Review focus

- An unvalidated or unrelated base must not suppress an image build.
- Deleted/renamed/unknown files must not enter the web path by accident.
- A PR or workflow-run cache token must not write the default-branch cache.
- Failed releases must not advance publication's input baseline.
- Cache loss and App preflight failure must be explicit and safe.

### Task 1: Prove which images need rebuilding

Files: scripts/web-change.py, scripts/ci-image.sh, scripts/release-images.sh, .github/workflows/ci.yaml, scripts/tests/test_image_scope.py, scripts/tests/test_release_images.py, scripts/tests/mutate.py.
Interface: web-change.py BASE HEAD prints web, docs or full. ci-image.sh IMAGE HEAD BASE writes build=true|false, defaulting true on uncertainty.

- [ ] Add real scratch-git tests for web/shared/unknown/deleted paths and CI baseline proof, and watch them fail.
- [ ] Implement the classifier and reuse it in CI and publication. Keep the five successful CI job names and complete Rust/pipeline checks.
- [ ] Update guard/mutation tests and run the pipeline suite. Commit.

### Task 2: Cache compilation without accepting PR writes

Files: .github/actions/build-runtime/*, deploy/web/Dockerfile, deploy/worker/Dockerfile, scripts/build-image.sh, .github/workflows/ci.yaml, .github/workflows/images.yaml, scripts/tests/test_build_cache.py, scripts/tests/test_pipeline.py.
Interface: runtime action exports masked Actions cache credentials. Build load/push imports; a separate cache mode exports only on trusted push-main CI after image smoke tests. Each image uses its own v1 scope.

- [ ] Add failing boundary tests for cache write denial, missing credentials and secret-safe action behavior.
- [ ] Pin cargo-chef, separate dependency cooking, add trusted main Cargo/BuildKit caching and bounded best-effort exports.
- [ ] Run pipeline/mutation/lint checks and cold/warm CI as available. Commit.

### Task 3: Fail early and verify delivery

Files: .github/workflows/images.yaml, scripts/tests/test_pipeline.py, scripts/tests/mutate.py, docs/deployment.md, docs/decisions/0012-fast-web-deployment.md, AGENTS.md if an engineering exception needs recording.

- [ ] Add failing tests proving permission preflight precedes publication and cannot read credentials off main.
- [ ] Add the preflight, ADR and operational documentation.
- [ ] Run required checks, obtain two clean independent review rounds and ship through the merge train.
- [ ] Integrate the separately reviewed Cloud PR, warm caches and time a nonvisual web release to the live version endpoint.
- [ ] Record measured improvements and any owner-setting blocker in QED #82/#83.
