# ADR 0014: The course on /learn

Status: accepted (the owner's request of 6 Dec 2026 to build the course on qedsquare.com).

## Context

QED is making a free video course, Lean 4 from Scratch, with a few tasks per episode. The videos
are hosted on YouTube. People should be able to start from a video or a search without an account,
keep their progress when they sign in, and earn a certificate they can show on LinkedIn and on
their QED profile. A task counts only if QED checked the proof, the same way it checks everything
else.

Two parts of this touch the engineering standards: the page has to embed a third-party player,
and the site has to get verdicts on learners' proofs. PISA, the checker that the original design
used for single files, is not used (AGENTS.md, Checking).

## Decision

**Checks are private native drafts.** The site writes the learner's proof under the task's fixed
statement into one Lean file and queues it with `native::enqueue`, owned by the identity
`agent:qed-learn`. The worker verifies it like any draft: a sandboxed build, the export, every
counted kernel and the axiom check. The site reads the outcome from the private verification and
the declarations it recorded. With each check it also queues the task's reference file, the
statement with `sorry`, which identical requests share. A task is solved only when the theorem has
the reference theorem's exported type and its judgement is `verified`;
`sorry`, an extra axiom, a missing theorem, a failed build and a fault are reported as such.
Identical files share one draft, so a common proof is checked once. Learners' proofs are not
published to the registry. The site writes no verdict: it reads them.

**The video plays from YouTube's privacy-enhanced domain, after a press.** Episode pages show
QED's own image with a play button, a link to the video on YouTube. The script replaces it with
an iframe from `https://www.youtube-nocookie.com` on the first press. The content security policy
of `/learn/` pages allows that one frame source; no other page allows frames. The iframe API is
used through `postMessage` only, without YouTube's script, to mark an episode watched near its end.

**Guests are a cookie, not script storage.** A visitor's progress is keyed by the SHA-256 of a
random secret in a first-party, HttpOnly, SameSite=Lax cookie that lasts 400 days, created on the
first thing they record. Script storage would be cleared by Safari after seven days without a
visit. The first request after sign-in moves the browser's progress to the account and clears the
cookie, whichever way the person signed in.

**Certificates belong to accounts.** A certificate is issued once per account, course and part,
only when every task of the part is solved and every quiz passed, and it records each solved task
with the log entry of its check. Its ID is eight characters of Crockford base 32. The page is
public and not indexed; LinkedIn's Add to profile and Share links carry its address and ID. The
holder's statement about AI tools is stored and shown as theirs.

## Consequences

- The course is content in `web/courses/lean-4-from-scratch.json`, validated at start-up and by a
  unit test. Videos, tasks and quizzes are added by editing it (docs/learn.md); certificates stay
  closed until `certificate.open` is true.
- A course check costs one small native build. The site limits checks to 60 an hour per address.
- If the worker is down, checks wait in the queue and the page says so; nothing is marked solved.
- The stylesheet budget rises from 80,000 to 88,000 bytes for the course's styles (2.3 kB
  gzipped), recorded in `tests/landing.rs`.

## Amendment, 18 Dec 2026: tasks judged by their requirements

A Lean task now has fixed Lean before and after the region the learner edits, names whose types
the task fixes (`expect`) and requirements (`clean`, `forbid`, an expected `error`, `equivalent`,
`sorry`, `contains`, `plan_of`, `min_theorems`). The site builds one file from them and QED
verifies it as before. `qed_core::learn_rules::evaluate` decides the outcome from what the
verification recorded: the declarations of the export with their exported types, axioms and the
constants they use, the kernels that accepted the run, and Lean's build log. The site writes the
outcome of a check. It writes no verdict.

**Why the region cannot make a fixed check pass.** The learner's text comes before the course's
lines that follow it, so it can change what Lean makes of them. QED therefore never trusts the
place of a declaration in the file. It trusts the kernel-checked export.

- Each expected name must be in the export under exactly that name, with the exported type the
  same name has in the task's reference file. QED builds the reference from the fixed parts and
  the starter, so the learner's text is not in it.
- A namespace opened in the region renames every later declaration. The expected name is then
  missing, and the check is unsolved.
- Notation or a macro from the region changes how the fixed lines elaborate. Their exported type
  then differs from the reference's, and the check is unsolved.
- A region that declares a fixed name again, `qed_statement` included, stops the build. `#exit`
  or an unclosed section keeps the fixed lines out of the export, so their names are missing.
- Axioms come from the export for each declaration. `sorry` or an axiom beyond `propext`,
  `Classical.choice` and `Quot.sound` in any declaration of the file leaves the check unsolved.
  A macro that turns a fixed tactic into `sorry` shows up as `sorryAx`.
- For an equivalence, the course's proposition is `def qed_statement : Prop := (…)`, placed
  before the region where the learner cannot reach it. The file ends with
  `theorem qed_same : qed_statement ↔ type_of% @T`, and `type_of%` takes the type of the
  learner's theorem `T` itself. The verifier hashes an expression from the hashes of its parts,
  so QED computes the only exported type `qed_same` may have from the recorded type of `T`, and
  compares. A test in `qed-verify` holds this computation to the verifier's. Another constant in
  place of `qed_statement`, another theorem in place of `T`, or `qed_same` inside a namespace
  fails the comparison. `qed_same` must also rest on the standard axioms only.
- `forbid` follows the constants each declaration uses through the file's own declarations, so a
  helper lemma does not hide a forbidden constant. Lean's private names, names that start with
  `_` and abstracted proofs are not among the declarations QED lists, so QED cannot see what they
  use. When a check reaches one, it fails.

The build log only ever decides against a learner, with one exception: a task that asks for an
error. A learner can print text that looks like one of Lean's messages, but it always sits inside
a message the learner caused, and that message comes first. So only the first message from the
learner's first line onward counts, and it must be the expected error inside the learner's
lines. `clean` needs the whole log, and refuses `set_option` and `#guard_msgs` in the region,
which could silence a warning.

A check without expected names must state a requirement; the course refuses a Lean task with
neither, and `learn::submit` refuses such a check.
