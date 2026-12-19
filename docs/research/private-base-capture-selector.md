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
  `ghcr.io/stubbi/qed-verify@sha256:<64 lowercase hex>` reference,
  optionally carrying QED's canonical `:main-<14-digit UTC>-<7 lowercase hex>`
  release tag before the digest. The full reference must match exactly.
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

## Exact consumer trial selector

`QED_DEPENDENCY_TRIAL` is independently off when unset. Its bounded
strict JSON value is one object or an array of one or two objects.
Every entry has these fields:

- `eligibility`: the complete six-field base-capture selector shape
  above, including a single exact pair fingerprint and the same owner's
  private anchor.
- `mode`: exactly `full` or `incremental`.
- `base_verification`: canonical non-nil UUID of the exact base record.
- `base_attestation_sha256` and `base_module_key`: exact lowercase
  digests identifying one sealed and signed base locator.
- `bundle_sha256` and `check_report_sha256`: exact lowercase digests
  of the expected bundle and qualified report.
- `log_key_hex`: the independently pinned 32-byte Ed25519 public key,
  lowercase hexadecimal. Invalid or weak public keys are refused.

Both selectors check the same exact loaded pair context before any DB
lookup. If both match, neither can select; the worker can reject the
conflicting configuration before dispatch. The mode is not inferred
from another flag or from whether evidence resolves. A selected
trial carries the owner and its exact config pins, not admission.
Its actual signed inclusion, exact bundle/check coverage and
materialization must still be validated before dispatch and recording.
Do not switch an already selected research run to a less checked
mode on a failure. No actual execution or marker insertion is
installed by this selector.

A two-entry group uses the same exact private owner-anchor, core
environment, verifier image, base verification/attestation/module,
bundle, check report, and pinned log key. Only distinct fresh pair
fingerprints and explicit modes can differ. Duplicate or overlapping
entries and groups larger than two are refused. This allows an exact
two-input matched crossover without an additional worker roll per
input. A base-capture selector conflicts only with the matching
current input. It never selects the first entry as a default.
