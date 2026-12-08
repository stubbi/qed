# Exact private base capture selector (held)

The worker can select one operator-approved fresh private base pair.
The selector is off when `QED_DEPENDENCY_BASE_CAPTURE` is absent. A set
value must be one bounded strict JSON object with these six fields:

- `owner_anchor_candidate` and `owner_anchor_verification`: canonical
  non-nil UUIDs of an earlier private batch's exact verification.
- `owner_anchor_attestation`: that verification's lowercase sealed
  attestation SHA-256.
- `environment`: exactly `v4.33.1-core`.
- `verify_image`: an exact immutable
  `ghcr.io/stubbi/qed-verify@sha256:<64 lowercase hex>` reference.
- `pair_input_sha256`: the exact existing pair replay-input SHA-256.

There is no user-supplied selector, owner ID, credential, wildcard
or shorthand. Invalid configured JSON is a startup configuration
error. Unset the variable to disable it. Configuration Debug and
lookup failures redact the anchor and owner.

Before any database lookup, the worker must see a loaded private
verification-requests pair, exact candidate external ID, Kubernetes
executor, the exact core environment with no packages, both configured
and descriptor verifier image equal to the pin, and the exact ordered
pair fingerprint. Any mismatch selects nothing.

The read query binds the anchor candidate, verification and attestation
digest. It checks their actual private QED passing finished run,
current generation, candidate and job linkage through the same private
batch, and matching current ownership. It requires an intact ordinary
sealed v3 QED attestation, matching run, subject, environment and
implied passing result. This pre-existing anchor links the operator's
private API probe to its actual owner; it is not a proof or a
dependency admission record. It may have been checked in another
environment. No signing key or signed inclusion claim is derived from
this ownership lookup.

For the new run, the same owner must own the current private candidate
and its independently matched batch item and job. The existing
verification client must still be enabled and entitled to the pinned
environment. The new input generation, exact loaded batch spec,
candidate/job/run IDs, job kind, payload, worker lease, pair runner,
environment and visibility must all match. The run is still unsealed
and no step has started. The batch spec comparison uses the actual
JSON mapping of the loaded pair, omitting only the absent optional
origin (which the batch API keeps separately).

One database read snapshot returns a trusted owner UUID only when
these conditions agree; a missing or mismatched row returns nothing.
Malformed seal or read errors are logged in the worker without private
coordinates, with an ordinary verification fallback before dispatch.
The lookup has a ten-second timeout and no retries. It does not acquire
or replace the existing job lease or create a new grant. The later
record fence remains mandatory.

The selector is an internal worker interface. This change adds no
dispatch call, base capture, reduced replay, check coverage, record
marker, API exposure or production action. It must be paired with the
independently qualified observer and recording path before activation.
