# Generic immutable dependency policy experiment (held)

The counted dependency profile established that a fresh ordinary Lean module can be replayed against a sealed generic base much faster than replaying its import closure. It did not run the complete project/source verifier policy. This experiment is the next, deliberately held test. It calls the actual Rust `pipeline::run_project` and `pipeline::run_source` functions, not a reimplementation of export, kernel classification, axiom checking or attestation construction.

The workflow is disabled unless the repository operator sets `QED_GENERIC_POLICY_RESEARCH=1`. Do not enable it before independent review. It runs only on disposable GitHub-hosted pull request runners. There is no database, worker, registry client, storage credential, witness key, public log or production cluster access.

## Experiment

1. Verify the exact previously qualified verifier image's cosign certificate, repository, workflow, revision and digest. Install the pinned gVisor runtime using the existing qualification helper. Mirror the signed image's tool and reference files for the host-side Rust pipeline to hash and inspect. The step containers use the signed image's own read-only files. Record the host orchestrator's separate checked-out commit.
2. Generate an ordinary local git project with modules A and B, B importing A, and A importing Init. Use the production project pipeline with the exact signed core descriptor. The pipeline performs its source fetch (offline for this local fixture), build, module check, export, reference and axiom analysis, and every configured kernel. The two v4.33.1 counted kernels both use fresh replay. The five v4.36.0 advisory export kernels retain their original count status.
3. Capture the exact A/B single-part module inventory after the completed build and compare it before and after each subsequent sandbox command. Require a passing counted policy, local canonical attestation seal, completed advisory results, and the expected listed theorems with no additional axioms. Copy those exact module bytes with QED's existing `seal_file`, rehash them, and mark each file and its directory read-only. Record a canonical research coverage digest containing the base attestation, exact module bytes, source subject, image, reference and dependency edges.
4. Make two distinct ordinary C source revisions, each importing B. For each revision use the native source pipeline twice with identical source and immutable base, separate fresh work directories and builds. The full profile retains fresh replay with both counted kernels; the delta profile comes from the existing `Environment::library_profile()`. It changes the counted kernels to module replay and preserves all advisory kernels. Both run the usual module check, full export, analysis, all kernels and local seal. Reverse the order in the second repetition. Require matching subjects, export evidence, declaration and value hashes, axioms, kernel outcomes and compiled C bytes, and recheck the base before and after every step. Record the base coverage digest alongside each research attestation and matched C inventory.
5. Compare the complete wall time from entry to return of the pipeline, not just the counted kernel subcommands. Record all actual step times and results, including advisory rejections. A legitimate advisory rejection is recorded, not treated as a counted rejection. A missing, skipped or faulted configured kernel makes this research qualification incomplete.

The two matched repetitions are a feasibility result, not a population estimate. They are serial to avoid contention during the first comparison. The target of 10–15 seconds and the separate parallel throughput target have not been demonstrated by this draft.

## Independent step isolation

The example has a fixture-only `Executor` adapter. Each command creates a separate runsc container from the pinned digest, with offline networking, read-only image root, no capabilities, no new privileges, bounded CPU, memory, process count, file size, output and deadline. It passes the pipeline's exact arguments and environment, and permits only the named mounts from that run, the signed image's own directories, and the exact read-only fixture repository or sealed base. It refuses linked mount paths, conflicts and writes outside the run. Each sandbox is inspected before starting, its exit code is checked against the attach status, and its removal is awaited before the next step. Actual QED's measurement shim records process timing. These are hosted Docker/runsc measurements, not Kubernetes placement or cgroup peak/production latency measurements. The research adapter uses the non-root hosted runner UID/GID for private fixture mount ownership, rather than the worker's production pod UID. It must never receive user-provided source or credentials.

No shared untrusted process is allowed. Attestations come from the actual pipeline but are explicitly marked research fixture-only, are locally sealed, and are not signed or published by the worker's log. A pass of this harness does not admit a general library, publish a result, or qualify a runtime/API path.

## Unresolved qualification

The draft has been formatted and the hosted script syntax checked. It has not been compiled or run under gVisor yet. The local machine had insufficient disk for a Rust build and no privileged local runtime was used. The first held hosted execution must compile the example, run its unit tests and clippy, and demonstrate the following:

- Lake's ordinary B build resolves A, and the standalone C build sees the exact immutable library via the environment's Lean path.
- The actual source pipeline's single-part module policy accepts the ordinary C output. If Lake emits unsupported extra parts, report the failure. Do not drop parts to make the experiment succeed.
- All configured advisory kernels produce completed outcomes under the signed descriptor. Keep all their actual outcomes in evidence; never skip them to meet the timing target.
- Independent step mounts, process exits, cleanup and attestation seals are confirmed. No failing or incomplete measurement receives a completion marker.
- Full and delta export, axiom/declaration evidence and fresh C module bytes match against the same exact qualified A/B base.

Unit tests cover mount scope and conflicts, refusal of symlinks and unlisted reads, exact module identity and split part rejection, and distinct source repetitions. They are intentionally not a substitute for the held hosted experiment.

## Scope after a successful experiment

General dependency admission still needs the canonical package/artifact identities, immutable provider, access policy, trusted admission evidence, exact closure resolution, durable read-only cache and revocation policy. The exercise has no Mathlib dependency and supplies no shortcut around those requirements. Use actual measurements to decide whether the remaining work is import, advisory export processing, build, analysis, container startup, staging or scheduling. Do not change the production profile based on this experiment alone.
