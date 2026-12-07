# Cold verifier diagnostic (not a cohort measurement)

Left to Solve Actions run 47733658716, PR #218724:
https://github.com/lefttosolve2/open-math-agents/actions/runs/47733658716

Original merge commit 09019996cacbf7d843b3f1b9cfeb57bf7ebe23c6. Source:
- statements/mo-335792.lean (original SHA-256 405c91e6bb144d8666deaa71959292f854b272fd0da32393545cdad76c562798)
- proofs/mo-335792.lean (original SHA-256 fdfc873fbe7ca42ca13a372c9ff34b541fd730cd13daea17d1d03cff2cbfd696)

Source licensed Apache-2.0; license and original credit retained. The
statement is converted from an admitted theorem into a proposition
definition, and the solution's final type refers to that definition
instead of type_of%. Its proof body is unchanged. The two wrapper
modules give QED's project comparator an independently stated
negation, with the solution proving it using OMA.disproof. No change is
made to the original source repository. This adapts the pair for the
existing Lake project API and is diagnostic only, not byte-identical
pair benchmark evidence. The pinned FC and Mathlib revisions match
the original environment; the imports only use the listed Mathlib
submodules. The verifier builds dependencies from source.
