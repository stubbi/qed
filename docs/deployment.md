# Deployment

QED builds and signs its web, worker, and verifier images in GitHub Actions.
The deployment repository pins each image by digest.

## How a change reaches production

1. Open a pull request into `main`. CI runs all Rust and pipeline checks. It builds
   and smoke-tests changed images, with proven baseline reuse as described below.
   Drafts already run CI on each new commit.
2. Once review and checks are complete, mark the pull request ready and add the
   `ship` label. The label starts the Ship label workflow, whose end starts the merge
   train on `main`; so does the end of CI on a new head. The merge train reads checks
   from the current pull request head. It has no `pull_request_target` trigger: GitHub
   blocks that event in public repositories unless an Actions event policy allows it.
   GitHub runs no `pull_request` workflow while a pull request conflicts with `main`, so
   a `ship` label on a conflicting pull request starts nothing until `main` moves or the
   six-hourly run comes; then the train labels it `conflict`. Merge `main` into the branch
   first. `scripts/ship.sh` refuses to label a pull request that conflicts.
3. Images publishes the merge commit once CI has passed on its exact tree. Pull request
   CI tests GitHub's merge of the head onto `main`; its last job, `tested <tree>`, names
   that tree once every other job passed. When `main` did not move between that run and
   the merge, the merge commit has the same tree, and Images starts at the merge
   ([ADR 0016](decisions/0016-publish-a-tested-tree.md)). Otherwise Images waits for CI
   on the exact `main` commit. Either way it checks the dispatch installation's
   permission. It names the release once, chooses its images, and builds, tests and
   signs each image in a job of its own, in parallel. Each image has its own queue,
   `images-publish-<image>`. A web-only release still builds only web. Images runs
   for the same commit also share a queue through the release record. If the push
   and CI completion both start Images, the second checks that record before building.
4. The hand-off waits for all selected images, then sends one exact release set to the
   deployment repository. Missing or mismatched images stop the set. The QED receiver
   checks each signature, tag and digest, checks retained images against the release,
   then opens one pin pull request. Schema and verifier changes therefore cannot split
   into separately published deployment revisions. The receiver confirms success only
   when that exact set is merged. QED records a complete image-bearing release only
   after that confirmation. The release summary links the receiver run.
5. CI checks the proposed pins, and the deployment repository publishes the merged
   pin set through Flux. The production check compares live versions with the completed
   release. A merged pin set is not evidence of live readiness.

Wait for any Images run on the commit to finish before requesting a manual rebuild.
GitHub keeps only one pending run in the group. A newer trigger can replace a pending
request. A manual rebuild that starts still requests publication even after success.

If a receiving run fails after images were published, retry the complete signed set at
the same tag. Do not create a partial pin pull request. Retry the failed hand-off job
with `gh run rerun --job <job-id>`. Successful builds remain in the run. The receiver
checks exact already-pinned sets idempotently and refuses stale or conflicting releases.

## Routine web changes

`scripts/web-change.py` recognizes a complete diff confined to `web/` and
`crates/qed-web/`, optionally with documentation. Crate manifests always take the
full path because their dependency features can affect other workspace binaries.
CI reuses worker and verifier
checks only when the exact ancestor base has a successful main CI run with all five
required jobs. Unknown inputs, shared crates, missing history or incomplete CI
evidence require all image checks. The job names and full Rust checks stay the same.
New cross-component compile-time inputs must update this boundary and its tests.

Publication compares against the last successful hand-off, rather than the last
attempt. A routine web change publishes only web. Shared changes retain the existing
per-image input rules. A manual dispatch requests the normal rebuild path.

Cargo compilation is cached by runner, toolchain, lock file and manifests. Pull
requests restore; only successful main pushes save. Web and worker Dockerfiles use
cargo-chef 0.1.78 to keep dependency compilation separate from application sources.
Each image imports its own GitHub Actions BuildKit v2 scope. Only main CI exports,
after smoke tests. Images imports those layers and still builds and signs the exact
main commit. The verifier cache is omitted because its toolchains are too large.
Missing credentials or an evicted cache cause a cold build. Cache exports have a
two-minute timeout and cannot fail a validated CI run. See
[ADR 0012](decisions/0012-fast-web-deployment.md) for the trust boundary.
All images use a fixed filesystem epoch so that a new commit does not invalidate
Docker's `WORKDIR` cache or change the digests of otherwise identical runtime layers.
The verifier keeps each Lean toolchain in its own runtime layer. The commit and tag remain in the
embedded version and image labels. Superseded CI runs are cancelled, including on
main. Publication and deployment jobs remain uncancelled.

The first release of a build-policy change takes the full path and warms caches.
Measure a later web change from PR push, main merge, signed image and receiving pin
to `/api/v1/version` on qed.so. Report those intervals separately. Five minutes is a
target until an observed release meets it.

## Third-party images

CI and Images pull no image anonymously. Docker Hub, ECR Public and gcr.io refuse anonymous
pulls past a limit. On 19 December 2026 ECR Public's "Data limit exceeded" stopped main's CI
before any test ran. Each third-party image a job pulls has a byte-for-byte copy in
`ghcr.io/stubbi/qed-mirror` with the digest of its upstream index: the Postgres service of CI,
BuildKit, the Dockerfile frontend and the base images. `scripts/ci/mirrored-images.txt` lists
them. The jobs log in to ghcr.io with their own token before they pull.

To move a pin, change its line in the list and every reference in the same pull request. The
Mirror images workflow copies the new digest on that pull request and checks it, and copies again
on main. The pull request's CI may start before the copy exists and fail in set-up; rerun its
failed jobs once the mirror run passed. `scripts/tests/test_mirror_images.py` fails when a job
names a third-party registry, or a copy without its digest.

## When CI on main fails before its tests run

A job can fail in GitHub's set-up, before any step of its own: a runner, an action or a service
container image could not be had. The Images gate tells this from a failed test by the job's
steps (`setup_failures` in `scripts/check-merged-pr.sh`). After a first attempt that failed this
way, the job `rerun-ci` reruns the failed jobs once and waits for them
(`scripts/rerun-ci.sh`). When they passed and the commit is still the tip of main, it starts
Images on main. It starts Images itself because a rerun made with the workflow's token may start
no `workflow_run`. After a later attempt the gate fails and names the command,
`gh run rerun <run> --failed -R stubbi/qed`. Either way a commit is published only after CI
passed on it.

## Migrations

Only `qed-worker migrate` changes the schema. The deployment repository runs it as a Job with the
database owner's credential on each release. The site, the worker and the signer connect with
logins of their own that may not migrate ([ADR 0016](decisions/0016-database-roles.md)). Each
waits up to 90 seconds at start for every migration its binary embeds, then stops with an error
that names the missing versions. The worker and the signer use the Recreate strategy, so their
new pods wait for the Job. The site's rolling update keeps its old pods serving until the new
ones are ready. Migrations are additive, so old pods keep working on the new schema.

The first release with access roles goes out in this order: the roles and logins in
CloudNativePG, then the migration Job while the Deployments still use the owner, then the release,
whose first Job run applies the grants, and only then each Deployment's own login.

## Rolling back

Revert the application change through a pull request for a new release. To restore a
previous pin independently, revert its pin pull request in the deployment repository.
Check that the older image can use the current database schema before rolling back. An image
older than the access roles (ADR 0016) migrates at start and cannot start with a component's own
login; switch the Deployments back to the owner first.

## What is verified where

| Check | Where it runs |
| --- | --- |
| Rust format, lint, tests, and dependency policy | CI, on pull requests and pushes to `main` |
| Workflow and release rules | CI, on pull requests and pushes to `main` |
| Container startup, version, and verifier smoke checks | CI and Images |
| Image signatures and immutable digest pins | Images and deployment CI |
| Live version, availability, queue progress, active worker revision and the signed log head | Production check |

### Checking the live log

The production check takes the signed head in `GET /api/v1/status`, reconstructs the signed
message and verifies it with OpenSSL against [the pinned key](../scripts/production-log-key.pub).
It fetches the public entry at that exact sequence and hashes its fields again. It rejects a
sequence below 4420, the checkpoint witnessed when this check was added. A valid signature
alone cannot detect a stalled signer or a replay of a later checkpoint. Keep the signing
and anchoring alerts enabled and check the full chain for any particular run.

The key file holds the base64 encoding of the 32 public bytes. Its SHA-256 is
`4a2395b2f07a75614bf4eda560ff9e15d7dd77cc00e2f5cbb796b093dd75df68`.
The same key appears in [Rekor 4333678423](https://rekor.sigstore.dev/api/v1/log/entries?logIndex=4333678423)
and [Rekor 4500476602](https://rekor.sigstore.dev/api/v1/log/entries?logIndex=4500476602).
For a planned rotation, verify the replacement key with the operator outside the service,
record its public witness and update the pin and test vector in a reviewed change.
An unexpected key change needs investigation before changing the pin.

## The image contract

The web and worker run without a shell. The verifier contains the tooling its steps
need, as described in [ADR 0007](decisions/0007-verify-image-runtime.md).
See [Images](../deploy/README.md) for the build commands.

### `GET /api/v1/version`

The response identifies the running commit and image references. Compare those with
the deployed pins when checking a rollout. When runnable verification work is ready or running,
the production check requires a worker ID for the advertised worker image revision to
have claimed work within the release grace. It waits through that grace for a rollout and
does not require claims while verification is idle. If only running jobs remain and every
claim predates the window, the result is inconclusive. Claim times include maintenance jobs.
They indicate worker activity and cannot establish which build verified a particular proof.

## CLI releases

The public [CLI download section](https://qedsquare.com/connect#cli) links to an independently selected,
published CLI version. The archives install without a Git checkout, Rust or Lean. They
contain a native executable and licence notices for Linux (x86-64 and ARM64, glibc
2.35 or later), macOS (Intel and Apple silicon) and Windows (x86-64).

On a pull request, the CLI archives workflow builds each archive, extracts it into
a temporary directory and runs the packaged executable with an empty PATH. It
checks the version and round-trips the exact bytes and toolchain of a standalone
Lean proof. For a release, dispatch **CLI release** on `main` with the Cargo
version after the merged commit's CI succeeds. The existing main gate checks the
exact revision again before publication.

Before the first dispatch, the repository owner needs to configure:

1. **Settings → General → Releases**. Enable release immutability.
2. **Settings → Actions → General → Actions permissions**. Add
   `actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9` and
   `actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333` to the
   allowlist. The release workflow uses these pins to transfer the platform
   archives from read-only build jobs to the signing job.
3. **Settings → Secrets and variables → Actions → Variables**. Set the repository
   variable `QED_CLI_IMMUTABLE_RELEASES` to `enabled` after enabling the setting.
   The workflow requires this owner confirmation and reads the published release's
   immutable status with its existing token. Remove the variable if the setting changes.

The workflow publishes `cli-v<version>` with the five archives, `release.json`
with the workspace version and full source commit, `SHA256SUMS` covering all six
files and a Sigstore bundle for the checksum manifest. It verifies the signature
before creating the tag at the approved commit and publishing the completed draft.
It checks the published release's immutable state and the tag's source commit.
Download verification uses the workflow's identity on `main` and GitHub Actions'
OIDC issuer. Use a new version for each release. If an attempt leaves a draft or
tag, inspect the source commit and publication state before clearing the draft and
unpublished tag for a retry.

After the workflow passes, check anonymous downloads and signature verification.
Run `scripts/smoke-native-release.sh` against qed.so with `QED_BIN` pointing to
the verified binary. Then update `PUBLISHED_CLI_VERSION` in
`crates/qed-web/src/pages/docs.rs` to direct `/connect#cli` to that release. The page
keeps serving the previous release across Cargo version changes. While the pin
is empty, the page directs researchers to the workspace. The downloadable
archive signature proves its origin and integrity and is separate from OS
publisher signing.

The development fixture shows the full download and install page before assets
exist. The browser check visits `/connect` at 390 and 1280 pixels in light and dark
mode. Run it on the held deployment again with the real release pin before
announcing availability.

## The verify image

The verifier contains the supported Lean toolchains, kernels, and reference tables.
QED publishes it after changes to its build inputs. Environment images and their
dependencies are described in [ADR 0008](decisions/0008-environment-images.md).

### Image size

The verify image is 15,490,581,482 bytes uncompressed with Lean v4.33.1, v4.35.0, v4.36.0 and
v4.37.1, up from 7,872,198,823 bytes before v4.35.0 and v4.37.1 were added (CI runs 50343019805 and
50510483947). Each toolchain adds about 3.7 GB; QED's lean4lean for v4.35.0 adds about 0.2 GB more. Every toolchain is a layer of its own, so a node
that has the image pulls only the layers of a new toolchain. Before an image with a new toolchain
is deployed, check the free disk of the QED Lean nodes and the time a first pull takes in
stubbi/cloud.

### Verifier inputs

`VERIFY_PATHS`, in both `images.yaml` and `ci.yaml`, lists what the verify image is
built from. Images publishes the verify image only when one of them changed since the
last successful release. CI builds and smoke tests it only when one of them changed
since a main ancestor whose CI passed every job. Otherwise the image is the one that
ancestor tested.

The site's database code is not an input. `qed-core` keeps it in the modules `db`
and `read`, behind its default feature `db`, which also brings in sqlx and the
migrations that `db` embeds. `qed-verify` depends on `qed-core` without default
features, and the image builds `-p qed-verify` alone. A module that the verifier
compiles therefore cannot use the database code: the verify image would not build.
A change confined to `db`, `read` or `migrations` publishes web and worker and leaves
the verifier as it is. `test_pipeline.py` checks that the left-out paths are exactly
the modules behind the feature, and that both workflows list the same inputs.

### Worker inputs

`WORKER_PATHS`, in `images.yaml`, lists what the worker image is built from. A new worker pin
replaces the one worker and stops every run under way, so a routine release publishes the worker
only when one of these changed since the last successful release. A run started by hand, or run
again, publishes it regardless. The list holds:

- `Cargo.toml`, `Cargo.lock` and every member's `Cargo.toml`: the image builds with `--bin`, so
  cargo resolves features across all workspace members, and a change to the site's manifest can
  change the worker's dependencies;
- the crates `qed-worker` and the bundled `qed-verify` build with: `qed-core` (with `db` and
  `read`, which this build compiles), `qed-doi`, `qed-review`, `qed-source` and `qed-verify`;
- `migrations/`: `qed-core` embeds them, the migration Job runs `qed-worker migrate` from this
  image, and the site waits until every migration it embeds is applied;
- the files the crates include from elsewhere at compile time, their tests included:
  `deploy/verify/environments/` and the review prompt in `crates/qed-review/prompts/`, which is
  Markdown;
- `deploy/worker/`, `.dockerignore` and `scripts/build-image.sh`.

`scripts/tests/test_image_inputs.py` derives what each image build reads from its Dockerfile, the
crate graph and the files the crates include, and fails when `WORKER_PATHS` or `VERIFY_PATHS`
leaves one out or lists an entry that covers nothing. It reads includes in test code too, which
can only add inputs. It refuses what it cannot follow: a build script, a procedural macro crate
of the workspace, a macro that reads files of the repository (`sqlx::query!` with `.sqlx`,
`rust-embed`, `askama`), and Dockerfile bind mounts.

What couples the site and the worker: the database schema (the migrations), and the rows and
stored objects one writes and the other reads (job rows, runs, records, exports in object
storage), whose types and queries live in `qed-core`. All of these are worker inputs, so a change
to any of them moves both pins. The site and the worker do not call each other: their network
policies in stubbi/cloud allow neither to reach the other. A change confined to `crates/qed-web`
or `web/` moves only the site. Its risk is a site that writes something new for an older worker,
such as a job row in a shape only `qed-web` defines; keep such shapes in `qed-core`.

stubbi/cloud's QED release hand-off makes the final decision against what it has pinned: it keeps
the pinned worker when none of `WORKER_PATHS` changed between the pinned worker's commit and the
release, even when the release built a new worker, and refuses a release without a worker when
one changed. The same holds for the verifier and `VERIFY_PATHS`. Both lists are copied in
stubbi/cloud's `scripts/qed-release-handoff.mjs`, and the hand-off compares the list at the
release commit with its copy. While the two differ, it pins the worker or verifier a release
supplies and refuses a release that leaves one out (a worker may still be left out when only the
site or documentation changed). So a change to either list goes with a change to the copy, and
the first release after the second of the two merges should publish the image: start the Images
workflow by hand, which publishes the worker, or include a change to the verifier's inputs.

## Actions minutes

Use the CI results on the current head when marking a draft ready. Rebuild the
verifier when its inputs change, and check the Actions run summary before rerunning
a failed release.

## Owner steps

The private deployment runbook covers production environments and package access.
Restrict release environments to `main`. Give the dispatch App Actions write on the
receiving repository. Before publishing a release, check that the receiving workflow
is present on that repository's default branch.

Before enabling public traffic, run a verification on the held deployment and check
its attestation. Verify the public site, API, and MCP server after activation.
