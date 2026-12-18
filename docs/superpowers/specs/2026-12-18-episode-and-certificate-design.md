# Episode pages, task pages and the certificate's evidence

Status: approved by the owner on 18 Dec 2026 (mockup "episode page, version 4" and the
three measures against copied answers). Follows `2026-12-18-course-page-design.md` and uses the
same rule: show each piece of information when it is needed, not before.

## Why

An episode page is where the learning happens. The owner wants it clean, focused and free of AI
prose, with three ways to work: stacked, video beside the tasks, and one task on its own page. A
playing video keeps playing in a corner while you scroll.

The answers to most tasks are in the videos by design. A certificate can't be protected by keeping
answers secret. Its worth comes from evidence anyone can check: the learner's own final project,
a rule that a copied final project does not count, and facts about how the work happened.

## Non-goals and anti-goals

- No paste blocking, keystroke tracking, timing traps, or third-party CAPTCHA or bot scripts.
- No accusation and no score. The record states facts. A person never changes a verdict.
- No per-learner task variants in this change.

## 1. Episode page, stacked (default, every width)

Top to bottom:

1. One line: the course name (link to the course page) on the left. Previous and next episode
   codes (`← 1.1`, `1.3 →`) on the right, and on screens 1200 px and wider the layout switch.
2. Title (h1), then one line of facts: `{code} · {n} min · {k} tasks`, with the count of tasks
   that exist.
3. The video, with a centred play button. It uses the same click-to-load YouTube embed as today
   (no YouTube request before the click). An episode without a video shows the current
   "Video soon" placeholder in the same 16:9 box.
4. Under the video: **Chapters** folded (a `details`; chapter times seek the player when it is
   loaded and link to YouTube at that time otherwise), and on the right a text action
   **Mark as watched**. The player also marks the episode watched when the video ends, as today.
5. The task list. One task row per task, as a `details`:
   - The summary row: a progress square (outlined, or filled when solved), **Task {i}.** and the
     task's title, and on the right the stars (or **Solved**) and **Open on its own**.
   - Open by default: the first unsolved task only. Solved tasks fold to their row.
   - The body: requirement tags (short labels for the task's requirements, such as **No sorry**
     and **Standard axioms only**; derive them from the task's `require` and kind; keep the
     existing full requirement text available to screen readers and in the check result), the
     fixed Lean (`given`), the proof field, **Check with QED** (the only button), a text link
     **Lean playground**, and the hint ladder (**Hint 1 of 3** opens the next hint each time).
   - Question tasks, registry tasks and pull-request tasks keep their current controls inside the
     same row structure.
6. After the first solved task in this browser for a guest, once, under that task's result:
   **Saved in this browser. Sign in to keep it on every device.** with Sign in as a link. Never
   for a signed-in learner.
7. Under the tasks: the download link for the episode's `.lean` file as small text.
8. The next episode as one surface: **Next episode** and its code and title, and a button
   **Go to {code}**. On the last episode, the link to the certificate claim when the learner has
   finished, otherwise the course page.

Removed from the episode page: the module breadcrumb, the "By the end of this episode you can"
line, the rail with all episodes, the **Tasks** heading and its paragraph. The statement
disclaimer moves into the check result, where the result names exactly what Lean checked.

The success result says what QED checked, without praise: **Solved.** Then the Lean version that
built it, the kernel strip with one square per kernel and **{a} of {k} accepted**, the axioms,
and a link to the log entry. Failure results stay as they are today.

## 2. Side by side (1200 px and wider)

A two-option switch **Stacked | Side by side** in the top line. Side by side puts the title and
facts line across the full width, then two columns: the video, its progress and the Chapters line
on the left (about 54% of the width), sticky at the top of the viewport while the right column
scrolls; the tasks on the right. The first task row's top edge lines up with the video's top edge.
The choice is stored in `localStorage` and applies to every episode. Below 1200 px the switch is
hidden and the page is stacked. Without JavaScript the page is stacked and the switch is not shown.

## 3. A task on its own page

`/learn/{slug}/{code}/{i}` where `{i}` is the task's 1-based number. (The existing
`/learn/{slug}/{code}/assignment.lean` route stays.) Server-rendered, works without JavaScript.
Contents: a top line with `← {code} {episode title}` and **Task {i} of {k}**; the task title as
h1; the stars and **Shown in the video at {time}** (from the task's `at`, linking to the episode
page with the player at that time); then the same body as in the list, with a taller proof field.
After a solve: the result, then **Next: task {i+1}** or **Next episode**. The canonical URL is
the task page; it is indexable like the episode page. An out-of-range number is a 404 that names
the episode's task count and links to the episode.

Progress, drafts and hint rungs are shared with the episode page (same storage keys).

## 4. Corner player (stacked layout only)

When the video is playing and its box scrolls fully out of view, the same player element moves to
a fixed box in the lower right corner and keeps playing: no reload, no lost position. 300 px wide
on wide screens, 200 px on phones, above the safe area and above an open on-screen keyboard. Never
over the Check button: when it would cover the focused task's button, it moves up. Controls: the
episode code and time, **Back to video** (scrolls up, the player returns), and a close button with
the accessible name **Close player**, which pauses and returns it. With reduced motion it appears
without a transition. Paused video does not float. Keyboard: the corner controls are reachable
in order after the page content; Escape closes it.

## 5. The final project leads the certificate

The certificate page (`/certificates/{id}`) shows, in this order:

1. The certificate itself (unchanged design).
2. **Final project**: the learner's project title (the plan's first theorem name if there is no
   title), each of its theorem statements as Lean, and its QED record (run date, kernel strip,
   axioms, log entry), from the C.3 check.
3. **Record**: facts as one short list (see 6).
4. The full list of tasks as today, worded per kind.

## 6. The record

Computed from the learner's own rows at issue time and stored with the certificate, so the page
never changes after it is issued:

- **Worked from {first solve date} to {last solve date}**
- **{n} checks run**: count of check submissions by the learner on the certificate's path.
- **{m} of {k} Lean tasks passed on the first check**.

No judgement words. The JSON form of the certificate carries the same fields.

## 7. A copied final project doesn't count

When C.3 settles as solved, QED computes the project's fingerprint: SHA-256 over the sorted,
deduplicated statement hashes (`statement_sha256`) of the theorems in the submitted file, without
`qed_` names. If another learner has a solved C.3 with the same fingerprint that was submitted
earlier (by the check's submission time), this check fails with the outcome **Same project as
an earlier submission** and the message: "This project's statements match a final project that
another learner submitted on {date}. Final projects must be your own. Change or extend the
statements and check again." The earlier learner is never named. A learner may resubmit their
own project. The rule runs in the worker's settle step from data QED already has; no person is
involved. Stored with an additive migration (a fingerprint column on the solved row or the check,
with an index for the lookup). The outcome is a new allowed value in the check outcome schema.

## Constraints

- AGENTS.md: writing rules, the square's meanings, WCAG 2.2 AA at 390 and 1280 px, keyboard only,
  works without JavaScript, one stylesheet, page budgets as tests.
- Use the site's real tokens and classes: `xp-btn` and `xp-btn solid`, 2 px action radius, 3 px
  card radius, `#191917` surface, `#f3f0e8` and `#201d18` for solid actions, Plex, STIX, JetBrains
  Mono, 16 px for editable text, 44 px targets.
- Migrations are additive, named after the highest existing number.
- No hardcoded counts.

## Tests

- Episode page for a guest: one task open (the first unsolved), the requirement tags, one
  primary button per open task, no rail, no outcome line, the next-episode surface.
- Task page: 200 for each valid number, 404 for 0 and k+1, canonical URL, works with JS off.
- Layout switch: hidden below 1200 px; side-by-side alignment of the first task row with the
  video top (browser test).
- Corner player: appears only while playing and out of view, returns on Back to video and close,
  Escape closes it, reduced motion (browser test with a stub player).
- Fingerprint: same statements, different learners → second fails with the new outcome; same
  learner resubmitting → solves; different statements → solves; order of theorems doesn't matter.
- Certificate: final project section and the record facts, also in JSON; the record does not
  change after issue.
- Sign-in prompt: shown once for a guest after the first solve, never for a signed-in learner.
