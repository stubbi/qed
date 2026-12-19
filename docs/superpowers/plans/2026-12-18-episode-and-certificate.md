# Episode pages, task pages and certificate evidence: implementation plan

> For agentic workers: use superpowers:subagent-driven-development. One implementer per task, in order.

**Goal:** Build the approved episode page, task pages, corner player, the final-project
fingerprint rule and the certificate's evidence sections.

**Spec:** docs/superpowers/specs/2026-12-18-episode-and-certificate-design.md (binding; section
numbers below refer to it). Mockups: `.superpowers/sdd/2026-12-18-course-site-complete/episode-page-v2-mockup.html`
(stacked, after-solve state) and `episode-page-v4-mockup.html` (side by side, task page, corner player).

**Tech:** Rust (axum, askama), Postgres (sqlx runtime queries, additive migrations in `migrations/`),
`web/static/site.css`, `web/static/learn.js`, Python browser checks in `crates/qed-web/tests/e2e`.

## Global constraints

- AGENTS.md writing rules; no em dashes; no banned words. WCAG 2.2 AA at 390 and 1280 px; keyboard only.
- Works without JavaScript; JS only enhances. One stylesheet. Page budgets stay tests.
- Site tokens: `xp-btn`, `xp-btn solid`, 2 px action radius, 3 px card radius, surface `#191917`.
- No hardcoded counts. Migrations additive, numbered after the highest existing one.
- CARGO_INCREMENTAL=0; keep > 3 GB disk free.

## Review focus

1. A learner with progress from before this change (drafts, hint rungs, solved tasks in localStorage) sees it on both the episode and the task page.
2. Episodes with no video, and episodes with question, registry or pull-request tasks, render correctly in both layouts.
3. The corner player on a phone with the keyboard open never hides the Check button.
4. A learner resubmitting their own final project after a fingerprint conflict with nobody else still solves.
5. Certificates issued before this change (no stored record) still render, with the record section omitted.

### Task 1: Episode page, stacked, and the task page (spec §1, §3)
Files: `web/templates/learn_episode.html`, a new task-page template (share the task body through a
`parts/` include), `crates/qed-web/src/pages/learn.rs` (`task_link` serves numeric `{rest}`),
`web/static/learn.js`, `web/static/site.css`, `design.md` § Learn, tests in `crates/qed-web/tests`.
Tests: those the spec lists for the episode page, the task page and the sign-in prompt.

### Task 2: Side by side and the corner player (spec §2, §4)
Files: `learn.js`, `site.css`, `learn_episode.html`, `crates/qed-web/tests/e2e/check_site.py`
(or a new e2e check beside it). Tests: the layout and corner player browser tests in the spec.

### Task 3: Final-project fingerprint (spec §7)
Files: a new migration, `crates/qed-core/src/db/learn.rs` (settle step), the outcome schema and
its rendering in qed-web. Tests: the four fingerprint cases, against a real Postgres.

### Task 4: Certificate evidence (spec §5, §6)
Files: a new migration for the stored record, `db/learn.rs` (`issue`, `certificate`),
`pages/certificates.rs`, `web/templates/certificate.html`, the certificate JSON form. Tests: the
spec's certificate cases, including a certificate without a stored record.
