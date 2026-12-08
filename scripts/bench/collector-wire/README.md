# Collector wire qualification

This disposable hosted experiment measures the exact collector library from QED commit
`b199db1` with a disk-backed `Http` mock. The build uses a fresh detached checkout of that
commit, the unchanged lockfile, and the same digest-pinned Rust Bookworm compiler image as
the signed verifier. It adds only a benchmark adapter. The artifact records all those hashes
and the compiler/Reqwest feature list.

The test adapter calls `qed_verify::collect::run` with an actual integrity-checked Out or In
plan and uses the original archive, wire codec, chunking, index, size bounds and parser.
The mock distinguishes GET and PUT objects, streams reads into the supplied scratch file
and models the production PUT's one additional chunk Vec clone. It is not Reqwest or
object storage. In b199 the signed CLI uses Reqwest's rustls webpki public roots, not native
roots or a local CA parameter. No TLS setting is changed or bypassed. No credentials or
network enter the measured step. This is not a qualification of the signed CLI's HTTPS
transport, retry buffers, network latency or memory.

The fixture is prepared once from the exact signature-verified b769 verifier and ab24
repacked library. It builds the ordinary broad pair from the pair profile and produces
both real exports and their descriptions with the signed tools. The fixture contains
only those modules and export files. Its exact file set, bytes, executable flags and
SHA-256 values are recorded.

Each case packs and unpacks the same files with raw or gzip level 1, using 64 MiB chunks
(the production chunk size). It checks each actual chunk length, index format, raw and wire
SHA-256 and lengths, the decoded archive, and all extracted files and directories. Raw
digest equality is required across codecs and caps. One additional gzip case uses smaller
chunks and must produce multiple chunks. The per-fixture packed ceiling is just 64 KiB
over the sum of the actual file bytes, covering archive framing. This exercises a near
custom bound, not the production 4 GiB ceiling. No padded multi-gigabyte fixture is made.

The measured commands run in the exact signed verifier image using pinned runsc, uid and
gid 65534, read-only root and fixtures, dropped capabilities, no network, 512 MiB enforced
memory with no swap, and checked finite host and guest FD limits. Scratch and mock objects
are on disk bind mounts; they are not tmpfs. The two tested CPU **caps** are 0.25 and 2.
Production requests 250m CPU for the collector; it does not enforce a 250m CPU cap.
The results therefore describe these two explicit constraints, not actual scheduler shares.

Every attempted Out and In retains the process timing, cgroup sample and exact-peak flag,
exit or failure, OOM evidence, plan, index and hash evidence. A failed Out cannot supply
a verified archive for In; the latter is marked unattempted. The small report is retained
on failure, and large fixture and temporary object bytes are discarded. Host archive
joining and hash checks are outside the timed collector. No real bucket transfers,
Kubernetes scheduling, image pulling or contention are measured. The artifact is evidence
of the original library's wire code on one fixture under these constraints, not proof that
the signed collector fits its production cap under HTTPS or at all supported sizes. No
default, production config or verification verdict changes.
