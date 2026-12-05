# Registry home implementation plan

> **For agentic workers:** Use superpowers:executing-plans to implement this plan task by task. The user approved the page and requested production deployment in this session.

**Goal:** Serve the approved copper Registry hero at qed.so with the requested header and footer, a database count, and no normal viewport scrolling.

**Architecture:** Keep the page in Askama with a native GET search and a verified-only database count. Load the pinned original Milky Way separately as a self-hosted decorative renderer. Preserve the existing CSP, hashed assets, compression and release pipeline.

**Tech stack:** Rust, axum, Askama, PostgreSQL, one stylesheet, a small landing controller and the pinned original WebGL renderer.

**Spec:** Root design.md and the approved Registry prototype.

## Global constraints

- Exact original copper composition, particle generation, camera, motion and pointer response.
- Header: Explore → /explore, Connect your agent → /connect, Sign in → /auth. These routes may return 404.
- Footer: About → /about and GitHub → the configured repository URL.
- Full viewport composition without ordinary scrolling. Reflow safely under zoom and short viewports.
- Count verified result records only, with full integer precision and digit grouping. Never add conditional entries or verification attempts.
- Plain words, self-hosted assets, WCAG 2.2 AA, reduced motion, a discoverable Pause action.
- SSR content and native search work without JavaScript. The renderer is decorative and failure cannot block navigation or search.
- Changes ship through a reviewed PR, green checks and the existing GitOps release.

## Review focus

- Browser Back preserves the mounted scene and observer.
- Search focus never resets particle orientation or simulation time.
- Disabled JavaScript, WebGL failure and reduced motion preserve usable content.
- Header, footer and search fit at 390 and 1280 px, in both appearances, with keyboard focus.
- Production count and count date come from the query, while development fixtures remain labelled.

### Task 1: Production page and exact renderer

**Files:** web/templates/home.html, web/templates/layout.html, web/static/site.css, web/static/landing.js, web/static/milky-way.js, crates/qed-web/src/pages/home.rs, scripts/build-hero.py, web/vendor/, docs/decisions/0010-hero-renderer.md.

- [x] Add a database integration test for the exact title, header/footer routes, native search, verified-only count, metadata, self-hosted renderer and strict CSP.
- [x] Run the test and confirm it fails against the old home page.
- [x] Implement the page, preserve shared metadata and remove unused HTML home queries.
- [x] Generate the original renderer from the pinned source with only the mounting and pause adapter changes.
- [x] Add one scoped stylesheet section and external controller; keep all foreground styling equal to the approved view.
- [x] Extend motion regressions to cover production controller and bfcache restoration.
- [x] Run targeted Rust and JavaScript checks, inspect the page at required widths and with the keyboard.

### Task 2: Design reference and release

**Files:** design.md, AGENTS.md, relevant prototype sources, production tests, deployment records through the normal pipeline.

- [x] Update the approved decisions, header/footer, viewport rules, exact count contract, motion, font and radius tokens, implementation references and performance budgets.
- [ ] Run format, clippy, workspace tests with Postgres, cargo deny and pipeline tests.
- [ ] Complete two clean independent review rounds; fix Medium or higher findings and restart the count.
- [ ] Commit scoped files, open the PR and ship after green checks.
- [ ] Follow the image handoff and deployment pins until the live version matches the release.
- [ ] Verify qed.so serves the exact page, assets, count, links and security headers.

## Execution record

Preparation record. Final review, CI and deployment outcomes are recorded in PR #80 and the release workflows.

- Work is on `feat/copper-registry-home`, based on `857141e`. The approved local design studies remain outside the release commit.
- The old-home test failed on the title. The new landing test and the supported local workspace crates pass against real Postgres. The original queued-frame pause regression failed before the clock fix and passes after it.
- The full workspace requires Linux because the existing verifier calls `libc::pipe2`. Local checks use the supported crates; Linux CI remains the full release gate.
- The first broad local build exhausted disk. Its generated target files were cleaned, and the rerun uses debug data and incremental compilation disabled.
- The local pipeline suite requires GNU date and Bash 4 or newer; the Mac tools do not provide them. Run the unchanged full pipeline tests in Linux CI.
- The dependency check reports two existing upstream maintenance notices with no patched parent versions. ADR 0011 and issue 79 record the individual advisory exceptions. All vulnerability checks remain enabled.
- First production review requested changes for no-JavaScript Pause, large integers, early focus, fixture counts and a test that required placeholder routes to stay 404. These findings are fixed and covered by checks. Two clean rounds are still required before merge.

- The next review found viewport settings leaking to other routes and a renderer section sized to the outer viewport. Safe-area viewport opt-in is now home-only, and the renderer section is sized to its stage. Count-cache and route documentation were corrected.

- A further review reproduced Three.js Clock auto-start during a held resize. The test now extracts the original bundled Clock, fails on the old bridge, and passes after disabling and restoring autoStart during the single repaint.
