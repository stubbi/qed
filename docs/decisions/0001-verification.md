# 0001 Verification runs in QED's own sandboxed jobs

Status: proposed, 2 Dec 2026.

## Context

QED lists a result only after its own verification passed. The prototype checked pairs with a
Python script on one machine. It was forged several times: by comments that hid `sorry`, by
`initialize` blocks that wrote the audit file, by swapping the statement's compiled module, and by
targets that were not propositions. Every one of those attacks trusted something the submission
produced.

AGENTS.md names PISA for Lean checks and comparator acceptance. PISA's Lean side needs v4.34.1 or
later; the largest pair catalogue pins v4.33.1. The v4.36 external kernels were measured on a
v4.33.1 export: two of six do not run on it at all, and the rest check it with their own toolchain's
built-ins.

## Decision

1. Every verdict comes from a `qed-verify` run that QED operates: ordered steps, one sandbox (one pod
   in production) per step, no service account token, no secrets, gVisor and an unprivileged user.
   The trusted side reads only exports, exit codes and hashes it computed.
2. PISA is not a verdict source and is not deployed at launch. Its client stays behind a port with a
   fake, off by default. This departs from the "Checking" row of AGENTS.md.
3. Each environment has a measured kernel profile. Counted kernels decide; advisory kernels are
   recorded. v4.36 and later: the six bundled kernels and `lake comparator`, all counted. v4.33.1:
   the toolchain's own kernel and lean4lean built for v4.33.1, by module replay, counted; the v4.36
   kernels and comparator advisory.
4. Statement identity is a hash of the exported type and the closures of the constants it uses,
   never display text. Binder info is left out because the exporter does not preserve it
   consistently.
5. Each run produces a canonical JSON attestation, appended to a hash-chained log in the same
   transaction as the verdict. Heads are signed with Ed25519 and anchored in Sigstore Rekor.
6. Independent witnesses run `qed-verify` themselves and submit Ed25519-signed results. QED compares
   them per step and per hash and shows the agreement.

## Consequences

- The verifier is ours to audit and test. The attack corpus runs against it on every change that has
  a toolchain.
- For v4.33.1 the counted kernels are two, and library declarations rest on the environment's
  compiled modules until an environment replay is built. Attestations say which profile applied.
- Running every check ourselves costs compute. Cost classes keep large jobs from blocking small ones;
  XL jobs are parked until a worker takes them.
- AGENTS.md's "Checking" row and the PISA lines of `docs/architecture.md` should be updated to match
  this record. That is outside the engine's files and is left to the lead.
