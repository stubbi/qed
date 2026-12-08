# Bounded dependency log inclusion

Status: held, 8 Dec 2026. The future private immutable pair pilot and
package registry both need signed QED log inclusion of the exact earlier
attestation. This component verifies only inclusion under the public
key its trusted caller supplies. It does not fetch keys or records,
decide a proof, authorize a dependency, grant reuse or change a verdict.
No live path calls it.

The log's current hash chain binds each entry to its sequence, previous
entry digest and sealed attestation digest. A signed head binds its
sequence and exact final entry digest. An inclusion proof for entry N
is the complete dense ordered suffix from N through the selected signed
head H, together with that head. A larger signed sequence alone does
not prove inclusion.

Require the exact attestation digest, entry sequence and entry digest
from the verified earlier run record. Receive the suffix and the exact
signed head, and use the independently pinned historical QED verifying
key. Check the entry and head digests and canonical signature encoding;
verify the head using the existing Ed25519 log verifier. Require
exactly H-N+1 entries within the initial bound of 4,096. Check every
sequence, canonical entry checksum and prev link, starting with the
target's own checksum. The last entry must be exactly the signed head.
The genesis prev is required only if the target is entry 1; otherwise
the suffix proves nothing about the omitted prefix.

The returned typed inclusion locator binds the target, full signed
head and full SHA-256 of the key actually used. Its private fields can
only be constructed by checking the supplied proof. Retain the actual
attestation, suffix, signed head and trusted-key provenance alongside
the locator; serialized locator bytes are not proof. This result does
not establish a latest head, a globally consistent or fork-free log,
Rekor anchoring, current key authority, possession of artifact bytes
or a passing check. Caller trust in a published signing key and
verification of the attestation's own seal remain separate.

## Integration gate

The future common authorized adapter must resolve the exact earlier
verification and immutable check identity for this owner and closure,
not an unscoped hash hit. Verify the actual sealed attestation and
its association with the exact log entry. Select the first available
trusted signed head covering that entry, with independently justified
key provenance. Fetch the complete contiguous suffix in bounded pages,
cap entry count and serialized input bytes before allocation, and refuse
gaps, reordering, mismatches or unavailable history. Retain evidence
rather than inferring inclusion from a status string or later sequence.
A verified suffix is necessary but not sufficient: actual per-view
checker/byte/coverage bindings, artifact verification, current
authorization and admission/revocation still govern reuse. No public
or cross-owner association follows from this primitive.

The 4,096-entry cap is an initial held proof bound. It is not a measured
capacity or latency claim. If the first covering head exceeds the bound,
hold the dependency pending a separately reviewed proof strategy. Do not
fall back to a full unbounded log scan or infer placement under another
head.
