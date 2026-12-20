# The course

`/learn/lean-4-from-scratch` serves Lean 4 from Scratch from one file,
`web/courses/lean-4-from-scratch.json`, built into the binary. The site refuses to start with a
file that does not validate, and `cargo test -p qed-web --lib course` checks it before that. ADR 0014 has the
reasons for how checks, videos and guests work.

The videos are the spec. `scripts/course-from-videos.py` writes the course file from the
episode sources of the video course (`episode.json` and `timeline.json` in each episode folder;
`--episodes`, or `QED_COURSE_EPISODES`) and from
`web/courses/lean-4-from-scratch.overlay.json`, which holds what is written by hand: outcomes,
task titles, hints, questions, quizzes and requirements. From the sources it takes each
episode's title, its length, its chapters (by the rule of the YouTube description), each task's
`at` (an overlay names a segment of the timeline), and the Lean: a task's `given`, `starter`
and `solution` name blocks of the video's statement or solution, so the page shows the video's
Lean as it is. `@video` as a hint is the video's own hint. Edit the overlay, never the course
file, then run the script; `--check` exits 1 when the course file differs from what the sources
give. The script uses only Python's standard library, and its output is the same bytes every
time (`scripts/tests/test_course_from_videos.py`).

## Addresses

| Address | What |
| --- | --- |
| `/learn` | Redirects to the course |
| `/learn/lean-4-from-scratch` | The course page |
| `/learn/{episode}` | Short address for videos, such as `/learn/1.2`; redirects to the episode |
| `/learn/lean-4-from-scratch/{episode}` | The episode: video, tasks, quiz |
| `/learn/lean-4-from-scratch/{episode}/{n}` | Task `n` on its own page, counted from 1; its playground link is on the page |
| `/learn/lean-4-from-scratch/{episode}/assignment.lean` | The episode's tasks as one file |
| `/learn/lean-4-from-scratch/certificate` | What is left, and the claim form |
| `POST /learn/lean-4-from-scratch/answers` | A questions task's answers (`task`, `q0`, `q1`, …) |
| `POST /learn/lean-4-from-scratch/findings` | A registry trace (`task`, `subject`, `axioms`, `status`, `kernels`) or a pull request (`task`, `subject`) |
| `/certificates/{ID}` | A certificate; `/certificates/{ID}.png` is its image, `/certificates/{ID}.json` its JSON form |
| `/og/learn/{episode}.png` | An episode's preview image |
| `/og/learn/{episode}-poster.png` | The poster before the video loads: the text kept clear of the play button |

Every `POST` needs the header `Origin` with the site's base URL (`Origin: https://qedsquare.com`
in production, the configured origin elsewhere), as a browser sends it from the site's own pages.
A script or an agent sets it itself. Without it the reply is 403 with the code `invalid_origin`,
and its `next` names the header to send.

Put `qedsquare.com/learn/1.2` in a video's description and on its end screen; the task links
`qedsquare.com/learn/lean-4-from-scratch/1.2/1` open a task on its own page.

## The file

```json
{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "…",
  "certificate": {"open": false},
  "modules": [{"id": "1", "name": "Equations and induction", "kind": "core", "quiz": []}],
  "episodes": [{
    "code": "1.2", "module": "1", "title": "Your first proof by induction",
    "outcome": "Prove 0 + n = n by induction", "assignment": "…", "stars": 2,
    "minutes": 7, "youtube": "dQw4w9WgXcQ", "published": "2026-12-20",
    "chapters": [["0:00", "Why Lean rejects 0 + n = n"], ["0:23", "How Lean adds"]],
    "tasks": [{"stars": 1, "title": "n + 0 = n", "at": "0:23",
      "given": "theorem add_zero_ex (n : Nat) : n + 0 = n := by", "starter": "  sorry",
      "expect": ["add_zero_ex"], "hints": ["…", "…"], "solution": "  rfl"}]
  }]
}
```

- `kind` is `core`, `project` or `optional`. Core modules and the project make the course's path
  and its certificate; each optional module has a badge of its own.
- An episode's `code` starts with its module's ID. `outcome` finishes the sentence "By the end of
  this episode you can …", so it starts with a verb.
- `youtube` is the 11-character video ID. Without it the page is a placeholder that is not
  indexed; with it the page plays the video, is in the sitemap and has `VideoObject` data. Set
  `published` (YYYY-MM-DD) and `minutes` with it.
- A task's `kind` is `lean` (the default), `questions`, `registry` or `pullrequest`.
- A Lean task's learner edits one region. `given` is the fixed Lean before it, `starter` the
  region as it starts, `after` the fixed Lean after it, and `preamble` lines that go first, such
  as `import Mathlib`. QED checks the file `-- header`, preamble, `given`, region, `after`. When
  `given` ends with `:= by`, the region is that theorem's proof and is indented under it.
  `expect` lists names declared at a line start of `given` or `after` whose exported type must
  equal the one in the task's reference file, so a learner cannot change them. Expected names
  are unique within an episode, since the assignment file declares every task's names; an
  example is the exception, as it declares no name there. A region that is not a proof may
  also have its own examples expected, numbered after the fixed ones, when the task's
  `solution` and its `starter` both declare them: the reference is built from the solution, so it fixes their
  statements (episode 0.2: `2 + 2 = 4`, where `1 = 1` would also build). A Lean task needs expected names, an `error`, an
  `equivalent`, a `plan_of` or `min_theorems`: otherwise any verified file would count.
  `varies` lists constants of the task's Lean that the learner defines, such as the body of a
  definition the region completes; they need expected names.
- The page shows the video's Lean as it is. In the checked file only, each `example` at a line
  start becomes `theorem qed_example_{k}`, counted from 1: the fixed parts first, then the
  region, so a learner's examples never rename a fixed one.
- `require` lists what QED must find beyond a verified file (`qed_learn::learn_rules`):
  `clean`, `forbid`, `error` with `max_declarations`, `equivalent`, `sorry`, `contains`,
  `plan_of`, `min_theorems`. With `equivalent`, `def qed_statement : Prop := ({statement})`
  follows `given`, before the region, and the file ends with
  `theorem qed_same : qed_statement ↔ type_of% @{theorem} := by {tactic}`. Lean after the
  region can be changed by the region (notation, namespaces, `#exit`), so a task counts only
  when every expected name and `qed_same` exist under exactly those names with the right
  exported types (`Course::file`).
- `solution` is the region as the video's solution writes it. The page never shows it. Every
  Lean task has one: the course's own check runs it as a learner's answer, and a task whose
  region is not a proof builds its reference file from it (below). The solutions sit in the
  repository's course file, `web/courses/lean-4-from-scratch.json`. They are the videos'
  public answers, shown in the videos themselves, and the site never serves them: `Task` is read
  from the file and never written to a page, the API or MCP.
- `needs: "mathlib"` marks a task QED cannot check yet. It counts toward no part.
- `prompt` (`{"ask", "answer"}`) is a question in words with the video's answer folded under
  it. It is never graded.
- `hints` holds one to three hints, which the page opens in order: a direction, the shape of the
  next goal, then the video's proof. Only the last may give the answer. `at` (`m:ss`) is the
  moment of the video that shows the task's method. Neither decides an outcome.
- `stars`: 1 is about five minutes, 2 about fifteen, 3 half an hour or more.
- A quiz question is `{"prompt", "code", "options", "answer", "explanation"}`, `answer` the index
  of the right option. A module's quiz shows on its last episode; every answer must be right.
- `certificate.open` stays false until every episode is out.

## What counts as solved

QED checks the file as a private native draft (docs/native-projects.md) owned by
`agent:qed-learn`. A task with expected names also has a reference file, checked once per task:
`sorry` when the region is a proof; otherwise the task's `solution`, so that tests in `after`
hold of the definitions the region writes (the region as it starts when there is no solution).
When a task has expected names, the reference's region is part of the task's hash, so changing
it starts the task's checks afresh. Without expected names there is no reference, and the hash
leaves the solution out: rewording a comment in a video's solution unsolves nothing. A check
waits for both.
`qed_learn::learn_rules::evaluate` then decides, in this order:

- the region's text: with `clean`, `error`, `equivalent` or `forbid`, no metaprogramming outside
  comments and strings (`set_option`, `#guard_msgs`, macros, syntax, notation, elaborators,
  `run_cmd`, `run_tac`, `#eval`, `attribute`, Mathlib's `simproc` and the like), and with
  `clean` or `error` also `native_decide`, `implemented_by`, `extern` and `unsafe` (`forbidden`);
- an expected `error`: the site takes only the starter with lines deleted; then the build failed, the first message from the learner's first line onward
  is that error and lies in the learner's lines, and those lines hold at most
  `max_declarations` declarations (`other_error`, `not_minimal`);
- otherwise a failed build is `failed`, with Lean's first error in the learner's lines;
- every expected name exists under exactly that name with the reference's exported type, and
  what it depends on is the task's: the same `statement_sha256` as in the reference, the same
  `closure_sha256` for anything but a theorem, and, when the task lists constants the learner
  defines (`varies`), the same hashes for every other constant of the reference it reaches. A
  closure hash follows a definition's value and an inductive type's constructors, the file's
  unlisted helpers included (`missing`, `changed`);
- `forbid`: no declaration of the file reaches a forbidden constant, directly or through any
  constant of the file, unlisted helpers such as `instance Foo.mk` included. QED reads this from
  the module graph of the course draft (docs/verification.md). Without a graph, or with one cut
  at its budget, the check is a `fault` (`forbidden`);
- `clean`: the whole build log has no warning (`warnings`);
- `equivalent`: `qed_same` exists under that name, rests on the standard axioms only, and has
  the exported type `Iff qed_statement T` for `T` the exported type of the learner's theorem,
  and that theorem does not reach `qed_statement` or `qed_same` through any constant of the file
  (`not_equivalent`). An
  equivalence never allows `sorry`;
- `plan_of`: every theorem of the learner's own solved plan is present with its
  `statement_sha256`, so the definitions it states things about are the plan's too
  (`plan_changed`); `contains`: the region still has each line, an `example` as the learner wrote it (`changed`); `min_theorems`: the
  learner's lines declare at least that many theorems (`missing`);
- every declaration of the file: `sorry` unless the task allows it. A task that allows `sorry`
  is a plan, and a plan may leave proofs as `sorry`, never definitions: a declaration other than
  a theorem that rests on `sorryAx` is `sorry` ("Plans may leave proofs as sorry, not
  definitions: name."), since a later task's `plan_of` compares statements about it. Then any axiom beyond
  `propext`, `Classical.choice` and `Quot.sound` (`axioms`), then the kernels: the toolchain's
  own checker and one of another family must have accepted the run (`fault` otherwise).
  `evaluate_in_file` applies every rule of this list but the kernels, and `evaluate` runs it and
  then counts them (below, "Checking in the browser").

A final project counts for one learner. The final submission is the last Lean task with
`plan_of` on the last episode of the path, when that episode is the project's (C.3.1); QED marks
it `own_project` when it loads the course, and a course file cannot set the flag. When a check of
it would be solved, QED takes the project's fingerprint: SHA-256 of the canonical JSON array of
the statement hashes of the theorems in the learner's lines (not `qed_…`), sorted and without
repeats. Changing or adding a statement makes another project. If another learner sent a
project with the same fingerprint earlier, by the time each check was sent, and it solved, the
check ends `same_project` and says on which date, never by whom. Should the later submission
settle first, both stand. The learner's own submissions do not count against them. The solve
stores the fingerprint and the time its check was sent (`learner_solved.project_sha256`,
`project_submitted_at`). Solves of C.3.1 from before the rule have neither: the rule changed the
task's hash, so they count for the earlier version only.

Only `solved` counts. ADR 0014 explains why nothing the learner writes can make a fixed check
pass. A solution counts for the version of the task it solved: editing any field that decides the
outcome, or the course's toolchain, asks for it again. Titles, hints and prompts decide nothing. A
certificate records the toolchain its tasks were checked with. Course checks are interactive work:
they run before the registry's own work, which keeps a turn (docs/verification.md, "Interactive
checks"). A learner's first two checks at a time go ahead of everyone's later ones. While a check
waits, the page says how many checks are ahead of it, or that it waits for room in QED's cluster
or out a backoff after a fault. A file QED already has a verdict for gets it at once. Messages are
shown with line numbers counted from the learner's first line. Faults are retried by the worker
and the check waits meanwhile; a draft whose every attempt faulted is queued again when someone
sends it. Learners' proofs are never published.

## Checking in the browser

The code that judges a check is the crate `qed-learn`: the rules (`learn_rules`), the file the
site builds for a region (`course`), the reader of a LeanExport export (`export`), what a run's
export and describe lines record for a check (`declarations`, `describe`), the listing rule
(`listing`) and the table of Lean's messages (`lean_messages`). It does no IO and has no network
or database code, so it builds for `wasm32-unknown-unknown`. `qed-core`, `qed-verify` and
`qed-web` call it as it is, so a page and QED's servers judge with the same code.

`qed-learn-wasm` builds it as a WebAssembly module with a C ABI and no imports. It exports its
memory, `alloc` and `free`, and two calls that take JSON and give JSON:

- `file(task, region)`: the file QED checks for the learner's region, the region taken out of a
  pasted file as the site takes it, the lines that hold it, and why the site would refuse it
  (`bad_proof`, `not_a_deletion`);
- `judge(task, region, reference, messages, plan)`, with the file's export in LeanExport NDJSON
  (format 3.1.0) and its describe lines: the outcome code and detail, and for a failed check the
  sentence the page shows (`explain`).

The task is `qed_learn::course::LeanTask`, which has no `solution`. `judge` applies
`evaluate_in_file`, every rule above except the kernels, which only QED's run has. A `solved` in
the browser says that the file meets the task, and only QED's check counts: the page sends the
region to QED for it. The module must be named `Proof`, as in QED's build. A task with expected
names needs the declarations QED recorded of its reference file; without them the outcome is the
`fault` QED gives while that file is not verified. As on the servers, Lean's messages count only
for a failed build or a `clean` task, and the module graph only for `forbid` and `equivalent`.

`scripts/check-learn-wasm.sh` builds the module with the profile `wasm` (`opt-level = "z"`, `lto`,
`panic = "abort"`), fails when it is larger than 1 MB after `wasm-opt -Oz`, or as built when
wasm-opt is not installed, and runs `crates/qed-learn-wasm/smoke/smoke.mjs` in Node. The smoke
test composes the file of task 1.1.1 and judges a hand-made export of it as solved, failed and
changed. The crate's tests check that the same cases give the same outcomes natively. CI's `wasm`
job runs the script and lints the module for wasm32. In December 2026 the module is 348 kB as
built.

## Questions, registry traces and pull requests

A questions task counts when every answer is right, for the version of the task that was
answered. A wrong answer is named by its number; the reply never says which option is right, and
the page without the script keeps the learner's choices. An option's own explanation
(`explanations`, one per option) shows once its question is answered right.

A registry trace names an entry by the address of its page, its slug or its Lean name. QED
compares the fields the task asks for with the entry's current public record, as its page shows
it: the set of axioms, the status word, and the set of kernels the strip draws as accepted. A form
that sends `verification`, the run its page showed, is compared with that run when it is one of the
entry's public runs: its axioms, its kernels as the list of runs draws them, and the status the
listing rule gave it. The finding keeps the ID of the verification it was compared with, so a later
run of the entry does not change it.

A pull request needs an account that signed in with GitHub. It counts when GitHub lists that
login as its author or as a reviewer, as the task's `roles` allow, and the pull request is in the
task's `repository`. QED asks GitHub's REST API with a 10-second timeout and three retries. When
GitHub does not answer within 25 seconds, the finding waits and nothing counts as wrong. The next
progress read asks again, at most once a minute per finding and for 5 seconds in all.

A check's JSON also lists each kernel's verdict on the run (`kernels`, as a theorem page's strip
reads them; `marks` with the class of each square and `kernels_text`, the strip's text
alternative), the theorems it judged (`theorems`), the axioms of the file (`axioms`,
`axioms_text`), what `#eval` printed in the learner's lines (`outputs`) and those lines
(`region`). A failed check has `error`: the line of the learner's code, one plain sentence, Lean's
first message and the goal left. The sentence comes from a fixed table of how Lean's messages
start (`crates/qed-learn/src/lean_messages.rs`); a message outside it gets "Lean reported an error
on line 3" and no guess. A registry trace's `verification` may be the address of a run page
(`/runs/{id}`) as well as its ID.

The page shows every task shape. To see them all without adding tasks to the course, run a
debug build with `QED_DEV_COURSE=crates/qed-web/tests/fixtures/course-shapes.json`; the browser
check (`crates/qed-web/tests/e2e/check_site.py`) then also visits one episode per shape and checks
questions by keyboard, the names of the fixed Lean and of the kernel strip, and the forms without
JavaScript. Release builds ignore the variable.

A task verified before QED recorded closure hashes has a reference without a module graph. The
next check of the task queues that reference again, once, and the check waits for it. The worker
writes a graph row for every course run, an empty one marked cut when the run made none.

## Certificates

A certificate's page shows, in order: the certificate, the final project, the record, and every
task it lists. The final project is the check that solved the final submission (C.3.1): its title,
each of the learner's theorems as Lean from the check's declarations, the date of the run, the
kernel strip, the axioms and the log entry. The course asks for no project title, so the title
is the name of the first theorem of the learner's plan (C.1.1). The record has three facts:
the dates of the first and last solve on the certificate, the number of checks the learner sent
for tasks on its path, and how many of its Lean tasks were solved by the first check of the task
as it is now. Both counts leave out checks that ended in a `fault`, which is QED's failure, and
checks that had not settled. A path without Lean tasks has no first-check line. QED computes the record and picks the project's check when it issues the
certificate, and stores both with it (`certificates.record`), so the page does not change
afterwards. The run behind the project is read from its verification, which does not change
either. Certificates issued before the record have none: their page shows neither section.

`/certificates/{ID}.json` carries what the page shows: `holder`, `course`, `solved`, `total`,
`toolchain`, `issued_at`, `tasks` with each task's log entry, `project` (`title`, `theorems`,
`checked_at`, `kernels`, `axioms`, `log`) and `record` (`worked_from`, `worked_to`, `checks`,
`first_check`, `lean_tasks`). Both are null on a certificate without a record.

## Checking the course

`scripts/check-course.sh <base-url> [task …]` sends every Lean task without `needs` to a running
site three times, as a guest, and waits for QED: the task's reference (`sorry` as a proof, else
the solution), the video's solution, which must come out `solved`, and the starter, which must
end with an outcome of the site other than `solved` or `fault`. It prints `ok`, `FAIL` or
`skip`, the task, the variant, the outcome and the detail, one line each, and exits 1 on any
`FAIL`. A timeout, an HTTP error or a check without an outcome is a `FAIL`. Run it before a
course change ships:

```
scripts/course-stack.sh up        # prints http://127.0.0.1:8795
scripts/check-course.sh http://127.0.0.1:8795
scripts/course-stack.sh down
```

`scripts/course-stack.sh` is for a Mac with Colima. `up` starts Colima (vz with Rosetta, 6 CPUs,
12 GiB), builds the branch's `qed-worker` and `qed-verify` for Linux amd64 into the Docker volume
`qed-target-amd64` when it has none (`build` builds them again from HEAD), builds `qed-web`,
and starts Postgres 16, a worker in the production verifier image, and the site on
127.0.0.1:8795. `down` removes the containers, the database and the blobs. The script holds the
exact images and commands.

- The binaries are built in the Debian 13 Rust image and need its glibc; the verifier image is
  Debian 12. The wrappers in `scripts/course-stack/` run each one through Debian 13's loader,
  `libc.so.6`, `libm.so.6` and `libgcc_s.so.1`, copied from that Rust image. Lean and the
  kernels keep the image's own libraries.
- Bubblewrap does not run in an emulated amd64 container, so the worker runs with
  `QED_SANDBOX=none`: the course's own files only, never on a server.
- The site runs with `QED_TRUST_PROXY=1`, for this local stack only: it then believes
  `X-Forwarded-For`, which anyone can send when no proxy sets it. The script gives each check an
  address of its own there, past the limit of 60 checks an hour.
- The site reads the worker's build logs from a blob directory the two share.

A first run takes about 40 minutes; a run again reuses every file QED verified.

## Limits

60 checks an hour per address, and 20 new guests; proofs up to 16 kB, and the region of a
project task (one with `plan_of` or `min_theorems`) up to 64 kB. A guest's cookie lasts 400 days. Every form works without the script: errors and quiz results come back as pages.
