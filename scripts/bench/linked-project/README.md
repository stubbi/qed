# Linked project qualification under gVisor

The separate pull request workflow runs the linked-project check described in ADR 0033. It
uses the signed repacked library from run 47990341868 (original OCI build revision
`fcec8c6`) and the signed production verifier at `55f022f`. The exact digests are in
`qualify.py`. Both signatures must name the main workflow and their full signing commits.
This does not change the library publication or production deployment.

The check uses the same pinned gVisor runtime and finite host and guest file-descriptor limits
as the pair step profile. It runs as uid and gid 65534, has no network, has a read-only root
and library, and has 2 CPU, 10 GiB RAM and no swap. The only writable directories are temporary
storage and a new evidence directory. The source workspace and all nine pinned dependencies
must retain their revisions. The toolchain, manifest and lakefile must match the reviewed source
hashes. The source workspace must pass `lake --no-cache --no-build build`.

A new scratch project links each package from the read-only workspace, resolves dependencies
with no cache, builds the ordinary `QedLinkedSmoke` theorem about rings, and repeats the build with
`--no-build`. The compiled module must exist and its SHA-256 must remain the same. The original
manifest, toolchain file and package links must remain unchanged. The host hashes the entire
extracted workspace before and after the trial, including file contents, names, links, modes
and times.

The raw evidence records the image pins, runtime version, aggregate process wall time and
RSS, enforcing cgroup peak and CPU accounting, exact guest FD limits, and the four nested
commands' process times and RSS. The host hashes are performed outside the measured container.
The aggregate time includes script setup and the four commands. Per-command RSS is not a
per-command cgroup memory peak. A missing or failed command, incomplete final peak, OOM,
modified workspace or changed compiled module fails the check. The artifact remains available
on failure.

This is a hosted Docker runsc qualification. The library is extracted from the signed OCI image
and mounted read-only at its usual absolute path. Docker does not provide the production
containerd image-volume mount, gVisor's Kubernetes accounting, PVC or queue. It cannot qualify
those differences. A linked-project canary using the actual production image-volume runtime
is still required. No verification verdict is issued by this harness.
