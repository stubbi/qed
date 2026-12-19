# The course page, cleaned up

Status: approved by the owner on 18 Dec 2026 (mockup "course page, version 4"). This records it.

## Why

The course page at `/learn/lean-4-from-scratch` showed a first-time visitor a label, a summary,
three pills, two actions, a reassurance line, a teaser, "How it works", a certificate section and
five questions. The owner found it crowded and AI-sounding. The goal is a page that gets a visitor
to start episode 0.1, and gets a returning learner back to where they stopped, with only the
information each needs at that moment.

## Rule

Show each piece of information when it is needed, not before. The course page answers three
questions: what is this, what do I get, where do I start. Everything else moves to the step where
it matters.

## The page

**Hero, first visit.** Two columns at 1280 px, one column below 700 px.

- Left: the title **Lean 4 from Scratch** (IBM Plex Sans 600, 60 px, line height 1.08, tracking
  −0.045 em, one line on wide screens), one qualifier line **A free video course in 42 episodes**
  (14 px, body colour, tabular digits, the count from the course file), and one button
  **Start episode 0.1** in the site's solid button (`xp-btn solid`: 2 px radius, 44 px tall,
  `#f3f0e8` on `#201d18`, 600 15 px). Nothing else: no label above the title, no pills, no
  sign-in link, no reassurance line.
- Right, 400 px wide: a sample certificate drawn with the certificate's own styles. The QED mark,
  **Your name** in the holder's type at a muted colour, the course name with the square, and one
  foot line: **{n} tasks solved** on the left, **qedsquare.com/certificates/{sample id}** on the
  right. A small outlined **Sample** tag in its top corner. No caption under it, no explaining
  sentence on it. `{n}` is the number of tasks on the certificate's path, from the course file.
  The sample is an image of what you earn, never someone's record: it has no real ID that
  resolves, no date and no holder.

**Hero, with progress.** The qualifier line becomes **{done} of {n} tasks done**; the button becomes
**Continue with {code}** to the first episode with an unsolved task (or the next unwatched one);
the certificate shows the learner's name if signed in (otherwise **Your name**), the foot line
**{done} of {n} tasks solved**, and a thin bar with one segment per required module, filled when
the module is done. The Sample tag stays until the certificate is claimed.

**Episode list.** Directly under the hero, after one rule; no heading, no legend, no intro
paragraph. One row group per module: module number and name on the left (260 px column, on the
same line as the first episode), episodes on the right. Each row: code (JetBrains Mono 13 px,
muted), title, status on the right. Rows are 40 px tall, 44 px on touch screens, with the hover
surface `#191917` and 2 px radius.

- Status: a small play mark and the length when the video is out; **Video soon** when only the
  tasks are; **Not out yet** when neither (no link, muted title).
- **Up next.** The one episode to do next has the surface `#191917`, a 2 px inset bar in ink on its
  left, a muted **Up next** after its title and a small solid button on the right: **Play, {n} min**
  when its video is out, **Start** when only its tasks are. First visit: episode 0.1. With
  progress: the episode the Continue button points to.
- Progress squares (done, started) appear in the code column only once the learner has progress.
  The square keeps its one meaning (AGENTS.md brand rules).
- Required modules first, then the two optional modules under **Optional modules**, listed the
  same way.

**Removed from this page, and where it goes**

| Removed | Now |
| --- | --- |
| Label, summary paragraph, three pills | Gone. Title and qualifier carry it. The meta description keeps a summary for search engines. |
| Sign-in link and "progress stays in this browser" | Episode page, after the first solved task: **Saved in this browser. Sign in to keep it on every device.** |
| "Reading a proof you didn't write" teaser | Episode 4.1, where it is taught. |
| How it works | Gone. Each task lists its requirements. |
| The certificate section | The hero shows the certificate. Details stay on the claim and certificate pages. |
| Questions | Gone from this page. The AI-tools question is asked on the claim form; what counts as solved is in each task's requirements. |

## Words

No eyebrows, no explanatory sentences on the certificate, no headline reveals, no time promises.
AGENTS.md writing rules apply.

## Unchanged

Episode pages, the claim and certificate pages, the badge and the OG images keep their current
design in this change. They get the same treatment in a follow-up, from their own mockups.

## Tests

- The course page HTML for a guest has exactly one primary button, no element with the label
  class above the title, and no FAQ or certificate section.
- Up next marks exactly one row: 0.1 for a guest; the Continue target with progress.
- Status words per row state (video out, tasks only, nothing).
- With progress: qualifier, Continue target and certificate foot line read from the learner's
  progress.
- 390 and 1280 px, keyboard only, axe clean (the existing e2e checker).
- The page weight budget holds.
