# Remote module reuse with stock Lake

A local transport experiment for #231, under #181. No QED service, credentials, verdict, or
production change. The producer and two consumers use the same Lean toolchain and source
revisions. The synthetic packages have no Mathlib dependency.

## Reproduce

Run with the native Lean 4.36.0 release and Python 3:

```sh
python3 scripts/bench/lake-registry/measure.py --lake /path/to/lean/bin/lake --rounds 5
```

For the upcoming automatic service mode, use the exact native 4.37.0-rc2 release:

```sh
python3 scripts/bench/lake-registry/measure.py --lake /path/to/rc2/bin/lake --automatic --rounds 5
```

The harness pins the native compiler commit, discards inherited configuration and credentials,
and makes dedicated Lake config, cache and source workspaces. It builds
two dependency packages, each with two modules. `Mid.Core` imports `Base.Core`; their unused
modules form a separate import chain. The service binds only to loopback and serves a fixed
in-memory set of exact maps and archives. SHA-256 of each served object is checked against the
producer's recorded bytes. This is a test service, not a trusted QED cache.

For each round it compares a clean source build to a clean client with maps restored by
`lake cache get --mappings-only`. Every lazy build must fetch exactly one archive per dependency,
build only the client's theorem, and restore both compiled OLean files byte for byte. Editing
the theorem must build only the client and cause no additional request. In automatic mode,
the fixtures declare their service before the source revisions are created. The system
config supplies one package-scoped service per dependency, and the client invokes only
`lake build`; the two mapping downloads are included in the lazy build time. The script prints
each trial and medians. It alternates the order of cold and lazy builds. Source checkout and
initial producer build are outside the measured intervals. The temporary files and server
are removed when the script exits.

## Native measurement, 8 December 2026

Apple M3, macOS 15.6.1, Lean 4.36.0 (commit `611c117`), Lake 5.0.0.

Five clean-cache rounds, seconds:

| Round | Source build | Lazy maps | Lazy build | New theorem on warm cache |
| --- | ---: | ---: | ---: | ---: |
| 1 | 0.556 | 0.088 | 0.242 | 0.238 |
| 2 | 0.550 | 0.073 | 0.353 | 0.236 |
| 3 | 0.554 | 0.077 | 0.237 | 0.237 |
| 4 | 0.659 | 0.068 | 0.231 | 0.232 |
| 5 | 0.656 | 0.071 | 0.344 | 0.236 |
| Median | 0.556 | 0.073 | 0.242 | 0.236 |

The median maps-inclusive build was 0.330 s. Two prior five-round runs returned
similar byte counts and timing ranges; the final harness run above is the reference.

Every lazy round fetched 206 mapping bytes and 2,329 archive bytes (two of four archives
available, 4,551 bytes total). Every warm edit fetched zero bytes. All assertions passed.
The five trials are too small to estimate a service p95. These are local Lake build times,
not QED verification latency, and include neither independent replay nor an attestation.

## Native 4.37.0-rc2 automatic retrieval

Exact commit `97c12b4b3a30da846df0acb6ea9bedffa21428ea`, on the same host. Each new
client ran only `lake build` after source checkout. Lake automatically requested the exact
platform and toolchain scoped revision mappings, then just the two needed module archives.
The two unused modules were not fetched. Both restored OLeans matched the producer's
SHA-256 hashes. No warm edit requested anything over HTTP.

| Round | Source build | Automatic lazy build (maps included) | New theorem on warm cache |
| --- | ---: | ---: | ---: |
| 1 | 0.448 | 0.357 | 0.239 |
| 2 | 0.452 | 0.350 | 0.245 |
| 3 | 0.449 | 0.238 | 0.234 |
| 4 | 0.547 | 0.241 | 0.238 |
| 5 | 0.551 | 0.344 | 0.241 |
| Median | 0.452 | 0.344 | 0.239 |

Every lazy build fetched 206 mapping bytes and 2,312 archive bytes out of 4,519 available.
These are local build measurements; the release candidate is not a QED production profile.

See [the design and further measurements](../../../docs/research/lake-registry-cache.md).
