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
