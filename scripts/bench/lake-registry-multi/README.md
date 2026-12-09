# Stock Lake with multiple dependencies

This native transport experiment uses pinned Lean 4.33.1 and no external packages. It creates
four local projects: Client requires Mid and Alt, and Mid requires Base. Each dependency has
one used module and one unused module. All source and cache state is disposable; the local
server serves only the exact fixed revision maps and archive bytes built by the producer.

Run with the unmodified pinned binary:

```sh
python3 scripts/bench/lake-registry-multi/measure.py --lake /path/to/lean-4.33.1/bin/lake --rounds 3
```

Each round compares a fresh cold build with a fresh stock cache client. The client resolves
three exact revision maps; Lake lazily restores three archives, builds only Client, and
never fetches the unused module archives. The experiment compares the SHA-256 of each used
`.olean`, `.ilean` and generated `.c` against the producer's. A changed theorem rebuilds
only Client and makes no further cache request. The process starts with a fresh HOME and
cache, does not inherit user credentials, and uses loopback HTTP only.

Observed 9 December 2026, local Apple Silicon, three rounds. Median cold build 0.753 s,
three revision maps 0.134 s, lazy build 0.345 s and warm edit 0.344 s. Each cold-cache
client fetched 309 map bytes and 3,554 archive bytes (three of six available archives).
All nine restored artifact parts matched the producer bytes in every round.

These are stock transport measurements for local path dependencies. They do not establish
QED's authorization, Git lock resolution, kernel replay, signed admission or service
latency. The worker's multiple exact Git-pin resolver has separate tests, and its actual
signed multi-package production qualification remains a release gate.
