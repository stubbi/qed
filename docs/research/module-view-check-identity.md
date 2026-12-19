# Module view and check identities

Status: held, 8 Dec 2026. The descriptors exported from `qed_core::package` address
the exact reuse identity in ADR 0028 (sections 3 and 4). They do not add a proof
check, package run, log inclusion verifier, admission, API, database or runtime
route. The existing module registry and the verifier remain unchanged.

## Identities

- `qed.module-view/v1` names the module, toolchain manifest, ordered selected
  compiled target parts (kind and SHA-256), ordered resolved direct imports
  (module, origin, mode and chosen parts), and the digest of the complete
  measured import view from the module record. A view descriptor can be
  constructed only with existing, distinct selected target parts in canonical
  part order. It does not derive the complete graph digest or choose the parts.
  The trusted import-view recorder must establish those facts, including
  transitive ordering, part choices and every import flag in a qualified mode
  encoding. Native Lean 4.33.1 ordinary and split headers contain two ordered
  Init imports, both `import_all=false` and `is_exported=true`, one
  `is_meta=false` and one `is_meta=true` (native module-inventory research).
  Therefore repeated module names and repeated edges retain their exact order
  and multiplicity; this layer does not collapse them or infer equivalence.
  A module record names one measured import view. Additional effective views
  require separately recorded and qualified measurements, not inferred subsets.
  The module source key and target
  package manifest are not check identity substitutes: two independently
  built records may have identical compiled parts and measured views.
- `qed.module-view-check/v1` names the exact view digest, module-check or named
  counted-kernel role, actual checker binary SHA-256, replay mode,
  qualification and measured coverage digests, and the effective per-view
  arguments in order. Arguments are either exact literals or paths relative
  to a pinned manifest. No implicit substitution, sorting, flag interpretation
  or batch normalization occurs here. The recorder must validate the mapping
  from the actual argv; arbitrary string replacements, missing paths, and
  complex flags whose paths cannot be normalized under the qualified profile
  remain unsupported. The qualification and coverage digests only name
  records that still need independent verification. In particular, fresh,
  shared, per-module, exported and private views are not assumed equivalent.
  A mode or coverage change changes the identity.
- `qed.module-view-check-locator/v1` names a check identity, the package
  manifest, the package-run attestation digest and its step index, the exact
  log entry sequence and digest, and the sequence and canonical digest of the
  signed head (including key identity and signature). It checks the entry's
  checksum and signature encoding shape, not the signature's validity or
  membership of the entry under that head. The actual attestation, entry,
  signed head and chain evidence must be retained. The locator is a reference,
  not a receipt. No function turns it into a verified check or reusable pass.

The shape validator bounds target parts, ordered import records (at most
16,384, with a conservative 16 MiB metadata bound), and the effective
argument list (512 items and 64 KiB of values). These are initial held
descriptor limits, not a measured production capacity claim. Canonical
digest identity covers every listed field. Equality is necessary for carrying
a check to another record. It grants no source entitlement, access or
redistribution right, and it never licenses skipping a build, export, axiom
analysis or required replay of new source.

## Existing evidence and the next gate

The current attestation schema is `qed.attestation/v3`.
`crates/qed-core/src/attestation.rs` has project, pair and source subjects,
tool and image identities, claim, run and export/declaration evidence.
It has no package manifest subject or per-module-view result binding.
`crates/qed-core/src/run.rs::StepRecord` names a step, command, image,
sandbox, exits, verdict, count status, log and an output map.
`crates/qed-verify/src/pipeline.rs::environment_record` hashes tools
including the configured module checker and kernels; `prepare_kernels`
records a kernel binary SHA-256, input mode, other profile attributes and,
for module kernels, shared/per-module replay. `check_modules_at` still records
an empty output map and passes module names to the checker. The recorder
replaces run paths in the displayed command and can wrap or retry grouped
commands. These fields do not independently capture actual per-view target
and import parts, full ordered resolved import state, binary provenance
bound to the Job's image, the effective normalized argv and exact covered
views. The existing v1 reusable module records do not establish those
facts either.

Keep carry-over disabled. A future trusted package-run recorder and its
acceptance path must, in order:

1. Produce the exact part, import-order, mode and resolved view report from
   the measured checker/toolchain in the sealed build and admitted dependency
   view (ADR 0028). A report rebuilt from source headers or from a Lake
   configuration is insufficient. Verify the exact artifact bytes against
   the manifests and the independent expected view.
2. Bind the actual verifier image and selected tool table at the trusted
   Job reservation, record full actual argv and requested and checked views,
   and verify the effective per-view argument mapping and measured mode
   coverage. A failed, incomplete or unsupported batch grants no check for
   an unmeasured view. Qualify shared/batch equivalence before sharing
   a check identity across modes or groupings. Keep fallback outcomes separate.
3. Seal the package manifest, exact per-view check identities and outcomes
   in the actual QED package-run attestation. Bind each locator to that
   attestation's immutable checked step, require its counted successful
   result, and verify its entry under a signed QED head using independently
   trusted published keys and authoritative log evidence. A local canonical
   attestation digest, a head-shaped signature or a claimed reference does
   not establish this membership or checker outcome.
4. Only then compare the measured check identity to the current required
   identity and apply current authorization, admission/revocation and
   scope policy (ADRs 0030/0031). Refuse any missing or mismatching binding.
   Never substitute an advisory verdict, aggregate package success or v1
   module-key evidence for a required view check.

The ordinary non-Mathlib A/B/C research provides a bounded fixture to
qualify those reports later. Its local and hosted research results are not
registry admission evidence. The descriptors intentionally expose no
public check-result constructor or reusable verdict decision while this
gate is missing.
