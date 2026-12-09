# Lake as a registry transport

Research, 8 December 2026. Tracks #231 and #181. The experiment qualifies a transport mechanism
only. Nothing here authorizes an artifact, admission or deployment.

## Lean's direction

[Lean #12634](https://github.com/leanprover/lean4/pull/12634), merged 3 March 2026, released
in [4.30](https://lean-lang.org/doc/reference/latest/releases/v4.30.0/), enables lazy remote
artifact downloads during `lake build`. A custom cache service can be configured in
`LAKE_CONFIG` with artifact and revision endpoints. See
[Lake's manual](https://lean-lang.org/doc/reference/latest/Build-Tools-and-Distribution/Lake/).

[Lean #16302](https://github.com/leanprover/lean4/pull/16302) and
[#16351](https://github.com/leanprover/lean4/pull/16351), merged in November 2026, add
package-defined services and `downloadCacheService`. The
[4.37.0-rc2 release notes](https://lean-lang.org/doc/reference/latest/releases/v4.37.0/)
describe automatic retrieval of the mappings, without a separate cache-get step. This
is newer than QED's 4.36.0 toolchain. We reproduced the feature with the native
4.37.0-rc2 release in five clean-cache rounds: a plain `lake build` requested both
revision maps and only the two required archives, then compiled the client theorem.
The median maps-inclusive local build was 0.344 s, compared with 0.452 s for the source
build. Both restored OLeans were byte-identical, and the next theorem required no network.
The fixture and measured rounds are in the harness. Package-controlled service selection is useful for
willing authors; QED also needs a client route that does not change upstream source or
require the author to configure a service.

The Lean FRO's [Year 2 roadmap](https://lean-lang.org/fro/roadmap/y2/) includes registry and
cloud cache infrastructure. The [Year 4 roadmap](https://lean-lang.org/fro/roadmap/y4-1/)
describes independent kernel checks with Lake. A dependency registry and independent
verification are complementary. No protocol that substitutes a remote yes/no response
for a local Lean declaration was found in these documents.

An import requires a local Lean environment. A theorem from a checked module can be used
without proving it again. Its type, relevant definitions and import closure still have to
be available. The module system can separate public statements from private proof bodies;
the required import-mode evidence is discussed in
[module view identity](module-view-check-identity.md).

## What the experiment establishes

The [reproducible harness](../../scripts/bench/lake-registry/README.md) demonstrates stock
4.36.0 Lake, a custom service, two arbitrary dependencies linked transitively, lazy
download of the exact needed module archives, byte-identical restored OLeans, and a new
theorem built against the restored dependencies. No compiler modification or large
dependency image was required. Source files and the pinned dependency configuration
were present on the client. A Lake artifact cache is not itself a source registry.

For the same protocol on a real public package, the native Batteries checkout
at revision `b4b25a3886a16daacaf6615c2eea7170a6e8f458` (already a configured QED
ingest source) built 187 modules. After a complete source build, a second
`lake build Batteries -o batteries.jsonl` with the artifact cache enabled mapped
all 187 targets in 4.858 s. The revision map contained 187 module rows, 8,428 bytes.
Their module archives totalled 9,728,138 bytes. A separate client with clean build
directories and cache imported `Batteries.Data.AssocList.Basic`. Mapping retrieval
took 0.067 s. The subsequent local build took 4.421 s and fetched only the
52,344-byte archive for that module. Lake built only the client's theorem.
The restored `.olean`, `.olean.private`, `.olean.server`, `.ilean`, `.ir` and
`.ir.sig` bytes matched their producer counterparts by SHA-256. This was one native
trial, without production replay or attestation.

Reproduction for this larger package uses a clean pinned source copy, a separate
`LAKE_CACHE_DIR`, `LAKE_ARTIFACT_CACHE=true`, and the stock commands:

```sh
lake build Batteries -o batteries.jsonl
# In a distinct client workspace with the same source revision as a dependency,
# configure read-only service endpoints and set QED_BUILD_SCOPE to the exact build scope:
lake cache get --service=qed --scope="$QED_BUILD_SCOPE" --package=batteries \
  --rev=b4b25a3886a16daacaf6615c2eea7170a6e8f458 --mappings-only
lake build
```

The loopback service served the bytes of the producer's mapping at
`/r/<scope>/<rev>.jsonl` and each mapped `.ltar` file at
`/a/<scope>/<lake-content-hash>.art`. In the probe these were ordinary build-cache
objects, not records of proof verification. The production service must qualify
every selected artifact under QED policy before delivering it as checked.

## Proposed integration sequence

1. Produce Lake's input-to-output map in the isolated source build. Bind its bytes,
   compiler digest, source and dependency graph, toolchain, target/ABI, flags,
   archive SHA-256s and member identities to the existing immutable package
   manifest. A package name or source tag alone is insufficient. Lake 4.36.0's
   content identifiers are 64-bit indexes, not cryptographic identities.
2. Make the map eligible only after the existing checker profile and required
   import-mode evidence approve the relevant module parts. Keep transport-only
   material separate from checked evidence. In particular a `.ltar` contains
   traces, metadata, and generated compilation files; independently checked
   proof declarations do not imply that all these files were checked.
   Do not offer a checked archive before the exact manifest, proof and log
   inclusion are ready. Reject ambiguous cache-hash mappings.
3. Adapt the immutable registry store to Lake's read protocol. Exact scoped
   revision maps and archive reads should be cheap, cacheable for public
   objects, and owner-scoped for private objects. Do not add an unauthenticated
   private artifact endpoint or a route where a user's cache upload creates
   verification evidence.
4. The agent's verified client resolves the pinned sources and exact signed
   manifest, downloads needed artifacts and checks digest and attestation
   evidence before staging them for Lean. Stock Lake can consume the transport,
   but its own cache identifier and a successful download do not validate QED
   evidence. Current QED module-key v1 records bind one compiled module blob;
   a general Lake bundle requires explicit per-part admission, not a rename
   of that blob. Worker staging uses the same registry content and exact
   identities and read-only local files. Sandboxed jobs do not need network
   access to the registry. Merge paths as measured in ADR 0032.
5. The theorem discovery API and MCP expose the module, package/source pin,
   verification profile, dependency closure and retrieval information.
   Existing exact proof receipts can answer questions about already checked
   statements immediately. New proof terms must actually be checked, using
   eligible dependency artifacts and the ordinary full checker fallback
   until incremental replay is qualified.

This implementation keeps the independence of arbitrary Lean packages. QED should reuse
Lake's protocol. QED's signed manifest and attestation, rather than an upstream cache
hit, determine what QED claims to have verified. Verification and artifact delivery remain
different operations.
