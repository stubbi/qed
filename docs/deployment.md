# Deployment

Every change merged into `main` reaches production on its own. The images are built from `main`,
signed by the Images workflow on `main`, pinned by digest in `stubbi/cloud`, and deployed by Flux.
A bad change is undone by a revert. Nobody builds, pushes or deploys by hand.

## How a change reaches production

| Step | Where | What happens | Time |
| --- | --- | --- | --- |
| 1 | stubbi/qed | A pull request into `main`. | |
| 2 | `ci.yaml` | Jobs `rust`, `pipeline`, `image (web)`, `image (worker)` and `image (verify)` run on the pull request. | about 1 min; `image (verify)` longer |
| 3 | pull request | Mark it ready and label it `ship`, or run `scripts/ship.sh <branch>`. | |
| 4 | `merge-train.yaml` | The merge train squashes it into `main` once every check on its head passed and every CI job succeeded. The label `merge-commit` keeps the commits. It starts when the pull request is labelled, marked ready or gets a new head, when CI finishes and when `main` moves; a run every six hours catches up after a missed event. | under 1 min after CI |
| 5 | `ci.yaml` | CI runs again on the merge commit. | about 1 min |
| 6 | `images.yaml`, job `gate` | `scripts/check-merged-pr.sh` lets the commit through only if it is the tip of `main`, came from a pull request whose checks all passed, and CI tested its own tree. | under 1 min |
| 7 | `images.yaml`, job `publish` | The gate runs again inside a concurrency group that is never cancelled. `scripts/release-images.sh` chooses the images: `web` and `worker` always, `verify` only when one of its own inputs changed since the last successful release. For each of them, `scripts/build-image.sh` builds and pushes `ghcr.io/stubbi/qed-<name>:main-<UTC yyyymmddhhmmss>-<7-char commit>`, `scripts/smoke-image.sh` checks the pushed digest, and `scripts/sign-image.sh` signs it, attests its SPDX SBOM, and verifies that the certificate names `images.yaml` on `refs/heads/main` and the image's commit. | about 10 min |
| 8 | `images.yaml`, job `hand-off` | In environment `production`, a token of the dispatch App starts `stubbi/cloud`'s `image-handoff.yaml` on `main` once per published image, with `app`, `image`, `digest` and `tag`. | under 1 min |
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

A merge that was behind `main` is a tree no pull request tested. The gate then waits for CI on the
merge commit. CI's completion starts the Images workflow again (`workflow_run`), and that run
publishes the tip.

A run publishes nothing when nothing that goes into an image changed since the last release. The
paths are the `push.paths` of `images.yaml`. A run started by hand from the Actions tab publishes
the tip in any case, and fails if it cannot.

The verify image has inputs of its own, `VERIFY_PATHS` in `images.yaml`, because every attestation
names the image its steps ran in. A release publishes it only when one of them changed since the
last successful release, also when the run was started by hand
([ADR 0007](decisions/0007-verify-image-runtime.md)).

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
| each image builds from the merge, runs as its user read-only without capabilities or network, reports its commit and tag; `web` and `worker` run as uid 65532 and have no shell; `verify` runs as uid 65534 with `/bin/sh`, git and both Lean toolchains (ADR 0007) | every pull request and push to `main` | `ci.yaml`, job `image`; `scripts/smoke-image.sh` |
| the verify image is published only when one of its own inputs changed since the last successful release | each release | `scripts/release-images.sh`, `scripts/tests/test_release_images.py` |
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
uses it checks out nothing and runs no script from the repository. Its token has Actions write on
`stubbi/cloud` only. Cloud checks the image with cosign against this workflow's signing identity
before opening the pin pull request.

## The image contract

| Item | Value |
| --- | --- |
| Images | `ghcr.io/stubbi/qed-web`, `ghcr.io/stubbi/qed-worker` (with `qed-verify` beside it), `ghcr.io/stubbi/qed-verify` (what every step pod runs); all three private |
| Definition | `deploy/<name>/Dockerfile`, built from the repository root; `.dockerignore` lists the context |
| Tag | `main-<UTC yyyymmddhhmmss>-<first 7 characters of the commit>`; there is no `latest` |
| Signature | keyless, identity `https://github.com/stubbi/qed/.github/workflows/images.yaml@refs/heads/main`, issuer `https://token.actions.githubusercontent.com` |
| SBOM | SPDX JSON from syft, attested with cosign (`--type spdxjson`) |
| User | 65532:65532; the verify image 65534:65534 ([ADR 0007](decisions/0007-verify-image-runtime.md)); the root filesystem can be read-only; `/tmp` is the only writable path |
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

## The verify image

`deploy/verify/Dockerfile` builds what every step pod runs: Lean v4.33.1 and v4.36.0 from their
release tarballs by SHA-256, `qed-export` for each, lean4lean for v4.33.1, and `qed-verify`. Its
`/opt/qed/environments` holds the core environments (`deploy/verify/environments`) and each
toolchain's reference table, built with the image; the worker reads them, with the toolchains, from
the same image mounted read-only at `/opt` (ADR 0008). It runs
on Debian bookworm-slim with `/bin/sh` and git as uid 65534, because the steps run shell scripts and
git and step pods run as 65534 ([ADR 0007](decisions/0007-verify-image-runtime.md)). It needs no
root: the step pod is the sandbox, and no step runs bubblewrap
([ADR 0006](decisions/0006-step-pod-is-the-sandbox.md)). It is built, smoke tested, signed and
handed off like the other two, and published only when one of its own inputs changed.

The package is private, like the other two (ADR 0007). Step and `collect` pods pull it with the
Secret that the worker's `QED_VERIFY_PULL_SECRET` names. Anyone else reproduces a verdict without
it:

- from the attestation (`/v/<id>/attestation.json`), which records the subject's file hashes or
  its repository and commit, the SHA-256 of every tool that ran, each step's command, image digest
  and verdict, and each export's SHA-256;
- from Lean's release tarballs, which hold every tool of the core environments except `qed-export`
  and the v4.33.1 build of lean4lean, so each file's SHA-256 can be compared with the attestation;
- from source, at the commit the image's tag names: `scripts/build-image.sh verify <commit> <tag>
  load`, then `qed-verify witness run`, which QED compares with its own run step by step and hash by
  hash.

The source route needs access to stubbi/qed until the repository is public. ADR 0007 says what else
a private image costs.

Open before it can serve runs:

- **The pull secret.** stubbi/cloud adds a `kubernetes.io/dockerconfigjson` Secret to `qed-verify`
  from a 1Password item, allows one Secret in the namespace's quota (`secrets: '0'` today), and sets
  `QED_VERIFY_PULL_SECRET` on the worker to its name. Without it, every step waits for the image
  until its Job's deadline and faults.
- **Environment images.** stubbi/cloud's admission policy in `qed-verify` admits exactly one image,
  the pinned verifier. [ADR 0008](decisions/0008-environment-images.md) is the design; until then
  QED verifies in the core environments only.
- **The worker's mount.** stubbi/cloud mounts the verify image's `/opt` into the worker (ADR 0008).
  Without it the worker refuses to start, since it cannot load an environment whose files it does
  not have.
- **Size.** The image is about 7 GB unpacked. CI and the Images workflow make room on the runner
  first (`scripts/free-runner-disk.sh`); the build, push and pull times are not measured on GitHub
  yet.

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
2. **The dispatch App.** Open github.com → Settings → Developer settings → GitHub Apps. Use
   `qed-image-dispatch`, or create it with the webhook inactive. Grant Actions: Read and write
   and keep Metadata: Read-only. Install the App on `stubbi/cloud` alone. If it has Contents
   write, remove that permission and accept the updated permissions on the installation.
   Keep the App ID and key for an existing installation. For a new App, generate a key, then:
   ```sh
   gh variable set DISPATCH_APP_ID --repo stubbi/qed --env production --body <App ID from the App's page>
   gh secret set DISPATCH_APP_PRIVATE_KEY --repo stubbi/qed --env production < ~/Downloads/<app>.private-key.pem
   rm ~/Downloads/<app>.private-key.pem
   ```
   Verify that the dispatch App lists `stubbi/cloud` alone, with Actions read and write and
   Metadata read. Before the first automatic hand-off, Cloud's `main` must carry the Image
   hand-off workflow with its separate source reader App. Follow step 20 of Cloud's
   `docs/migration-from-sciencehub.md` to give that reader access to `stubbi/qed` before removing
   QED from the shared merge train App in step 3.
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
   The same for `qed-worker` and `qed-verify`. Flux pulls with the token in
   `ScienceHub/ghcr-pull`, which reads every package of the account. Keep `qed-verify` private
   (ADR 0007). Its step pods pull it with a Secret of their own in namespace `qed-verify`: create
   the 1Password item that stubbi/cloud's pull request for that Secret names, with a token that can
   read the package, before that pull request merges. That token is within reach of code that
   escapes gVisor on a QED Lean node, so give it no more than ghcr.io requires.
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
- A step pod pulling the private verify image with `QED_VERIFY_PULL_SECRET`. The tests check the
  pod specs the executor makes (`crates/qed-worker/src/kube`), not a pull from ghcr.io.
- The production check against a live `qed.so`.
- The times in the table above, apart from CI.

What did run: CI on this repository's pull request, all four jobs green on GitHub, including both
image builds and their smoke tests; the 80 pipeline tests and the 32 mutations, locally and in CI;
actionlint, zizmor (online and offline), shellcheck and hadolint.
