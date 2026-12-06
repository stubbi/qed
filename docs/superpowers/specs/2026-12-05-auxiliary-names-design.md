# Preserve authored theorem names

Issue #93 identifies verified declarations omitted by the auxiliary-name filter.
Keep names such as `eq_comm`, `match_left` and `proof_irrel` in the registry.

## Approach

Restrict the existing `eq_`, `match_` and `proof_` last-component rules to a
nonempty suffix of ASCII digits. Keep the other auxiliary rules and the axiom
exception. Removing those rules would list generated declarations; keeping the
broad prefixes would continue dropping authored theorems.

This changes listing only. It does not alter kernel checks, verdicts, hashes or
existing attestations. Previously affected projects need a new verification run.
The trusted-side change needs an independent review and normal required CI.

## Evidence

Exercise the real filter with authored, generated, empty, mixed and Unicode
suffixes. Test `analysis::list` with parsed exports to show the authored theorem
is listed while numbered auxiliaries stay hidden. Preserve axiom listing.
