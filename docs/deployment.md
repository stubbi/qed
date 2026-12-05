# Deployment

QED builds and signs its web, worker, and verifier images in GitHub Actions.
The deployment repository pins each image by digest.

## How a change reaches production

1. Open a pull request into `main`. CI runs the Rust and pipeline checks and builds
   and smoke-tests all three images. Drafts already run CI on each new commit.
2. Once review and checks are complete, mark the pull request ready and add the
   `ship` label. The merge train reads checks from the current pull request head.
3. CI runs again on `main`. Images waits for that exact commit to pass before
   building, testing, and signing a release.
4. The release sends each signed image to the deployment repository. The receiving
   workflow checks the signature, tag, and digest before opening a pin pull request.
   QED waits for each receiving workflow to succeed before it records the release
   as complete. The release summary links the receiver runs.
5. CI checks the proposed pins, and the deployment repository applies approved pins.
   The production check compares the live version with the completed release.

If a receiving run fails after an image was published, use the existing signed tag
and digest when retrying its handoff. The release summary records the image references.

## Rolling back

Revert the application change through a pull request for a new release. To restore a
previous pin independently, revert its pin pull request in the deployment repository.
Check that the older image can use the current database schema before rolling back.

## What is verified where

| Check | Where it runs |
| --- | --- |
| Rust format, lint, tests, and dependency policy | CI, on pull requests and pushes to `main` |
| Workflow and release rules | CI, on pull requests and pushes to `main` |
| Container startup, version, and verifier smoke checks | CI and Images |
| Image signatures and immutable digest pins | Images and deployment CI |
| Live version and availability | Production check |

## The image contract

The web and worker run without a shell. The verifier contains the tooling its steps
need, as described in [ADR 0007](decisions/0007-verify-image-runtime.md).
See [Images](../deploy/README.md) for the build commands.

### `GET /api/v1/version`

The response identifies the running commit and image references. Compare those with
the deployed pins when checking a rollout.

## CLI releases

The public [CLI download page](https://qedsquare.com/cli) links to an independently selected,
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
`crates/qed-web/src/pages/docs.rs` to direct `/cli` to that release. The page
keeps serving the previous release across Cargo version changes. While the pin
is empty, the page directs researchers to browser submission. The downloadable
archive signature proves its origin and integrity and is separate from OS
publisher signing.

The development fixture shows the full download and install page before assets
exist. The browser check visits `/cli` at 390 and 1280 pixels in light and dark
mode. Run it on the held deployment again with the real release pin before
announcing availability.

## The verify image

The verifier contains the supported Lean toolchains, kernels, and reference tables.
QED publishes it after changes to its build inputs. Environment images and their
dependencies are described in [ADR 0008](decisions/0008-environment-images.md).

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
