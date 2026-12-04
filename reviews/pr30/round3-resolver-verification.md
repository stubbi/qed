# Round 3 verification follow-up: local resolver bind

The combined head `2d4a195920a5c06e75de8a7e54e73dddcbdc9b56` passed the pinned Rust workspace, dependency policy and fixture site checks in [run 47259168532](https://github.com/stubbi/qed/actions/runs/47259168532). Preparatory check runs were kept on a test branch. The first ran out of disk. A retention check initially guessed a Cargo executable directory; the retry used Cargo's actual emitted path, hashed the executables and cleared the isolated target before unpacking Lean.

[Lean 4.33.1 run 47261484160](https://github.com/stubbi/qed/actions/runs/47261484160) and [Lean 4.36.0 run 47264998838](https://github.com/stubbi/qed/actions/runs/47264998838) each passed 60 corpus cases and failed one dependency-fetch case before the sandbox network reached readiness. [Root-run diagnostic 47265904062](https://github.com/stubbi/qed/actions/runs/47265904062) found that bubblewrap could not bind the generated resolver at the Ubuntu symlink, whose destination sits under the sandbox's empty `/run`.

The candidate fix is `601db410cd69669892be5ac2ea99ef2d59981744` (tree `287044897cf764feff4f22f6636ff5c1ab25fbf1`, local equivalent `a9e225e`). It recreates only empty parent paths, mounts the generated resolver read-only at the resolved destination, and rejects dangling or masked intermediate links. It preserves the sandbox mounts and namespaces.

[Exact parallel verification run 47267948844](https://github.com/stubbi/qed/actions/runs/47267948844) checks this candidate:
- Pinned Rust 1.100.1. `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` (416 passed), and `cargo deny --locked check` passed.
- `python -I crates/qed-web/tests/e2e/check_site.py` with the seeded fixture found zero problems in 32 page types at five widths and two themes. The workflow counted 320 screenshots.
- Both Lean jobs passed the root-run isolated-network test, which checks the generated resolver and isolation.
- Lean 4.36.0 passed all 61 corpus cases and confirmed 57 statement round-trips. Lean 4.33.1 also passed all 61 corpus cases and confirmed 57 statement round-trips.

After all three exact jobs passed, `integration` fast-forwarded to `601db410cd69669892be5ac2ea99ef2d59981744`. [Regular PR CI](https://github.com/stubbi/qed/actions/runs/47271806988) follows. Wait for it to pass before round 4.
