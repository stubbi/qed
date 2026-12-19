# Frozen run import hash binding

The ordinary `import_observation::bind` and `bind_with` readers still read
and SHA-256 hash every observed file. They share the same report, mode,
region, root, ordering, declaration and byte-bound validation with the held
`FrozenImportHashes` adapter. No existing verification caller uses the new
adapter.

A trusted registry producer can construct one cache only after it has
established the exact selected `ToolchainManifest`, the matching immutable
installed release in the actual pinned image, and a complete frozen run.
All producer writers must have stopped, including writers through any
hardlink alias. The constructor checks the selected manifest digest and
pinned 4.33.1 release, binds the canonical toolchain `lib/lean` directory and
fixed ordered run root roster, and records the roots' filesystem identities.
These checks do not establish the caller's independent image or release
qualification. In particular, an unqualified first-seen toolchain file must
never use a trusted hash by name.

Every bind retains the ordinary reader's exact report and per-view limits.
The selected toolchain region must exist as a canonical regular file at its
exact module-part path, with the reported length, and the identical part
slot must be present in the selected toolchain manifest. The digest comes
from the independently captured immutable inventory. An unknown part fails;
there is no fallback to another toolchain or guessed digest. No compiled
toolchain bytes are read in this path.

Non-toolchain files are hashed on first observation. After the first read,
only the same canonical path, root role and filesystem identity can return
the cached digest. That identity includes device, inode, size, link count,
mode and modification/change times. Each hit rechecks the path and metadata;
roots are checked before and after every bind. A failed bind consumes the
cache. The caller cannot reuse it in another run or root roster. These
checks detect ordinary changes, not a global snapshot or an authentication
of a mutable filesystem. The frozen-run and exact-image contracts remain
required.

The initial cache retains at most 32,768 distinct files, 16 MiB of path
metadata and 2 GiB of unique non-toolchain bytes hashed. These are additional
to the existing per-view region and 512 MiB byte bounds. The cache does not
reduce the bound by counting only misses. Read-work counters are diagnostic;
they do not establish check coverage, package admission or a verdict.

## Native measurement

On 8 Dec 2026, two actual stock Lean 4.33.1 observations for the benign
`Base.Core` and `Mid.Core` fixture shared the same ordered frozen toolchain,
Base dependency and Mid output roots. The native pinned observer ran offline
and produced both reports. Its exact complete toolchain manifest was measured
separately (see [frozen Lean release inventory](registry-toolchain-capture.md)).
The full canonical manifest digest was
`8a55754f8d5db29f07a0f2ecc5b468b7f601ef5a3e3ae424fa99837c218e3a9a`.
The new cache returned byte-for-byte equal typed bound observations to two
independent full-hash binds, including every loaded part, role and ordered
region. Baseline and cached paths ran against the same frozen files.

| Native binding work | Full hash | Frozen cache |
| --- | ---: | ---: |
| Two-view elapsed time | 21.229 s | 0.262 s |
| File bytes hashed | 777,603,088 | 10,816 |
| Distinct toolchain parts looked up | 0 | 3,155 |
| Cached file hits | 0 | 3,156 |

This is an 81.0x improvement in the native binding stage only, including
cache construction. A repeat of the same exact comparison took 21.200 s
and 0.281 s (75.4x), with identical output and read-work counters. It is not a measurement of total verification time,
production sandbox latency, or check coverage. The diagnostic run was an
unoptimized macOS test. The repository's unused Linux local-executor
`pipe2` call was replaced with `pipe` only in its isolated native build copy;
the binding code and observations were unchanged.

The optional test takes the retained two native observation JSON files
(`base.json` and `mid.json`, both using the same three roots) and exact
canonical toolchain manifest. It deliberately repeats the original full
hashing for comparison only:

```sh
QED_FROZEN_IMPORT_SAMPLE=/absolute/path/to/observations \
QED_FROZEN_TOOLCHAIN_MANIFEST=/absolute/path/to/toolchain-manifest.json \
  cargo test -p qed-verify --lib frozen_native_bind_matches_independent_full_hashing -- --ignored --nocapture
```

Production integration must use the exact qualified toolchain identity and
the actual frozen producer and strict terminal readback evidence. It must
still run all required independent observers and checkers. A fast binding of
identical bytes supplies no additional proof authority.
