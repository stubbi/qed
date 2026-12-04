# Deployment

Every change merged into `main` reaches production on its own. The images are built from `main`,
signed by the Images workflow on `main`, pinned by digest in `stubbi/cloud`, and deployed by Flux.
A bad change is undone by a revert. Nobody builds, pushes or deploys by hand.

## How a change reaches production

| Step | Where | What happens | Time |
| --- | --- | --- | --- |
| 1 | stubbi/qed | A pull request into `main`. | |
| 2 | `ci.yaml` | Jobs `rust`, `pipeline`, `image (web)` and `image (worker)` run on the pull request. | Depends on the slowest job |
| 3 | pull request | Mark it ready and label it `ship`, or run `scripts/ship.sh <branch>`. | |
| 4 | `merge-train.yaml` | The merge train squashes it into `main` once every check on its head passed and every CI job succeeded. The label `merge-commit` keeps the commits. It starts when the pull request is labelled, marked ready or gets a new head, when a check workflow finishes and when `main` moves. A run every six hours catches up after a missed event. | under 1 min after checks pass |
| 5 | `ci.yaml` | CI runs again on the merge commit. | Depends on the slowest job |
| 6 | `images.yaml`, job `gate` | `scripts/check-merged-pr.sh` lets the commit through only if it is the tip of `main`, came from a pull request whose checks all passed, and CI tested its own tree. | under 1 min |
| 7 | `images.yaml`, job `publish` | The gate runs again inside a concurrency group that is never cancelled. For each image, `scripts/build-image.sh` builds and pushes `ghcr.io/stubbi/qed-<name>:main-<UTC yyyymmddhhmmss>-<7-char commit>`, `scripts/smoke-image.sh` checks the pushed digest, and `scripts/sign-image.sh` signs it, attests its SPDX SBOM, and verifies that the certificate names `images.yaml` on `refs/heads/main` and the image's commit. | about 10 min |
| 8 | `images.yaml`, job `hand-off` | In environment `production`, a token of the dispatch App sends `image-published` to `stubbi/cloud` once per image, with `app`, `image`, `digest` and `tag`. | under 1 min |
| 9 | `images.yaml`, job `record` | The release is recorded as a deployment in environment `image-handoff`. | |
| 10 | stubbi/cloud, Image hand-off | `cosign verify` against the identity in `scripts/image-handoff.json`, a check that the tag names the digest and is newer than the pinned one, then a pull request that pins `name:tag@digest`, labelled `ship`. | 1 to 2 min |
| 11 | stubbi/cloud, CI and merge train | CI verifies every pin's signature again; the train merges the pin. | 10 to 20 min |
| 12 | stubbi/cloud, Deploy and Flux | Deploy publishes and signs the `deploy/` artifact; Flux verifies it and applies it; the pods roll. | 3 to 5 min |
| 13 | `production-check.yaml` | Every two hours the check compares the commit `https://qed.so/api/v1/version` reports with the newest record of step 9. It fails once production lags 60 minutes behind a hand-off. | |

The times are estimates. Step 2 was measured on this repository's first pull request, and step 5
runs the same jobs; the others have not run end to end yet. From merge to production should take
about 30 to 40 minutes.

Two rules keep the commit the same from end to end. The Images workflow publishes only
`github.sha`, the commit its OIDC token and so its signing certificate name. And the tag carries
the first seven characters of that commit, checked by the Dockerfile, `scripts/build-image.sh` and
`scripts/sign-image.sh`. The image, its tag and its signature therefore name one commit.

Pull request CI checks out GitHub's synthetic merge ref. The release gate requires a successful
push CI run for the exact `main` commit. Its completion starts Images (`workflow_run`) and that
run publishes the tip.

A run publishes nothing when nothing that goes into an image changed since the last release. The
paths are the `push.paths` of `images.yaml`. A run started by hand from the Actions tab publishes
the tip in any case, and fails if it cannot.

## Rolling back

- **Revert in stubbi/qed.** `git revert <commit>`, a pull request, label `ship`. The revert is a
  new release with a later tag, so every check above applies to it. Prefer this.
- **Revert the pin in stubbi/cloud.** Revert the `deploy(qed): pin …` commit there and ship it.
  This is faster, because it builds nothing. The production check then fails, since production
  runs an older commit than the latest release. Revert in stubbi/qed as well; the next release
  replaces the reverted pin.
- **Schema.** Migrations are additive, so the previous release runs against the newer schema.
  A release whose rollback needs a schema change is not ready to ship.

Do not move a tag or push an image by hand to roll back. A re-run of an Images run whose commit is
no longer the tip fails on purpose.

## What is verified where

| Check | Where | Enforced by |
| --- | --- | --- |
| fmt, clippy, tests against Postgres 18.6, `cargo deny` | every pull request and push to `main` | `ci.yaml`, job `rust` |
| actionlint, zizmor, shellcheck, hadolint, the pipeline tests, the mutation check | every pull request and push to `main` | `ci.yaml`, job `pipeline` |
| each image builds from the merge, runs as uid 65532 read-only without capabilities or network, reports its commit and tag, has no shell | every pull request and push to `main` | `ci.yaml`, job `image`; `scripts/smoke-image.sh` |
| merged only with every check green and every CI job successful | merge | `scripts/merge-train.sh` |
| tip of `main`, merged through a pull request, tree tested by CI | before any image is built | `scripts/check-merged-pr.sh` |
| the pushed digest passes the smoke test | before it is signed | `images.yaml`, `scripts/smoke-image.sh` |
| the certificate names `images.yaml@refs/heads/main` and the image's commit; the SBOM attestation verifies | before the hand-off | `scripts/sign-image.sh` |
| signed by this workflow on `main`; tag names the digest; newer than the pinned tag | stubbi/cloud | Image hand-off workflow |
| every pinned digest is signed | stubbi/cloud pull requests | stubbi/cloud CI, job `image pins` |
| the `deploy/` artifact was signed by stubbi/cloud's Deploy on `main` | the cluster | Flux `OCIRepository` verification |
| production runs the latest release within 60 minutes | every two hours | `production-check.yaml` |
| scheduled jobs cost at most 500 Actions minutes in 30 days | every pull request and push to `main` | `scripts/tests/test_actions_budget.py` |
| each protection above has a test that fails when it is removed | every pull request | `scripts/tests/test_pipeline.py`, `scripts/tests/mutate.py` |

The dispatch credential lives in environment `production`, which admits `main` only. The job that
uses it checks out nothing and runs no script from the repository. Its token can write contents of
`stubbi/cloud` and nothing else. It cannot open or label a pull request, so it cannot get a change
through stubbi/cloud's merge train. A dispatch carries no trust of its own: stubbi/cloud pins a
digest only after cosign verified this workflow's signature.

## The image contract

| Item | Value |
| --- | --- |
| Images | `ghcr.io/stubbi/qed-web`, `ghcr.io/stubbi/qed-worker` (with `qed-verify` beside it) |
| Definition | `deploy/<name>/Dockerfile`, built from the repository root; `.dockerignore` lists the context |
| Tag | `main-<UTC yyyymmddhhmmss>-<first 7 characters of the commit>`; there is no `latest` |
| Signature | keyless, identity `https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main`, issuer `https://token.actions.githubusercontent.com` |
| SBOM | SPDX JSON from syft, attested with cosign (`--type spdxjson`) |
| User | 65532:65532; the root filesystem can be read-only; `/tmp` is the only writable path |
| Labels | `org.opencontainers.image.source`, `revision`, `version` (the tag), `created`, `title`, `licenses` |
| `--version` | `<binary> <crate version> <full commit> <tag>`, or `development build` outside the image workflow |

To verify a published image yourself:

```sh
cosign verify ghcr.io/stubbi/qed-web@sha256:<digest> \
  --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-github-workflow-sha <full commit>
cosign verify-attestation --type spdxjson ghcr.io/stubbi/qed-web@sha256:<digest> \
  --certificate-identity https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

### `GET /api/v1/version`

The production check reads this route. Its body is `qed_core::build::BuildInfo::document`:

```json
{
  "version": "0.1.0",
  "commit": "<full commit>",
  "built_at": "2026-12-02T15:04:05Z",
  "tag": "main-20261202150405-0123456",
  "images": {
    "web": "ghcr.io/stubbi/qed-web:main-…@sha256:…",
    "worker": "ghcr.io/stubbi/qed-worker:main-…@sha256:…"
  }
}
```

`commit` and `tag` come from the build; `built_at` comes from the tag. `images` comes from the
deployment, because a binary cannot know the digest of the image it is in, and because the web and
the worker may run different releases for a while. `qed-web` serves the route (`version` in
`crates/qed-web/src/lib.rs`) with `Cache-Control: no-store`, reading the references from
`QED_IMAGE_WEB`, `QED_IMAGE_WORKER` and `QED_IMAGE_VERIFY`. stubbi/cloud does not set them yet;
it can fill them from a ConfigMap that kustomize's image transformer rewrites, the way it fills
`QED_VERIFY_IMAGE` on the worker (`deploy/apps/qed/verify.yaml`). Until then `images` is empty and
the production check reads `commit`, which is all it needs.

## CLI releases

The public [CLI download page](https://qed.so/cli) links to an independently selected,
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
   `actions/upload-artifact@bbbca2ddaa5d8feaa63e36b76fdaad77386f024f` and
   `actions/download-artifact@3e5f45b2cfb9172054b4087a40e8e0b5a5461e7c` to the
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

## qed-verify, the second step

The verifier image is not published yet. The `engine` branch defines it in
`deploy/verify/Dockerfile` (Lean toolchains v4.33.1 and v4.36.0 by SHA-256, `qed-export` per
toolchain, lean4lean, uid 65534, public) and plans one image per environment,
`qed-verify-env-<id>`, built `FROM` it with a library's compiled modules. When the engine merges,
`scripts/tests/test_pipeline.py` fails until the verifier joins the pipeline, because every
`deploy/*/Dockerfile` must be built by CI and published. Joining takes:

1. In `deploy/verify/Dockerfile`: a `# syntax=` line pinned by digest, `ARG QED_COMMIT` and
   `ARG QED_TAG` in the stage that runs `cargo build --locked`, and a final stage that runs as
   65532:65532 on a base without a shell, or a recorded decision for uid 65534 and Debian.
2. `verify` in `IMAGES` (`images.yaml`), in CI's image matrix, in `REQUIRED_JOBS` of `images.yaml`
   and `merge-train.yaml`, and its binaries in `scripts/smoke-image.sh`.

Open before it can ship:

- **When to publish it.** Each attestation records the verifier's digest. A new digest on every
  merge, even a web-only one, would make every release look like a new verifier. It should be
  published only when its own inputs change (`crates/qed-verify`, `crates/qed-core`,
  `deploy/verify`, `deploy/lean`, `Cargo.lock`).
- **Environment images.** stubbi/cloud's admission policy in `qed-verify` admits exactly one image,
  the pinned verifier. Per-environment images need their own build, signature, hand-off and
  admission rule.
- **Who is root.** `qed-verify --sandbox bwrap` needs root; Pod Security `restricted` in
  `qed-verify` forbids it. The sandbox under gVisor without root is unsettled
  (stubbi/cloud `deploy/apps/qed/README.md`, "PISA under gVisor").
- **Package visibility.** The engine wants `ghcr.io/stubbi/qed-verify` public so step pods pull it
  without a secret. That is an owner setting and a decision.

## Actions minutes

stubbi/qed, stubbi/cloud and the rest of the account share one pool of included Actions minutes on
GitHub-hosted runners. stubbi/sciencehub ran out on 4 Oct 2026 and stopped deploying. GitHub
bills every job at least one minute, so a schedule costs at least one minute per job per run.
`scripts/tests/test_actions_budget.py` counts the scheduled job runs of every workflow in 30 days
and fails above 500 minutes; a slow scheduled job is counted at its timeout.

| Workflow | Schedule | Runs in 30 days | Minutes in 30 days |
| --- | --- | --- | --- |
| `merge-train.yaml`, before | every 10 minutes | 4,320 | 4,320 |
| `production-check.yaml`, before | twice an hour | 1,440 | 1,440 |
| `merge-train.yaml` | every six hours, as a fallback | 120 | 120 |
| `production-check.yaml` | every two hours | 360 | 360 |
| **Total** | | 480 | **480**, from 5,760 |

An hourly schedule is 720 runs in 30 days, more than the budget on its own, so the merge train
waits for events and the production check runs every two hours. Event-driven runs (CI on a pull
request, the train after CI, the Images workflow on `main`) follow the work and are not in this
budget. CI's `rust` job restores the cargo cache keyed by `Cargo.lock`; a pull request only reads
it, and a push to `main` with a new `Cargo.lock` writes it.

## Owner steps

Commands assume `gh` signed in as the owner. Done already: the labels `ship`, `conflict` and
`merge-commit`. The merge train runs with an App of its own, installed on `stubbi/qed` and on
nothing else (step 3). The rest, in this order:

1. **Environment `production`.** Settings → Environments → New environment → `production` →
   Deployment branches and tags: Selected branches and tags → add the branch rule `main`. Or:
   ```sh
   gh api -X PUT repos/stubbi/qed/environments/production --input - <<'EOF'
   {"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}
   EOF
   gh api -X POST repos/stubbi/qed/environments/production/deployment-branch-policies -f name=main -f type=branch
   ```
   Check: `gh api repos/stubbi/qed/environments/production/deployment-branch-policies --jq '.branch_policies[].name'`
   prints `main` only. If the plan has no environments for this repository, stop. Do not put a
   key on the repository, where every branch's workflow could read it.
2. **The dispatch App.** github.com → Settings → Developer settings → GitHub Apps → New GitHub
   App. Name it, for example, `stubbi image dispatch`. Untick Webhook → Active. Repository
   permissions: Contents: Read and write; nothing else (Metadata: Read is implied). Where can it
   be installed: Only on this account. Create it, then Install App → Only select repositories →
   `stubbi/cloud` alone. Generate a private key, then:
   ```sh
   gh variable set DISPATCH_APP_ID --repo stubbi/qed --env production --body <App ID from the App's page>
   gh secret set DISPATCH_APP_PRIVATE_KEY --repo stubbi/qed --env production < ~/Downloads/<app>.private-key.pem
   rm ~/Downloads/<app>.private-key.pem
   ```
   stubbi/sciencehub can use the same App with a key of its own in its own `production`
   environment, in place of the merge train App it uses for its dispatch today.
3. **A merge train App for `stubbi/qed` only, in environment `merge-train`.** Create environment
   `merge-train` with the branch rule `main`, as in step 1 (replace `production` with
   `merge-train`). Then github.com → Settings → Developer settings → GitHub Apps → New GitHub App.
   Name it, for example, `qed merge train`. Untick Webhook → Active. Repository permissions:
   Contents: Read and write, Pull requests: Read and write, Issues: Read and write, Actions: Read;
   nothing else. Where can it be installed: Only on this account. Create it, then Install App →
   Only select repositories → `stubbi/qed` alone. Generate a private key, then:
   ```sh
   gh variable set MERGE_TRAIN_APP_ID --repo stubbi/qed --env merge-train --body <App ID from the App's page>
   gh secret set MERGE_TRAIN_APP_PRIVATE_KEY --repo stubbi/qed --env merge-train < ~/Downloads/<app>.private-key.pem
   rm ~/Downloads/<app>.private-key.pem
   gh variable delete MERGE_TRAIN_APP_ID --repo stubbi/qed
   ```
   The last command removes the repository variable that named the shared App; the environment's
   variable takes its place. Finally remove `stubbi/qed` from the shared App
   `sciencehub-merge-train` (App ID 5277131): its settings → Install App → the account →
   Configure → Repository access → remove `stubbi/qed` → Save. That App is installed on
   `stubbi/cloud` and `stubbi/sciencehub` too, where its key is a repository secret (stubbi/cloud
   review, finding S6), so while it reaches `stubbi/qed` any workflow on any branch of those
   repositories can open a pull request here and label it `ship`. Keep the new key out of the
   repository's secrets: there every branch's workflow could read it. Check:
   `gh api repos/stubbi/qed/installation --jq .app_slug` names the new App, and
   `gh api repos/stubbi/qed/environments/merge-train/variables --jq '.variables[].name'` prints
   `MERGE_TRAIN_APP_ID`.
4. **Actions settings.** Settings → Actions → General:
   - Actions permissions: "Allow stubbi, and select non-stubbi, actions and reusable workflows",
     with `actions/checkout@*`, `actions/cache/restore@*`, `actions/cache/save@*` and
     `actions/create-github-app-token@*`. Tick "Require actions to be pinned to a full-length
     commit SHA".
   - Workflow permissions: "Read repository contents and packages permissions". Untick "Allow
     GitHub Actions to create and approve pull requests".
5. **Packages**, after the first Images run has pushed them. github.com → your profile →
   Packages → `qed-web` → Package settings: check it is private and linked to `stubbi/qed`
   (through the source label); Manage Actions access → Add repository → `stubbi/cloud`, role Read.
   The same for `qed-worker`. Flux pulls with the token in `ScienceHub/ghcr-pull`, which reads
   every package of the account.
6. **Environment `image-handoff`** appears with the first record. It needs no secret and no rule.
7. **After QED's activation in stubbi/cloud:** a pull request here that sets `QED_PRODUCTION:
   live` in `production-check.yaml`.

Until steps 1 to 3 are done, the Images workflow builds, signs and records each release and its
hand-off job fails, and the merge train fails to mint its token each time it runs. Neither
changes production. GitHub creates an environment the first time a job names it, with no branch
rule. The train names `merge-train` as soon as this merges, so check the rule in step 3 even if
the environment exists already; the `gh api -X PUT` of step 1 sets it either way.

## Not verified yet

These run only on GitHub, on `main`, with the owner's settings in place:

- The Images workflow end to end: the gate on a real merge, the push to GHCR, keyless signing
  with the OIDC token, `cosign verify` with `--certificate-github-workflow-sha`, syft reading the
  private package, the SBOM attestation, the dispatch and the record.
- That environment `merge-train` admits `pull_request_target` and `workflow_run` runs, whose ref is
  `main`. If it does not, the train still runs on its schedule and on pushes to `main`.
- stubbi/cloud's Image hand-off with these images, its CI's `image pins`, Deploy and Flux.
- The production check against a live `qed.so`.
- The times in the table above, apart from CI.

What did run: CI on this repository's pull request, all four jobs green on GitHub, including both
image builds and their smoke tests; the 80 pipeline tests and the 32 mutations, locally and in CI;
actionlint, zizmor (online and offline), shellcheck and hadolint.
