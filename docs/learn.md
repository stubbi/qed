# The course

`/learn/lean-4-from-scratch` serves Lean 4 from Scratch from one file,
`web/courses/lean-4-from-scratch.json`, built into the binary. The site refuses to start with a
file that does not validate, and `cargo test -p qed-web --lib course` checks it before that. ADR 0014 has the
reasons for how checks, videos and guests work.

## Addresses

| Address | What |
| --- | --- |
| `/learn` | Redirects to the course |
| `/learn/lean-4-from-scratch` | The course page |
| `/learn/{episode}` | Short address for videos, such as `/learn/1.2`; redirects to the episode |
| `/learn/lean-4-from-scratch/{episode}` | The episode: video, tasks, quiz |
| `/learn/lean-4-from-scratch/{episode}/{n}` | Task `n` in the Lean playground, with its statement |
| `/learn/lean-4-from-scratch/{episode}/assignment.lean` | The episode's tasks as one file |
| `/learn/lean-4-from-scratch/certificate` | What is left, and the claim form |
| `/certificates/{ID}` | A certificate; `/certificates/{ID}.png` is its image |
| `/og/learn/{episode}.png` | An episode's preview image, also the poster before the video loads |

Put `qedsquare.com/learn/1.2` in a video's description and on its end screen; the task links
`qedsquare.com/learn/lean-4-from-scratch/1.2/1` open a task in the playground directly.

## The file

```json
{
  "slug": "lean-4-from-scratch", "title": "Lean 4 from Scratch", "season": "Season 1",
  "toolchain": "leanprover/lean4:v4.36.0", "summary": "…",
  "certificate": {"open": false},
  "modules": [{"id": "1", "name": "Equations and induction", "kind": "core", "quiz": []}],
  "episodes": [{
    "code": "1.2", "module": "1", "title": "Your first proof by induction",
    "outcome": "Prove 0 + n = n by induction", "assignment": "…", "stars": 1,
    "minutes": 7, "youtube": "dQw4w9WgXcQ", "published": "2026-12-20",
    "chapters": [["0:00", "The goal"], ["2:10", "induction"]],
    "tasks": [{"stars": 1, "title": "Repeat the proof from the video",
      "given": "theorem zero_add' (n : Nat) : 0 + n = n := by", "starter": "  sorry",
      "expect": ["zero_add'"], "hint": "…"}]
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
  are unique within an episode.
- The page shows the video's Lean as it is. In the checked file only, each `example` at a line
  start becomes `theorem qed_example_{k}`, counted from 1: the fixed parts first, then the
  region, so a learner's examples never rename a fixed one.
- `require` lists what QED must find beyond a verified file (`qed_core::learn_rules`):
  `clean`, `forbid`, `error` with `max_declarations`, `equivalent`, `sorry`, `contains`,
  `plan_of`, `min_theorems`. With `equivalent`, `def qed_statement : Prop := ({statement})`
  follows `given`, before the region, and the file ends with
  `theorem qed_same : qed_statement ↔ type_of% @{theorem} := by {tactic}`. Lean after the
  region can be changed by the region (notation, namespaces, `#exit`), so a task counts only
  when every expected name and `qed_same` exist under exactly those names with the right
  exported types (`Course::file`).
- `needs: "mathlib"` marks a task QED cannot check yet. It counts toward no part.
- `prompt` (`{"ask", "answer"}`) is a question in words with the video's answer folded under
  it. It is never graded.
- `stars`: 1 is about five minutes, 2 about fifteen, 3 half an hour or more.
- A quiz question is `{"prompt", "code", "options", "answer", "explanation"}`, `answer` the index
  of the right option. A module's quiz shows on its last episode; every answer must be right.
- `certificate.open` stays false until every episode is out.

## What counts as solved

QED checks the file as a private native draft (docs/native-projects.md) owned by
`agent:qed-learn`, and once per task the reference file: the region as the task starts, or
`sorry` when the region is a proof. A task
is solved when the theorem is `verified` and has the reference theorem's exported type: the file
built, every kernel QED counts for the toolchain accepted it, it uses only `propext`,
`Classical.choice` and `Quot.sound`, and its statement is the task's. The type is compared
because text under the statement can end the proof and declare anything after it. A solution
counts for the version of the task it solved: editing any field that decides the outcome, or the
course's toolchain, asks for it again. Titles, hints and prompts decide nothing. A certificate records the toolchain its tasks were checked
with. Course checks run at a lower priority than the registry's own work. The page reports `sorry`, other axioms, a missing theorem and Lean's first error,
with line numbers counted from the learner's first line. Faults are retried by the worker and the
check waits meanwhile; a draft whose every attempt faulted is queued again when someone sends it.
Learners' proofs are never published.

## Limits

60 checks an hour per address, and 20 new guests; proofs up to 16 kB, and the region of a
project task (one with `plan_of` or `min_theorems`) up to 64 kB. A guest's cookie lasts 400 days. Every form works without the script: errors and quiz results come back as pages.
