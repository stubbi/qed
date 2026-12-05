# ADR 0011: Track two transitive maintenance notices

Status: accepted, 4 December 2026. Removal tracked in [issue 79](https://github.com/stubbi/qed/issues/79).

## Context

The release check reports `basic-toml` (RUSTSEC-2026-0374) and `humantime` (RUSTSEC-2026-0542) as unmaintained. Both advisories are informational maintenance notices with no patched version. The latest published parent crates, Askama 0.16.1 and object_store 0.14.2, still require them.

QED already tracks replacement of chrono in issue 29. The humantime notice is related to that maintenance work. basic-toml parses QED's checked-in Askama configuration at compile time.

## Decision

Allow these two individual maintenance advisory IDs in cargo-deny, with dated reasons and the removal issue. Continue to reject every other advisory. A future vulnerability in either dependency remains a release failure. Review both exceptions with each dependency update and remove them when maintained upstream replacements become available.

Do not replace the template engine or object store as part of a landing-page release. Their replacement needs its own tests and review. Issue 79 tracks the upstream work and removal of these exact exceptions.
