# Course site complete: the videos' assignments on qedsquare.com — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every assignment the 42 videos of Lean 4 from Scratch give is done on its episode's page as the video says, and QED checks it with evidence, so the videos and the site match line for line.

**Architecture:** The course stays one JSON file compiled into `qed-web` (`web/courses/lean-4-from-scratch.json`). A task is one of four shapes: a **Lean task** (the learner edits one region of a Lean file; fixed Lean may stand before and after it; QED checks the file as a private native draft against a list of requirements), **questions** (answered on the page), a **registry trace** (the learner's findings about a QED entry, compared with QED's own record), or a **pull request** (looked up on GitHub). Requirements are evaluated in `qed-core::db::learn` from what the verification recorded: declarations with exported types, axioms and `uses`, kernel verdicts, and the build log. The site still writes no verdict; it reads them. Nothing about meaning is judged: where the video asks for the learner's own statement, Lean must prove it equivalent to the course's.

**Tech Stack:** Rust (axum, sqlx, askama), Postgres migrations, one stylesheet, `web/static/learn.js`.

**Spec:** the videos. For each episode, `~/repos/lean-course/course/episodes/<code>-*/episode.json`: `exercise.ask` (what is asked), `exercise.statement` (the Lean shown), `exercise.solution` (the reference answer), `exercise_hint`; and the drawn QED page in its timeline (`draw: "qed"`). Also `course-map.md` (module quizzes in 1.5, 2.5, 3.3, 4.5, 5.4, M.7, P.6), `design.md` § Learn, ADR 0014, docs/learn.md.

## Global Constraints

- The videos are the spec. Where this plan and an episode's `exercise` disagree, the episode wins and the plan is fixed.
- Lean text on the page is the video's, character for character, `example` included. Names that QED needs are added only inside the checked file (`example` at a line start becomes `theorem qed_example_{k}`, k counted from 1 per file).
- Module 0 follows the videos: 0.0 Why learn Lean now, 0.1 Install Lean (or use it in your browser), 0.2 The editor and the infoview, 0.3 What Lean checks, and what it doesn't. 42 episodes; the path (core and project) has 29.
- Toolchain `leanprover/lean4:v4.36.0` in this plan; `v4.37.1` is a separate plan (a verifier environment). Tasks whose file needs `import Mathlib` carry `"needs": "mathlib"` and show "QED checks this task once it has Mathlib for Lean 4.36.0. Use the Lean playground meanwhile." They do not count toward any part until a Mathlib environment exists.
- "Why" and "in words" prompts in the videos are shown as prompts with the video's answer folded under them. They are never graded and never count (AGENTS.md principle 2: no judgement of meaning).
- AGENTS.md: errors as code, message and next step; WCAG 2.2 AA at 390 and 1280 px, light and dark, keyboard only; no JavaScript needed; stylesheet budget in `tests/landing.rs`; additive migrations after `0423`; every external call with a timeout and a retry policy; words per AGENTS.md § Writing.
- The trust argument for learner-edited files (Tasks 1 and 3) is written into ADR 0014 and gets a second reviewer (AGENTS.md § Architecture).

## Review Focus

1. A learner region that declares notation, macros, `open`s a namespace, or redeclares a fixed name: any requirement on a fixed theorem must come out `changed`, `missing` or `failed`, never `solved` (Task 3).
2. The forbidden-constant rule (1.3) reached through a helper lemma the learner wrote: still refused, naming the constant and the helper (Task 3).
3. A registry trace for an entry whose record changed after the learner answered (re-verified, new kernel): the trace is compared with the record the learner was shown, by verification ID (Task 4).
4. GitHub down or rate limited during a pull-request check: the check waits and says so; nothing is recorded as failed (Task 4).
5. A guest without JavaScript doing a Lean task, questions and a registry trace: plain form posts and result pages (Task 6).

---

### Task 1: Lean tasks and their requirements in the course model

**Files:** Modify `crates/qed-web/src/course.rs` (with its tests).

**Interfaces (produced):**
- `pub enum TaskKind { Lean, Questions, Registry, PullRequest }`, serde lowercase, default `Lean`.
- `Task` fields (all `#[serde(default)]` except `stars`, `title`, `hint`):
  - Lean: `given: String` (fixed, before the region), `starter: String` (the region as it starts), `after: String` (fixed, after the region), `expect: Vec<String>` (names in `given`/`after`, after example naming, whose exported type must equal the reference file's), `require: Requirements`, `needs: Option<String>` (`"mathlib"`), `preamble` stays.
  - Today's proof tasks convert as `given = statement`, `starter = proof`, `expect = [theorem]`; `theorem` and `statement` fields are removed from the JSON.
  - Questions: `questions: Vec<Question>`. Registry: `registry: RegistryAsk`. PullRequest: `pull_request: PullRequestAsk`.
  - `prompt: Option<Prompt>` on any task: `{ ask: String, answer: String }`, shown with the answer folded.
- `pub struct Requirements { clean: bool /* no warnings in the build */, forbid: Vec<String> /* constants no declaration of the file may use */, error: Option<String> /* the build must fail with this first error, the learner's lines may hold at most `max_declarations` */, max_declarations: Option<u32>, equivalent: Option<Equivalent>, sorry: bool /* sorry allowed */, contains: Vec<String> /* lines the region must keep */, plan_of: Option<String> /* task ID whose solved file's theorems must all be present with the same types */, min_theorems: u32 }`.
- `pub struct Equivalent { theorem: String /* the learner's theorem */, statement: String /* the course's Prop */, tactic: String /* fixed proof of statement ↔ type_of% @theorem */ }`.
- `pub struct RegistryAsk { fields: Vec<RegistryField> }` with `RegistryField` one of `axioms`, `status`, `kernels`.
- `pub struct PullRequestAsk { repository: String /* leanprover-community/mathlib4 */, roles: Vec<String> /* opened, reviewed */ }`.
- `Course::file(e, n, task, region) -> String`: header comment, preamble, `given`, region, `after`, then for `equivalent` the fixed `theorem qed_same : {statement} ↔ type_of% @{theorem} := by {tactic}`; `example` renamed as in Global Constraints. `Course::reference(e, n, task) -> Option<String>` = `file` with `starter` when `expect` is not empty.
- Hash per task (for "a changed task is solved again"): toolchain + kind + every field that decides the outcome.

- [ ] **Step 1: Failing tests:** `the_region_sits_between_the_fixed_parts`; `examples_are_named_only_in_the_checked_file` (page text keeps `example`, `file` has `theorem qed_example_1`); `the_equivalence_theorem_follows_the_learners_file`; `validation_needs_what_each_requirement_uses` (each `expect` name declared at a line start of `given`/`after`; `equivalent.theorem` not in the fixed parts; `error` with `max_declarations`; `plan_of` names a task of kind Lean; question answers in range); `tasks_that_need_mathlib_do_not_count`.
- [ ] **Step 2:** `cargo test -p qed-web --lib course` → fails to compile.
- [ ] **Step 3:** Implement; `MAX_PROOF` 16 kB for regions, `MAX_FILE` 64 kB for project regions (`plan_of` or `min_theorems > 0`).
- [ ] **Step 4:** same command → pass.
- [ ] **Step 5:** Commit `feat(web): describe course tasks by what QED must check`

### Task 2: Storage

**Files:** Create `migrations/0426_learn_requirements.sql`; modify `docs/schema-changes.md`.

- `learner_checks`: `reference_id` nullable (no `expect`), `expect text[]`, `requirements jsonb not null default '{}'` (the snapshot judged), `region_sha256 text`.
- `learner_answers (learner_id, course, task, task_sha256, answered_at)`, primary key on the first four: question tasks.
- `learner_findings (id, learner_id, course, task, task_sha256, kind check in ('registry','pull_request'), subject text /* entry or PR URL */, answers jsonb, state check in ('pending','solved','wrong','waiting'), detail text, verification_id uuid null, created_at, settled_at)`.
- [ ] **Step 1:** Write it; **Step 2:** `scripts/dev.sh seed` → the site starts; **Step 3:** Commit `feat(core): store requirements, answers and findings`.

### Task 3: Judging a Lean task

**Files:** Modify `crates/qed-core/src/db/learn.rs` (`Submission`, `submit`, `settle_one`, `judge`); create `crates/qed-core/src/learn_rules.rs` (pure evaluation over a `Recorded` value, unit tested); test `crates/qed-web/tests/learn.rs`.

**Interfaces:**
- `pub struct Recorded { result: Pass|Fail, declarations: Vec<Decl { name, kind, type_sha256, axioms, uses }>, kernels: Vec<(String, Verdict)>, warnings: Vec<Message>, first_error: Option<Message>, region_lines: Range<u32> }` built from the verification, its declarations and its build log.
- `pub fn evaluate(req: &Requirements, expect: &[(String, String)] /* name, reference type */, rec: &Recorded, plan: Option<&[(String, String)]>) -> Outcome`, `Outcome { code, detail }`, codes: `solved`, `failed`, `changed`, `missing`, `sorry`, `axioms`, `warnings`, `forbidden`, `other_error`, `not_minimal`, `not_equivalent`, `plan_changed`, `fault`.
- Rules in this order: an `error` requirement wants `Fail` with that first error text (compared after the line prefix) and at most `max_declarations` declarations in the learner's lines, else `other_error`/`not_minimal`; otherwise `Fail` → `failed` with Lean's first error in the learner's lines. Then each `expect` type equals the reference's (`changed`/`missing`); `forbid`: the closure of `uses` over the file's own declarations contains none (`forbidden` names the constant and the declaration); `clean`: no warning (`warnings` quotes the first); `equivalent`: `qed_same` verified (`not_equivalent`: "Lean could not show that your statement says the same as the sentence. Compare yours with it word by word."); `plan_of`: every theorem of the learner's solved plan present with the same type (`plan_changed`); `contains`; `min_theorems`; then the judgement of all theorems: verified → `solved`, sorry → `sorry` unless `sorry` allowed, extra axioms → `axioms`, too few kernels → `fault`.
- [ ] **Step 1: Failing unit tests** in `learn_rules.rs`, one per rule and one per Review Focus item 1 and 2 (`a_namespace_opened_in_the_region_leaves_the_fixed_theorem_missing`, `a_forbidden_constant_through_a_helper_is_named`).
- [ ] **Step 2: Failing database tests:** `a_check_waits_for_its_reference`, `a_plan_check_compares_with_the_learners_own_plan`, `an_expected_error_counts_only_when_minimal`.
- [ ] **Step 3:** Implement; **Step 4:** `cargo test -p qed-core` and `DATABASE_URL=… cargo test -p qed-web --test learn` → pass.
- [ ] **Step 5:** ADR 0014 amendment: why a learner-edited region cannot make a fixed check pass (exported types from the kernel-checked export; namespaces and notation change names or types; axioms are listed; `type_of%` binds the equivalence to the learner's exact theorem). Commit `feat(core): judge course tasks by their requirements`.

### Task 4: Questions, registry traces and pull requests

**Files:** Modify `crates/qed-web/src/pages/learn.rs`, `crates/qed-web/src/lib.rs`; create `crates/qed-worker/src/github.rs` or reuse an existing GitHub client (search `crates/` first; port + fake, timeout 10 s, 3 retries with backoff); test `crates/qed-web/tests/learn.rs`.

**Interfaces:**
- `POST /learn/{slug}/answers` (`task`, `q0..`): all right → recorded; any wrong → which ones, never the right option.
- `POST /learn/{slug}/findings` (`task`, `subject`, field answers): registry → the entry is resolved by URL or name to its current public verification; the learner's axioms (set), status and accepting kernels (set) are compared with that verification's record; stored with its `verification_id`; `solved` or `wrong` with the fields that differ. Pull request → requires a signed-in account with a GitHub identity ("Sign in with GitHub to check a pull request" otherwise); the PR must be in `repository` and opened by, or reviewed by, that login; `waiting` while GitHub cannot be reached, retried on the next progress read.
- `check_json` adds `kernels: [{name, verdict}]` and `outputs: [String]` (`#eval` results from the build log, for 0.1).
- Parts count Lean tasks, question tasks and findings; `needs` tasks skipped.
- [ ] **Steps:** failing tests (`answers_to_a_changed_task_do_not_count`, `a_trace_is_compared_with_the_record_shown`, `a_pull_request_needs_a_github_identity`, `github_unreachable_leaves_the_finding_waiting`, `a_mathlib_task_is_not_queued`) → implement → pass → commit `feat(web): take answers, traces and pull requests on /learn`.

### Task 5: The page for each shape

**Files:** Modify `web/templates/learn_episode.html`, `web/templates/learn_check.html`, `web/static/learn.js`, the stylesheet, `crates/qed-web/src/pages/learn.rs` (`TaskView`, `EpisodePage`); tests `crates/qed-web/tests/e2e/`, `tests/landing.rs`.

- Lean task: `given` read-only above, the region editable (prefilled with `starter`), `after` read-only below and labelled "QED adds this after your code". The requirements in one plain line each ("No warnings", "Without Nat.add_assoc", "Must fail with: …", "Sorry is fine in a plan").
- Questions: a fieldset per question, **Check answers**. Registry trace: the entry field (URL or name), then axioms, status and kernels as checkboxes and a select, **Check with QED**. Pull request: the URL field, **Check on GitHub**.
- Prompt: the question, and the video's answer under a `<details>` "The video's answer".
- Under the title: "Module 1: 2 of 5 episodes done · Certificate: 7 of 31 tasks", hidden with no progress.
- Results in place (JavaScript), on the check page without it: the kernel strip (`strip`, `k acc|rej|dec|nr|nov`, text alternative), outputs for `#eval`, the outcome line.
- [ ] **Steps:** failing e2e tests (keyboard-only questions; read-only fixed parts are labelled; strip has an accessible name; JavaScript off works) → implement → pass; screenshots of 0.1, 0.2, 1.3, 3.3, 4.1, 4.5, P.1, C.3 at 390/1280 light/dark; budget test → commit `feat(web): show every course task and its check in place`.

### Task 6: The content, from the videos

**Files:** `web/courses/lean-4-from-scratch.json`; `crates/qed-web/src/course.rs` built-in test (42 episodes, path 29); `docs/learn.md`.

Each row is the video's `exercise.ask`, done the way the video says. Lean text from `exercise.statement`; reference answers from `exercise.solution`; hints from `exercise_hint`. Module quizzes 1 to 5, M and P (four to six questions each, from the module's `explains` and recaps).

| Ep | The video asks | Task(s) |
|---|---|---|
| 0.0 | nothing | none |
| 0.1 | run `#eval 2 ^ 10` and `#eval 7 / 2`; which surprises you, and why | Lean: region = the two lines, `contains` both, shows the outputs; prompt with the 18 − 19 answer |
| 0.2 | fix three broken files until each says No goals, no red, no orange | Lean: region = the three examples; `clean`; `expect` = the three solution types (`y = x`, `n + 0 = n`, `2 + 2 = 4`) |
| 0.3 | find the theorem whose assumption can never hold | questions (a, b, c → b); prompt "why" with the solution's sentence |
| 1.1 | five equations with rfl and rw | 5 Lean tasks, ex1 to ex5 |
| 1.2 | n + 0 = n, then succ_add by induction | add_zero_ex; succ_add_ex ★★ |
| 1.3 | associativity without Nat.add_assoc | add_assoc_ex ★★, `forbid: ["Nat.add_assoc"]` |
| 1.4 | x + y + z = x + z + y and two more, as calc | zero_first, swap_last, middle_swap ★★ (from the solution) |
| 1.5 | six goals with decide, omega or simp; module 1 quiz | one Lean task, region = the six `example`s with `sorry`; module 1 quiz |
| 2.1 | eight if-then statements | 8 Lean tasks |
| 2.2 | distributive law | distrib ★★ |
| 2.3 | De Morgan's laws | de_morgan_1, de_morgan_2 ★★ |
| 2.4 | facts about even numbers, starting with even + even | even_add ★★ |
| 2.5 | n ≤ myMax m n and 0 ≤ myAbs x; module 2 quiz | 2 Lean tasks (defs in `given`); module 2 quiz |
| 3.1 | find the library fact for five goals, use it with exact | 5 Lean tasks (the `example`s) |
| 3.2 | repair five failing proofs | 5 Lean tasks, starter = the broken proof |
| 3.3 | shrink a messy file to a minimal example with the same error; module 3 quiz | Lean: region = the messy file; `error` = `half_le`'s first error, `max_declarations: 2`; module 3 quiz |
| 4.1 | find the gap in four statements; state and prove "every number above 0 is one more than some number" | questions on t1 to t4 with the solution's explanations; Lean: region = the learner's theorem `succ_of_pos`, `equivalent` with `∀ n : Nat, 0 < n → ∃ m, n = m + 1` |
| 4.2 | audit three proofs with #print axioms; which use only the standard axioms | questions (t1 only), explanations from the solution |
| 4.3 | sort five proofs into real ones and traps; name each trap | questions, one per theorem (real; extra axiom; impossible assumptions; always-true definition; real) |
| 4.4 | review two machine-made proofs, say which step fails, fix each | questions (A: the definitions step; B: the axioms step); Lean: `rev` reverses, region = def + proof, `after` = `rev_length` and `rev [1, 2, 3] = [3, 2, 1]` by `rfl`, `expect` both; Lean: times_two without the axiom, `forbid` none needed (the axiom is gone from `given`) |
| 4.5 | trace one registry result to statement, axioms, status; find it with Loogle or the docs; module 4 quiz | registry trace (axioms, status); prompt "find it again with Loogle" with the solution's query; module 4 quiz |
| 5.1 | find five topics in Mathlib and #check each | Lean, `needs: mathlib`: four tasks with the topic's statement fixed and the region a term (`exact name`); a fifth whose region is `#check name`, `clean` |
| 5.2 | prove √3 irrational; why not √4 | sqrt_three_irr ★★ (`needs`); prompt with the √4 answer |
| 5.3 | len_append by induction | len_append ★★ (`needs`) |
| 5.4 | pick a verified result; its statement in words, axioms, kernels; module 5 quiz | registry trace (axioms, kernels); prompt "in words"; module 5 quiz |
| C.1 | a one-page plan: statements with sorry and a comment above each | Lean, region = the file, `sorry` allowed, `min_theorems: 1` |
| C.2 | build it with have steps and sorry until no warning is left | Lean, region = the file, `plan_of: C.1.1`, `sorry` allowed (the build is the outline's progress) |
| C.3 | run the three checks and submit for the certificate | Lean, region = the file, `plan_of: C.1.1`, `sorry` not allowed, standard axioms |
| M.1 to M.6 | as each video's statement | Lean tasks, `needs: mathlib`; M.3 starter = the guided proof with its three `sorry`s |
| M.7 | give the lemma its Mathlib name and prove it; review an open PR; module quiz | name_me (`needs`); questions: its name (`mul_nonneg`); pull request (reviewed or opened); module M quiz |
| P.1, P.2 | write the functions so that the tests pass | Lean: region = the defs; `after` = the video's tests; `expect` = the tests |
| P.3 | turning a rectangle keeps its perimeter | perimeter_turn ★★ |
| P.4 | repair halve and logb | Lean: region = the two defs; `after` = `halve 20 = [20, 10, 5, 2, 1]` and `logb 10 1234 = 3`, each `by decide` |
| P.5 | ins_perm, then sort_perm | 2 Lean tasks ★★★ |
| P.6 | solve Leap, Reverse List, Hamming and prove a property of each; module quiz | Lean ★★★: region = defs and theorems; `after` restates the three theorems proved by the learner's (`:= leap_of_400 y h`, …), `expect` those; module P quiz |

- [ ] **Step 1:** Write the file from the episode sources with a script (`scripts/course-from-videos.py`, kept in the repo so a later video change is re-imported, not retyped); hand-written parts are the questions, quizzes and requirements.
- [ ] **Step 2:** `cargo test -p qed-web --lib course` → pass. **Step 3:** grep for banned words and em dashes → none. **Step 4:** Commit `feat(web): every video assignment on its episode page`.

### Task 7: Every task checked by QED before it ships

**Files:** Create `scripts/check-course.sh`.

- For each task without `needs`: the reference file must pass, the video's solution must come out `solved`, and the starter must not (except prompts and question tasks).
- [ ] **Step 1:** Start Colima and the dev worker (docs/operations.md, local runs). **Step 2:** Run → every line `ok`. A video solution that QED refuses is fixed in the video source too, and listed for the video pass. **Step 3:** Commit `test(web): check every course task with QED`.

### Task 8: Review and ship

- [ ] A fresh reviewer against AGENTS.md; the trust amendment to a second reviewer.
- [ ] Before and after screenshots in the pull request; `scripts/ship.sh course/site-sync`.
