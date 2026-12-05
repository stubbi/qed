# Native projects

QED owns the project namespace, revision history and verification records. A researcher
starts with a Lean file or Lake project and can publish from the browser, the CLI or the
API. A Git import runs on the contributor's computer and produces the same source input.
Existing records keep their source links, and scheduled ingestion can keep fetching upstream
libraries and catalogues.

## Source and verification

A revision records the exact source, the Lean release and, for a Lake project, its dependency
lock. QED serves the retained source and pinned dependency artifacts needed for reproducibility.
Citations identify a paper or research artifact, its version and the result within it. Credits
and licences travel with an import. An artifact reference is provenance for a Lean declaration.

A push stores a draft revision for its owners and queues the existing verification pipeline.
Each step runs in its own isolated job. The run records the source identity, environment, logs,
kernel verdicts, axioms and attestation. Publication selects an exact revision and only lists
results with QED verification evidence. Publication and later re-verification use the same
visibility checks for pages, APIs, feeds, search, source downloads and graph edges.

## Collections and releases

A collection groups work across QED projects. A collection release is a named, immutable
manifest of exact project revisions or theorem records. It carries a date, release notes,
source citations and a stable URL. An organization can publish a collection with projects
on different Lean versions. A lab can group results that live in one Lean library or across
several projects. Each entry shows its own verification status and evidence. An unformalized
manuscript can appear as a linked research artifact with its own explicit status.

Open **Publish a collection** from the workspace to enter its title, version, notes and
up to 100 public revision links. The links retain their order on the collection release. The API accepts
the same fields as a manifest and returns the exact public URL. A new version keeps all
earlier versions available. A revision later withdrawn shows that status in each collection.

A project release names a single revision for reproducible reuse. Projects can resolve a
dependency to a released QED revision, and retain its resolved digest in the lockfile.
A paper citation or a reference to another theorem records a relationship independently
of the build dependency lock.

## Dependencies and derivation

| View | Relationship | Evidence |
| --- | --- | --- |
| Project dependencies | Requires and is required by | The resolved dependency lock for an exact revision |
| Theorem dependencies | Uses and is used by | Declaration references extracted from verified Lean artifacts |
| Project lineage | Derived from an earlier project revision | The source identity saved when a contributor creates the derived project |
| Collection contents | Included in a research release | The collection release manifest |

The published theorem page links to the other published theorems it uses and the results
that use it in the same verification. QED saves those connections with the release from
the verifier's declaration records. Each link opens the same view around another theorem,
under the original revision's URL.

Start each view with immediate neighbors and let the reader expand the branch they need.
The list view uses the same records and remains available on small screens and to readers
using the keyboard. When comparing revisions, surface changes to statements, axioms and
downstream verification before showing source changes.

## First publication

Open a new project directly on **Add Lean source**, with paste and file upload in the same
form. Show the toolchain from the upload or the project default, and let the author select
a supported pin. After adding a paper URL, offer a field for the theorem number or section.
Keep the entered source and citation on validation errors, and identify the field to fix.
Save the draft privately. Give the revision a link that survives retries and each run
a permanent link to its own evidence.

Keep visibility and run status independently visible. An owner can see that a draft is
private while its verification is queued, running, complete, or failed. The run page
shows the current step and the first useful diagnostic, with full logs available from
the same page. Announce status changes to assistive technology without moving focus.
After verification, **Publish revision** previews the exact revision, the results it
will list, and who can see them. A failed run links back to the source and retains the
previous run for comparison.

The terminal and browser use the same project and run links. Revision JSON can be
piped or saved to a file, with action messages on standard error. Commands that write
local artifacts preserve existing files and name the path when they fail. The CLI
distinguishes local Lean output from QED's hosted verdict.

## Reading and navigating results

Lead with the Lean statement and its verification status. Show axioms and the cited
result alongside the evidence, with the source, environment and run logs one step away.
A paper citation explains the origin. Any review of how faithfully the Lean statement
reflects the cited result has its own label and status.

On a collection release, show the release version and date before the list of results.
Each entry links to the exact revision or theorem and its evidence. Counts describe
the entries by status and readers can filter the list without losing the release URL.
A new release preserves the earlier list and its links.

Open a dependency graph around the selected theorem or project revision. Label arrows
with their relationship, and let readers expand either direction. Show the same nodes,
versions and links in a keyboard-accessible list. Keep the selected item shareable
and preserve the current selection after switching between graph and list.

## Experience checks

- Complete the first-publication workflow through the browser and CLI with a standalone
  proof and a paper citation. Check validation errors, a failed Lean build, a retry,
  duplicate submission, publication, and download of the exact published input.
- Check the new-project form, run, theorem, collection release, and dependency views against
  WCAG 2.2 AA. Test keyboard-only at 390 and 1280 px, in light and dark themes, and
  verify status messages with a screen reader.
- Verify that unpublished titles, relationships and artifacts stay private when someone
  follows or shares a graph, result or run link. Lists and graphs use the same visibility rules.
- Check the terminal on an interactive shell and through a pipe. Help shows working
  commands, failures exit nonzero, and stdout remains usable as data.

## Hosted commands

[Download the QED CLI](https://qedsquare.com/cli) for Linux, macOS or Windows. Downloading and
running it needs no Git installation, checkout or GitHub account. `qed import` uses
local Git and `qed check` uses local Elan.

Create a QED access token on the **Account access** page and save it in a private file.
Tokens expire after 30 days. The CLI reads the token from `--token-file` or `QED_TOKEN`.

```sh
qed push --project research Proof.lean --token-file alice-token
qed status <draft-id> --token-file alice-token
qed publish <draft-id> --verification <verification-id> --token-file alice-token
qed clone <release-id> restored-proof
```

The publish command takes the verification ID shown by status. The public release page
shows the exact revision, the listed theorem statements and axioms, and the attestation.
A public release is a separate record. Draft status and run steps remain owner-only.
The source download can be restored and checked using the same revision digest.

## Browser workspace

Open `/workspace` and create an account with a name and a password. Save the recovery
code shown after registration. Sign in with your password to upload and publish work.
The **Account access** page creates named CLI and MCP access tokens after password
confirmation. Tokens expire after 30 days and can be revoked from the same page.
Managing credentials requires a browser session created with your password. A token
session links to password sign-in before showing those controls. Public sign-in attempts
and credential confirmations have independent limits across web replicas.
Browser sessions expire after eight hours. Recovery replaces a lost password and ends
existing sessions and access tokens. You can replace a lost recovery code after signing in.

Existing token-only accounts can sign in with a QED access token and set a password
from **Account access** using a separate one-use setup code. An operator issues that
code with `qed-worker issue-native-enrollment --account alice --out alice-setup`.
The code expires after 24 hours and grants password setup for that account once.
Access tokens alone cannot establish a password or recovery credential. QED exchanges the token for a
short-lived browser session. Paste Lean source or load a local file, choose the toolchain,
and optionally enter a paper URL and result locator. The draft page preserves a private
link across reloads and shows each verification step and its diagnostic.

A passing draft previews the theorem results before publication. The public link opens
the frozen release and source download. Signing out ends the browser session. Revoking
the original access token also ends access through sessions that used it.

## Account browser checks

On a held deployment, run the Chrome checker with `--account-flow` and a private
screenshot directory. This opt-in creates one disposable QED account, checks the
account screens at 390 and 1280 px in both themes, and revokes the token it issues.
The test account remains on the held deployment. Passwords and recovery codes stay in
memory and credential fields are masked in screenshots. Use `--native-only` separately
to inspect existing native records with a test access token.

```sh
python3 -I crates/qed-web/tests/e2e/check_site.py "$QED_HELD_ORIGIN" "$PRIVATE_SCREENSHOTS" "$AXE_JS" --account-flow
```

## Delivery order

1. A portable single-file revision and local tooling. `qed snapshot` and `qed import` produce
   the same format, and `qed restore` recreates the Lean file and toolchain pin from it.
2. Native project ownership, uploads and private draft runs. Add source delivery to the
   existing verifier, record the revision identity in the attestation, and verify read access
   across all surfaces. Authenticate CLI writes through a QED token.
3. Publish the verified revision from the browser, API and CLI. Replace repository URL
   submission in the same rollout. Keep existing run and theorem URLs valid and keep
   scheduled ingestion on its existing adapters.
4. Versioned collection releases, reusable project releases and dependency views. Add
   project lineage after creation from a pinned source revision works end to end.

The release smoke test starts from a fresh directory with one Lean file, a versioned paper
citation and a supported toolchain. It pushes a draft, checks that a second account cannot
read the draft or its artifacts, observes the verifier verdict, publishes the exact revision
and downloads it from an account with no Git credentials. The downloaded input must have
the same digest. An unsuccessful run must never produce a publicly listed theorem.

