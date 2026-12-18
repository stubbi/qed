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

A Lean task now has fixed Lean before and after the region the learner edits, names the task
fixes (`expect`), constants of the task the learner defines (`varies`) and requirements (`clean`,
`forbid`, an expected `error`, `equivalent`, `sorry`, `contains`, `plan_of`, `min_theorems`). The
site builds one file from them and QED verifies it as before. `qed_core::learn_rules::evaluate`
decides the outcome from what the verification recorded: the declarations of the export with
their hashes, axioms and the constants they use, the kernels that accepted the run, and Lean's
build log. The site writes the outcome of a check. It writes no verdict.

**Why the region cannot make a fixed check pass.** The learner's text comes before the course's
lines that follow it and can change what Lean makes of them. QED does not trust the place of a
declaration in the file, the words of Lean's messages, or what the text seems to declare. It
trusts the kernel-checked export, and it refuses text it cannot judge.

*Fixed declarations are pinned by value.* Each expected name must be in the export under exactly
that name, with the exported type it has in the task's reference file. QED builds the reference
from the fixed parts and the starter, without the learner's text. A type hash names the
constants it mentions and does not follow them. A region could declare a fixed definition first
with another value, prove the fixed theorem about it, and then end with `#exit` or open a
namespace so that the course's own copies never count. So QED also compares what the expected
declaration depends on. When nothing varies, its `statement_sha256` must equal the reference's.
That hash covers the closure of the constants its type mentions, values of definitions included.
An expected declaration that is a definition must also have the reference's value hash. When a
task lets the learner define some constants, every other constant of the reference that the
declaration reaches through its uses must be the reference's: a theorem by its type hash, a
definition also by its value hash. An inductive type is compared with its constructors. Its own
`statement_sha256` covers its type only. A constructor's covers the closure of the type it
constructs, and that closure covers every constructor. So a fixed inductive type must have the
reference's constructors, each with the reference's `statement_sha256`. A structure's constructor
`mk` is not listed, and its projections stand in for it. A plan is kept only when each of its theorems has the same
`statement_sha256` in the project, so a definition of the plan cannot be changed under its name.

*Axioms are counted for every declaration.* `sorry` or an axiom beyond `propext`,
`Classical.choice` and `Quot.sound` in any declaration of the file leaves the check unsolved.

*An equivalence cannot refer to itself.* The course's proposition is `def qed_statement : Prop :=
(…)`, placed before the region. The file ends with `theorem qed_same : qed_statement ↔ type_of%
@T`, and `type_of%` takes the type of the learner's theorem `T` itself. The verifier hashes an
expression from the hashes of its parts, so QED computes the only type `qed_same` may have from
the recorded type of `T` and compares. A test in `qed-verify` holds this computation to the
verifier's. `T` must not reach `qed_statement` or `qed_same` through any constant of the file
(below): a theorem stated as the course's proposition is equivalent to it by `Iff.rfl` and
says nothing. An equivalence task never allows `sorry`.

*Messages can be forged, so an error task only deletes lines.* A learner can write the expected
error with `fail`, `throwError` or `logErrorAt`, or print text that looks like one. A task that
asks for an error therefore takes only the starter with lines deleted, as the video teaches; the
site refuses any new line. Of the remaining messages, only the first from the learner's first
line onward counts, and it must be the expected error inside the learner's lines.

*What a declaration uses is followed through every constant of the file.* The verifier leaves out
of the listed declarations the names Lean gives its own constants (`mk`, `rec`, `match_1`,
`proof_1`, private names and others; `qed_core::listing::auxiliary`, which the verifier and the
course share). A learner can give a helper such a name, as with `instance (priority := low)
Foo.mk`, Mathlib's `alias` or `irreducible_def`. So for each declaration of a native run the
verifier records `module_uses`: every constant it reaches through the constants the file's own
module adds, unlisted ones included, up to the constants of other modules (docs/verification.md).
`forbid` refuses a check when a forbidden constant is in the `module_uses` of any declaration of
the file. An equivalence is refused when `qed_statement` or `qed_same` is in the `module_uses` of
the learner's theorem. A list the verifier cut at its bound refuses the check. A verification from
before the column has no `module_uses`. For it QED follows `uses` through the listed declarations,
and it refuses a check whose closure reaches a constant of the file it cannot look into.

*Metaprogramming is refused where a requirement reads the log or the closure.* For `clean`,
`error`, `equivalent` and `forbid`, the region may not hold, outside comments and string
literals, `set_option`, `#guard_msgs`, `nolint`, macros, syntax, notation, elaborators,
`run_cmd` and its kin, `run_tac`, `by_elab`, `#eval`, `initialize`, `attribute`, Mathlib's
`notation3`, `simproc`, `dsimproc` and `declare_simp_like_tactic`, or an attribute that hooks into
the elaborator. Each can hide a warning, write a message, or declare what the text does not show.

A task must ask for something: expected names, an error, an equivalence, a plan or a number of
theorems. The course refuses a Lean task with none of them, and `learn::submit` refuses such a
check.

*Open.* A fixed structure without fields has no projection to stand in for its unlisted
constructor, so a field the region adds to it goes unseen.
