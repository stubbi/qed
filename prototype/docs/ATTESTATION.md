# Attestations

One verification run produces one JSON record, schema `qed.attestation/v2` (verifier 0.2.0).
Records written by verifier 0.1.0 have schema `qed.attestation/v1`; see "Superseded logs" below.

| Field | Content |
|---|---|
| `subject.entry` | `p-` + first 12 hex digits of the proof file's SHA-256 |
| `subject.proof_sha256` | Full digest of the proof file |
| `subject.statement_sha256` | Full digest of the source of the module that declares the registered statement |
| `subject.statement_modules`, `subject.statement_closure_sha256` | Every statement-side module compiled for the run, in build order, and one digest over all their sources (a reduction chain has several) |
| `subject.target`, `subject.target_module` | Fully qualified name of the registered statement, and the module that must declare it |
| `subject.statement_origin` | `registry` (the registry's own store), `imported` (an upstream checkout) or `submitted` (sent with the proof). The last two are linted; every origin is compiled in the sandbox |
| `subject.source`, `subject.source_id` | For imported entries: the source and its problem id |
| `claim.result` | `pass`, `fail` or `fault`. `skipped` appears only in records that are not logged (the entry needs an environment this runner lacks) |
| `claim.level` | `A3` or `A2` on a pass, `A0` otherwise |
| `claim.reason` | Empty on a pass. Otherwise what stopped the run |
| `claim.polarity` | `proof` or `disproof` (the theorem states the negation of the registered statement) |
| `claim.theorem`, `claim.kind` | The declaration that was audited. Only `theorem` passes |
| `claim.statement_match` | The theorem's type is the registered statement, or its negation, as an elaborated term |
| `claim.axioms`, `claim.permitted_axioms` | What the theorem depends on, and what the policy allows |
| `claim.replay` | `pass`, `fail`, `timeout`, `killed`: what `leanchecker` did. `audit`: `leanchecker` was not run and the audit program re-checked the module in the kernel. `not run`: the run stopped earlier |
| `claim.policy`, `claim.policy_revision` | The lint policy |
| `environment` | Toolchain, Lean commit, every dependency revision, platform, their digest `env_sha256`, the verifier version, and `verifier_sha256` (verifier code, audit program, sandbox script, policy) |
| `run.stages` | Per stage: `ok`, `sandboxed`, wall and CPU seconds, peak memory. Stage names: `lint`, `lint-statement`, `statement`, `compile`, `audit`, `replay` |
| `run.sandbox` | How every Lean process of the run was isolated, or `none` |
| `run.sealed` | SHA-256 of the compiled submission that was audited, and one digest over the compiled statement modules |
| `run.limits`, `run.runner` | Time, file size, process and memory limits of the run, and where it ran |
| `log_sha256`, `log_tail` | Digest and last 1,500 characters of the compiler and audit output. A submission can print while it is elaborated, so this is text chosen by a stranger: show it escaped, and do not run a verifier on a machine whose world-readable files are private |
| `attestation_sha256` | SHA-256 of the canonical JSON of everything above |

## What each result means

- `pass`: lint clean; statement modules and proof compiled in the sandbox; the audit found a theorem
  declared by the submitted file whose type is the registered statement (declared by the registered
  module) or its negation, with axioms inside the permitted set; every declaration of the compiled
  module passed the kernel again, by `leanchecker` (level A3) or by the audit program (level A2).
- `fail`: one of those checks looked at the submission and said no. Level A0. A failed kernel
  replay is a fail, never a pass at a lower level.
- `fault`: the run did not reach a verdict. The statement did not build, a time or memory limit was
  hit, the sandbox could not be set up, or the audit did not produce exactly one report. A fault
  says nothing about the proof; run it again, with a longer limit if that was the cause.

No pass is issued without a kernel re-check that happens outside the process that elaborated the
submission. A submission can run its own code while it is elaborated and register a declaration
the kernel never saw (`verifier/fixtures/attacks/a09_unchecked_declaration.lean`); the re-check is
what rejects it.

What no level below A4 excludes: a compiled module crafted to exploit a memory-safety bug in
Lean's module loader. The audit and the replay load the submission's compiled module, in a sandbox
that can write nothing, and they are still Lean reading bytes an attacker chose.

## The summary

`qedlib.attest.summary` is the compact form the site shows: `entry`, `result`, `level`, `polarity`,
`axioms`, `reason`, `replay`, `toolchain`, `mathlib` and `env` (first 12 hex digits), `verifier`,
`at`, `wall_s`, `cpu_s`, `rss_mb`, `sandbox`, `runner`, `sha` (the record's `attestation_sha256`).
`tools/build_site.py` adds `seq`, the record's position in the log.

`qedlib.attest.verdict(att, uid, sid)` is the document a runner writes to the store for a submission
made on the site: the summary plus `uid`, `sid`, `psha` (proof digest) and `ssha` (statement
digest). The page shows a verdict only when all three of `uid`, `psha` and `ssha` equal the
submission's.

## The log

`attestations/log.jsonl` holds one record per line: `{seq, prev, attestation, entry_sha256}` with
`entry_sha256 = sha256(canonical({seq, prev, attestation_sha256}))` and `prev` the previous
record's `entry_sha256` (64 zeros for the first). `qed log-verify` re-checks every seal and link.
`qed log-append` locks the file, verifies the existing chain, and only then writes.

The site publishes the log itself (`manifest.files.log`), its head and the number of records. If
you saved a head and a later log does not contain a record with that `entry_sha256`, the log was
rewritten. QED does not yet sign the head or post it to an outside timestamp service, so the
operator could still regenerate the whole chain; that is planned.

## Superseded logs

`attestations/superseded/log-0.1.0.jsonl` holds the 38 runs made with verifier 0.1.0. That version
could be made to report a pass for a false statement in several ways (the files under
`verifier/fixtures/poc/` and `verifier/fixtures/attacks/` are the regression tests). Nothing
suggests the 38 imported proofs used any of them, and their records still verify as a chain; they
are kept as history and are replaced by runs of the current verifier
(`tools/sample_sweep.py` lists those 38 ids first). Until that sweep has run,
`attestations/log.jsonl` is a copy of the superseded log so that the site keeps building.
