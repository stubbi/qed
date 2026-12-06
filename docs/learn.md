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
    "tasks": [{"stars": 1, "title": "Repeat the proof from the video", "theorem": "zero_add'",
      "statement": "theorem zero_add' (n : Nat) : 0 + n = n := by", "starter": "  sorry",
      "hint": "…", "preamble": ""}]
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
- A task's `statement` starts with `theorem {theorem} ` and ends with `:= by`, at most six lines.
  `preamble` holds lines that go before it, such as `import Mathlib`. QED checks the file
  `-- header`, the preamble, the statement and the learner's proof under it, so a learner cannot
  change the statement. Theorem names must be unique within an episode.
- `stars`: 1 is about five minutes, 2 about fifteen, 3 half an hour or more.
- A quiz question is `{"prompt", "code", "options", "answer", "explanation"}`, `answer` the index
  of the right option. A module's quiz shows on its last episode; every answer must be right.
- `certificate.open` stays false until every episode is out.

## What counts as solved

QED checks the file as a private native draft (docs/native-projects.md) owned by
`agent:qed-learn`, and once per task the reference file: the same statement with `sorry`. A task
is solved when the theorem is `verified` and has the reference theorem's exported type: the file
built, every kernel QED counts for the toolchain accepted it, it uses only `propext`,
`Classical.choice` and `Quot.sound`, and its statement is the task's. The type is compared
because text under the statement can end the proof and declare anything after it. A solution
counts for the version of the task it solved: editing a task's preamble or statement, or the
course's toolchain, asks for it again. A certificate records the toolchain its tasks were checked
with. Course checks run at a lower priority than the registry's own work. The page reports `sorry`, other axioms, a missing theorem and Lean's first error,
with line numbers counted from the learner's first line. Faults are retried by the worker and the
check waits meanwhile; a draft whose every attempt faulted is queued again when someone sends it.
Learners' proofs are never published.

## Limits

60 checks an hour per address, and 20 new guests; proofs up to 16 kB. A guest's cookie lasts
400 days. Every form works without the script: errors and quiz results come back as pages.
