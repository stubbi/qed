# Auxiliary names implementation plan

> **For agentic workers:** Use superpowers:executing-plans for this single task.

**Goal:** Keep verified authored theorem names in the registry.

**Architecture:** Narrow the existing name predicate; exercise the listing consumer.

**Tech stack:** Rust 1.100.1, existing export fixtures and analysis tests.

**Spec:** docs/superpowers/specs/2026-12-05-auxiliary-names-design.md

## Constraints and review focus

Keep the axiom exception, private/quoted rules and exact auxiliary names.
Cover empty suffixes, ASCII versus Unicode digits, mixed suffixes, namespaces
and the observable listing output. Change no verdict or stored evidence.

## Task 1: Narrow auxiliary suffix recognition

**File:** crates/qed-verify/src/analysis.rs

**Interface:** `pub fn is_auxiliary(name: &str, kind: Kind) -> bool` stays unchanged.

- [x] Add filter and export-to-list regression tests; verify the authored-name cases fail.
- [x] Require a nonempty ASCII-digit suffix for the three generated-name prefixes.
- [x] Verify regression tests pass; run formatting and the full workspace test command.
- [ ] Get two independent clean review rounds and run normal Linux CI before merge.
- [ ] Commit the focused change and report remaining qualification or deployment work.

## Local qualification

The exact production filter and predicate tests fail on `eq_comm` before the fix
and pass afterward under Rust 1.100.1. Formatting passes. The full workspace test
command stops at the existing Linux-only `libc::pipe2` call on macOS
(`crates/qed-verify/src/local.rs:391`); Linux CI must execute the crate and
parsed-export listing regression before merge.
