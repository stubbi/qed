# Learning on the episode page

Internal research for the episode pages of Lean 4 from Scratch (`/learn/lean-4-from-scratch/<code>`).
It steers the page design and the task copy of the plan
`docs/superpowers/plans/2026-12-18-course-site-complete.md` (Task 5 and Task 6). Product names appear
here only. Date: 2026-12-18.

What the page does today (1.2, live and local): the tasks follow the video; each task has a textarea
prefilled with `sorry`, **Check with QED**, a playground link and one folded hint. Three findings shape
what follows. The first hint of 1.2 task 1 gives the whole proof. The result box is a polite live
region whose text is replaced on every poll (every 1.2 to 5 s), so a screen reader hears each step.
A failed check shows Lean's message as one block, with no pointer to the learner's own line.

## (a) Principles

1. **The learner produces the answer before seeing it.** Retrieval practice is one of two techniques
   rated high utility across ages and materials. Every task starts with an attempt; answers come only
   on request, at the end of the hint ladder.
   [Dunlosky et al. 2013](https://doi.org/10.1177/1529100612453266),
   [Roediger and Karpicke 2006](https://doi.org/10.1111/j.1467-9280.2006.01693.x).
2. **Worked example, then a completion task, then a blank one.** Removing solution steps from the end
   one at a time (backward fading) carries novices from studying to solving. Guidance that helps a
   novice hurts once they are fluent, so fading has to reach a blank region by the module's end.
   [Renkl and Atkinson 2003](https://doi.org/10.1207/S15326985EP3801_3),
   [Kalyuga et al. 2003](https://doi.org/10.1207/S15326985EP3801_4).
3. **Feedback says what is wrong and where; it never grades the person.** Feedback effects average
   d = 0.48 and depend on how much information they carry. Feedback aimed at the self ("Great job")
   lowers performance in a third of studies.
   [Wisniewski, Zierer and Hattie 2020](https://doi.org/10.3389/fpsyg.2019.03087),
   [Kluger and DeNisi 1996](https://doi.org/10.1037/0033-2909.119.2.254),
   [Shute 2008](https://doi.org/10.3102/0034654307313795).
4. **Explain right answers too.** Feedback after a correct answer given with low confidence raises
   retention. A right answer earns its explanation.
   [Butler, Karpicke and Roediger 2008](https://doi.org/10.1037/0278-7393.34.4.918).
5. **Errors are useful when they are corrected soon.** Making an error and then getting corrective
   feedback improves learning over error-free study.
   [Metcalfe 2017](https://doi.org/10.1146/annurev-psych-010416-044022).
6. **Struggle first is fine, if it is short and rescued.** Trying a problem before instruction helps
   conceptual learning (53 studies). Unrescued floundering does not, which is the assistance dilemma.
   [Sinha and Kapur 2021](https://doi.org/10.3102/00346543211019105),
   [Koedinger and Aleven 2007](https://doi.org/10.1007/s10648-007-9049-0).
7. **Hints on demand, graded from direction to answer.** Learners overuse bottom-out hints and avoid
   help they need; hint design matters more than hint quantity. Automated next-step hints in
   programming improved performance on the task but had a small or no effect on later learning.
   [Aleven et al. 2016](https://doi.org/10.1007/s40593-015-0089-1),
   [Marwan et al. 2019](https://doi.org/10.1145/3291279.3339420).
8. **Point compiler errors at the learner's line, in words, and keep Lean's text.** Novices read the
   first line of an error and the location. Enhanced messages reduce repeated errors in some studies
   and not in others; the reliable gains come from readable wording and exact location.
   [Becker et al. 2019](https://doi.org/10.1145/3344429.3372508),
   [Becker et al. 2016](https://doi.org/10.1080/08993408.2016.1225464),
   [Marceau, Fisler and Krishnamurthi 2011](https://doi.org/10.1145/2048237.2048241),
   [Prather et al. 2017](https://doi.org/10.1145/3105726.3106169).
9. **A fast inner loop and a slow verdict are two different tools.** Lean's infoview answers in under
   a second; a QED check takes 10 to 60 s. Trial and error belongs in the playground, the verdict on
   QED. Waits over 10 s need a progress indication with steps and an estimate.
   [NN/g, progress indicators](https://www.nngroup.com/articles/progress-indicators/).
10. **Self-explanation prompts work.** Asking learners to explain a step to themselves has a
    meta-analytic effect of g = 0.55. Writing before revealing the answer is what makes it work.
    [Bisra et al. 2018](https://doi.org/10.1007/s10648-018-9434-x).
11. **Mastery before moving on, with honest criteria shown up front.** Mastery programmes raise
    achievement; learners need to see the success criteria before they start.
    [Kulik, Kulik and Bangert-Drowns 1990](https://doi.org/10.3102/00346543060002265).
12. **Spaced and mixed practice.** Spacing improves retention; mixing problem types makes learners
    choose the method, which is the skill a tactic course teaches.
    [Cepeda et al. 2006](https://doi.org/10.1037/0033-2909.132.3.354),
    [Rohrer and Taylor 2007](https://doi.org/10.1007/s11251-007-9015-8).
13. **Motivation from competence and autonomy, without rewards on top.** Expected tangible rewards
    reduce intrinsic motivation; a semester of badges and leaderboards lowered it and lowered exam
    scores. Visible progress and a real result (a checked proof, a certificate with evidence) do the work.
    [Deci, Koestner and Ryan 1999](https://doi.org/10.1037/0033-2909.125.6.627),
    [Hanus and Fox 2015](https://doi.org/10.1016/j.compedu.2014.08.019).
14. **Status messages are announced once, without moving focus.** WCAG 2.2 SC 4.1.3; an editor must
    let keyboard users leave it (SC 2.1.2).
    [W3C, status messages](https://www.w3.org/WAI/WCAG22/Understanding/status-messages.html),
    [CodeMirror, tab handling](https://codemirror.net/examples/tab/).

What the best exercise screens do. The **Lean game server** (Natural Number Game) shows the goal next to
the editor at every step, triggers a hint when the learner's goal matches a goal in the sample proof,
and keeps hidden hints behind a button ([hints.md](https://github.com/leanprover-community/lean4game/blob/main/doc/game/hints.md));
an inventory lists only the tactics taught so far. **Exercism** runs the tests and lists each one with
its name, expected and actual value; submission comes after the tests pass
([docs](https://exercism.org/docs/using/solving-exercises/using-the-online-editor)). **Khan Academy**
separates hints during an attempt (one per step) from rationales after it
([blog](https://blog.khanacademy.org/?p=963)). **Brilliant** puts an explanation behind every answer,
right or wrong. **Codecademy** keeps instructions, editor and output in view at once with a checklist
per step. **Advent of Code** says only right or wrong, with a short wait after wrong answers; good for
puzzles, wrong for learning. Lean itself now names some errors and links an explanation page
([Error explanations, 4.36.0](https://lean-lang.org/doc/reference/4.36.0/Error-Explanations/)); one
of them, `lean.inductionWithNoAlts`, is the exact mistake a Natural Number Game player makes in 1.2.

## (b) Each task shape

Common to all: one `<section>` per task with an `h3` ("Task 2. The other side"), a line with stars,
minutes and, where the video shows it, **Shown in the video at 4:12** (a chapter link, `data-t`). Then
the requirements, then the input, then the result, then hints, then the prompt. The result region
sits directly under the button so that at 390 px the learner sees it without scrolling away from it.

### Lean task

On screen, in order:
1. `given` as a read-only code block, labelled "Lean adds this before your code" (visible text, not
   only `sr-only`).
2. Requirements, one per line, as a list headed "To solve it": "Lean accepts the file", "No `sorry`",
   "Without `Nat.add_assoc`", "No warnings", "Must fail with: …". Shown before any attempt (principle 11).
3. The region: `<textarea>` with a visible label "Your proof", line numbers in a gutter drawn by CSS
   counters (or none; never inside the text), `font-size` at least 16 px (iOS zooms below that),
   `spellcheck="false" autocapitalize="off" autocorrect="off"`, rows fitted to the starter plus two.
4. `after`, read-only, labelled "Lean adds this after your code".
5. Buttons: **Check with QED** (primary), **Open in the Lean playground** (opens the whole file).
   One line under them: "Try ideas in the playground, where Lean answers as you type. Check here when
   the goal panel says No goals." Symbols: "Type `\l` for ←, or write `<-`." once per page, where the
   first task needs a symbol.
6. Result region. 7. Hints. 8. Prompt, if the video has one.

States, with copy:
- **Empty / starter.** No result text. Task heading mark outlined.
- **Sending.** "Sending your proof to QED." Button stays enabled for other tasks; this one reads
  **Checking…** and is `aria-disabled`.
- **Checking.** A step list, the current step in words, elapsed seconds and the usual time:
  "Building the file (step 1 of 3). Usually about 30 seconds." Steps: building, exporting, replaying
  through each kernel. The learner may keep editing; the result names what it judged:
  "Result for the proof you sent at 10:42." If the text changed since: "You changed the proof since
  then. Check again to test the new version."
- **Solved.** First line: "Solved. Lean 4.36.0 accepted `add_zero'` as stated above." Then the kernel
  strip with its text alternative ("2 kernels accepted: Lean, nanoda"), the axioms line ("Axioms: none"
  or the list), outputs for `#eval`, and "QED log entry 1234". One line on scope, linked once per page:
  "This proves the statement shown. Whether it says what you meant is your part (episode 4.1)."
  Then the next task's link: "Next: Task 3".
- **Lean error (`failed`).** First line, plain words, from a fixed table keyed by Lean's message:
  "Line 3 of your proof: Lean does not know the name `ih`." Under it, the learner's region with that
  line marked (a `<mark>` and the text "line 3", never colour alone), then Lean's message in full, not
  folded, with its explanation link when Lean names the error. Only the first error. For "unsolved
  goals" show the goal that is left, since that is what the learner needs next. Table rows for the
  first version: unsolved goals, unknown identifier or constant, type mismatch, `rewrite` found no
  instance of the pattern, unexpected token, `sorry` warning, `induction … with` without cases, timeout
  (maxHeartbeats), declaration uses `sorry`. Anything else: "Lean reported an error on line 3." Never a
  guessed cause.
- **sorry / axioms / forbidden / warnings / changed / missing / not_equivalent / plan_changed.** One
  sentence naming the thing and the next step, e.g. "Not solved: `add_assoc_ex` uses `Nat.add_assoc`
  through your lemma `helper`. Prove it without that lemma." "Not solved: the statement of
  `add_zero'` changed. Keep the line Lean adds and write only the proof."
- **Fault.** "QED could not finish this check. Your proof is saved in this browser. Try again in a
  minute." No verdict words.
- **needs Mathlib.** The plan's sentence, the button absent, the playground link present.

Keyboard and screen reader: Tab moves out of the textarea (native behaviour; keep it). With JavaScript,
Enter keeps the previous line's indentation; Tab is not captured. Results: the live region gets one
message per state change ("Checking task 2.", then the outcome), never the step ticks; the step list
is outside the live region. On a result, focus stays where it is. Without JavaScript the form posts,
the check page shows the same states and "Look again" reloads; it adds `<meta http-equiv="refresh"
content="5">` while checking, with a visible line saying it reloads.

390 px: code blocks scroll horizontally inside themselves, never wrap (indentation is meaning); keep
Lean lines in the content under 50 characters so most never scroll; buttons stack full width; the
result sits under the buttons.

### Questions

Each question is a `<fieldset>` with the question as `<legend>`, radios with labels on the whole row
(target 24 by 24 px at least), one **Check answers** for the set. Feedback per question, after
submission, directly under its fieldset: right → "Right." plus the explanation; wrong → "Not this
one." plus why the chosen option is wrong, written per option, without naming the right one;
unanswered → "Choose an answer." and not counted wrong. Above the set, a summary: "2 of 4 right.
Questions 1 and 3 need another look." with links to those fieldsets (the GOV.UK error-summary
pattern), and focus moves to the summary because the learner asked for it. Changing a radio clears
that question's feedback. Without JavaScript the server renders the page with the answers kept and the
feedback in place. Module quizzes mix questions across the module's episodes (principle 12).

### Registry trace

Order: one sentence of task, then **Find an entry** linking to Explore (same tab, the trace keeps its
answers in this browser), then fields: entry (URL or name, `inputmode="url"` off; plain text),
axioms (checkboxes for `propext`, `Classical.choice`, `Quot.sound`, `sorryAx`, and a text field
"Other axioms, comma separated"), status (radios, not a select, so every option is visible), kernels
(checkboxes from the kernels QED runs). Button **Check with QED**. States: entry not found ("QED has
no public entry at that address. Paste the address from your browser."); wrong ("Axioms: yours differ
from the record. Look under Axioms on the entry page."), naming the field and where to look, never the
value; solved: the learner's answers beside the record, with "Compared with verification 8f3a… of
12 December 2026." If the entry was re-verified since: "The entry has a newer verification. Your trace
was compared with the one you saw." Copy for the prompt beside it stays the video's.

### Pull request

Order: the task (open a draft pull request to mathlib4, or review one), what counts ("Opened by you or
reviewed by you. A draft counts. It does not need to be merged."), the URL field, **Check on GitHub**.
States: guest or no GitHub identity → the field is replaced by **Sign in with GitHub** and one line on
why ("QED matches the pull request to your GitHub account."); checking; waiting ("GitHub did not
answer. QED tries again when you open this page. Nothing is lost."); wrong repository; not yours
("Opened by another account, and you have not reviewed it."); solved, with the PR title and number.

### Prompt with folded answer

The video's question, then a textarea "Your answer (kept in this browser, not checked)", then
`<details><summary>The video's answer</summary>`. Writing first is the point (principle 10); the
textarea is optional and the details open without it. No counting, no check mark. Place the prompt
after the task it belongs to, so it reads as reflection on a solved task.

### Project files (C.1 to C.3)

The region is the whole file: a tall textarea (rows 24, resizable), with **Download the file** and
**Load a file** (an `<input type="file">`) beside it, since 64 kB of work must not live only in
localStorage. Requirements as a checklist that the result fills in line by line, each with a text
state ("met", "not met: 2 theorems still use sorry"), not colour. C.1: "Lean accepts the file",
"At least one theorem", "`sorry` is allowed". C.2: progress is the outline's: "3 of 5 theorems proved
without sorry", and `plan_changed` names each theorem whose statement differs from the C.1 plan with
both statements one above the other. C.3: the three checks the video runs (builds, no `sorry`, only
standard axioms), each a line; solved links to the certificate. Long checks: the same step list.

## (c) The page as a whole

- **Order.** Title, number, length, "By the end of this episode you can …", progress line, video,
  chapters, **Mark as watched**, then a short task index ("Tasks: 1 solved, 2, 3", each a link), then
  tasks, then the module quiz where there is one, then **Up next**. Tasks are never locked behind the
  video: some learners try first (principle 6), and the video stays one link away from each task.
- **Video and tasks.** Each task links to the moment the video shows its method. The first task of an
  episode is the video's own worked example ("Repeat the proof from the video"); later tasks fade
  (principle 2). Videos that open with **From last time** give spaced retrieval; the page does not need
  its own.
- **Progress line.** Text, under the title, hidden with no progress: "Module 1: 2 of 5 episodes done ·
  Certificate: 7 of 31 tasks". No bars, no percentages, no streaks.
- **After the last task.** Replace nothing; add one block after the last task: "Episode 1.2 done. All 3
  tasks checked by QED." then the next episode as a card with code, title, outcome and length, and
  **Start episode 1.3**. If the module ends here, the quiz comes first. If the next episode is not
  out: "Episode 1.3 is not out yet. Its tasks are ready." when that is true. Never autoplay.
- **Guests.** Keep the quiet line about this browser. Show it once per page, at the first saved result.

## (d) Do not

- **Streaks, points, confetti, leaderboards, timers.** They lower intrinsic motivation and reward
  speed over understanding (principle 13).
- **Praise of the person** ("Great job", "You're a natural"). Self-directed feedback lowers
  performance (principle 3). State what was verified.
- **A first hint that is the answer.** 1.2 task 1 does this today. Bottom-out first teaches copying.
- **Penalties for hints or wrong attempts.** They push learners away from help they need (principle 7).
- **Model-written hints or error explanations.** AGENTS.md principle 2 allows model output only as a
  labelled opinion, and generated hints have not shown learning gains (principle 7).
- **Every error at once.** Later Lean errors often follow from the first; show the first.
- **Hiding Lean's message.** Reading it is a course outcome (3.2); keep it in full under the plain line.
- **Re-announcing progress** on every poll, or moving focus to a result the learner did not ask for.
- **A rich editor that captures Tab** without an escape, or that needs JavaScript to type.
- **Checking on every keystroke.** Each check is a sandboxed build; the playground is the live loop.
- **"Wrong" alone on a question,** or the right option revealed after one miss.
- **"Simply", "just", "obviously", "easy"** in task copy (learning-design.md § 5).

## (e) Proposed change to an approved decision

**Flagged: design.md § Learn, episode page, "the hint folded".** Proposal: "the hints folded as a
ladder of up to three: a direction, the shape of the next goal, then the video's proof", each `details`
nested inside the one before so they open in order, labelled "Hint 1 of 3". Evidence: principles 6 and
7 (assistance dilemma; help-seeking research; step hints at Khan Academy; hidden hints on the Lean game
server), and the 1.2 finding above. Cost: copy for about 90 tasks, mostly taken from `exercise_hint`
and `exercise.solution`.

Additions that do not change a decision, for design.md when built: "Shown in the video at m:ss" per
task; the requirements list above the region; the Episode done block.

Unrelated inconsistency found while reading: the plan and course-map.md disagree on episodes 0.1 to 0.3
(the plan has 0.1 Install Lean; the live page and course-map have 0.1 What Lean checks). The plan says
the videos win; the page needs the same order.
