# Frozen Lean release inventory

`qed_verify::registry_toolchain::capture` measures a frozen installed release
before a package build is eligible to name its toolchain. It receives the
release tag, platform and archive SHA-256 from the independently qualified
release adapter. That adapter must establish the actual download provenance,
archive identity and exact extraction into the immutable image. This reader
cannot establish those claims from a tag or digest supplied by a caller.

The reader hashes `bin/lean`, `bin/lake` and every compiled import part under
`lib/lean`. One canonical path component names one Lean module component. It
refuses dotted path aliases, unassigned files, links, nonregular files, missing
base parts and incomplete split modules. The stock `.ilean` editor metadata
must correspond to a module; root native libraries with the observed Unix
suffixes are permitted regular entries, but neither is an import part. The
archive and image provenance must separately bind those files and the other
runtime tools and libraries. This inventory is not a whole-release content
manifest or a proof verdict.

The initial reader bounds the scan to 32,768 modules, 262,144 visited entries,
512-byte module names, directory depth 64, 1 GiB per part, 128 MiB per tool
executable and 16 GiB of aggregate hashed bytes. Each hashed file is checked
before opening and after hashing against its path and opened descriptor. The
caller freezes the complete root and all writers before capture. These
per-file checks do not turn a mutable tree into a consistent snapshot.

Capture belongs on a blocking task once per pinned release/image generation.
Retain its canonical `ToolchainManifest` bytes and digest in the trusted
release record. Reuse that identity for all builds in the same independently
qualified immutable image. Do not scan or hash the installed toolchain for
every proof. Any new image, release or platform requires its own qualification.
No current worker or API calls this adapter.

## Native measurement

The optional macOS integration test reads the retained exact Lean 4.33.1
Darwin arm64 archive and separately measures its installed import roster. It
runs no Lean code and performs no network requests. The existing Linux local
executor uses `pipe2`, which does not compile on this native macOS host. The
measurement uses an isolated source copy with `pipe` substituted only in that
unused executor function. The capture and tests are otherwise unchanged. This
compatibility change is not part of the repository or a qualified sandbox.

```sh
QED_NATIVE_LEAN=/absolute/path/to/lean-4.33.1-darwin_aarch64 \
QED_NATIVE_LEAN_ARCHIVE=/absolute/path/to/lean-4.33.1-darwin_aarch64.tar.zst \
  cargo test -p qed-verify --test registry_toolchain -- --nocapture
```

The test checks the retained archive's 556,491,708 bytes and SHA-256
`88c45aad985b5d2a8d925fe10bd1296bd35f66f408480ab182d3facccd065a9d`.
It validates a canonical descriptor with 2,485 modules and 12,417 import
parts: 2,483 complete split modules and two ordinary modules (LeanChecker
and Leanc). Linux image capture, immutable release provisioning and
independent module/kernel coverage remain separate qualification gates.

The native run on 8 Dec 2026 hashed 2,103,813,504 installed bytes and
produced 1,314,047 canonical descriptor bytes. The descriptor SHA-256 is
`8a55754f8d5db29f07a0f2ecc5b468b7f601ef5a3e3ae424fa99837c218e3a9a`.
An independent Python `hashlib` and canonical ASCII JSON measurement
produced the same descriptor, Lean and Lake digests. The unoptimized Rust
test measured 60.978 seconds for the retained archive and 189.993 seconds
for the installed inventory during concurrent local builds. The independent
optimized hashing measurement took 18.617 seconds. These are local diagnostic
measurements, not timings of package or proof verification in production.
