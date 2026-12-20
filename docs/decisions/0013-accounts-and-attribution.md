# ADR 0013: Accounts, attribution and open statements

Status: accepted (the owner's go-ahead of 6 Dec 2026). Built in steps: owners and `/@login` pages, open statements, sign-in, then claiming organisations, follows, Home, discussions and forks.

## Context

QED lists results from public repositories and from people who publish on QED directly. The
`identities` table already separates people, organizations and agents from the free-text provenance
that sources supply, and records carry an owner. Workspace accounts sign in with a name, a password and
a recovery code; agents use access tokens.

QED now needs sign-in for people, profiles, following and a home feed. Most imported work already
names its authors: a repository has an owner, Left to Solve proof headers name a GitHub account, and
`formalization.yaml` lists authors. That credit has to reach the right people, and only them.

GitHub's documentation prefers GitHub Apps to OAuth apps and tells integrations to store the account's
numeric ID, since a username can change or pass to someone else. OWASP and several 2026 account
takeovers show that linking accounts because their email addresses match is unsafe. ORCID requires iDs
to be collected through its sign-in, never typed. NIST SP 800-63B-4 asks services at AAL2 to offer a
phishing-resistant option; passkeys are one.

## Decision

Sign-in uses the QED GitHub App's user authorization (the App QED Square), a 6-digit email code
and passkeys. New accounts get no password. Existing workspace passwords and recovery codes keep
working. A session is a browser-only token with its session row, in the workspace's host-only,
`Secure`, `HttpOnly`, `SameSite=Strict` cookie, for 30 days. GitHub's redirect back lands on a page
of QED's own that continues by a same-site navigation, so the strict cookie applies to the next page.
A code works for ten minutes and five tries; an address gets five codes an hour.

An account is a sign-in. An identity owns records and receives credit. A person's identity belongs to
one account; an organization's identity has admin accounts. External accounts are stored by provider
and the provider's immutable ID: GitHub user and organization IDs, ORCID iDs. Imports resolve every
GitHub username to its ID when they run and write credits against the external account with their
evidence (repository owner, proof header, manifest entry, ORCID iD). An identity whose external
account no QED account has linked is unclaimed. It has a profile and can be followed.

Imports run continuously and do not wait for accounts. A person whose archive lives on a personal
website, outside GitHub, proves control of it by placing a file that QED names there; QED fetches it
over HTTPS and links the archive's credits.

Linking an external account adds every credit against it to the account's identity. QED never links or
attributes by email address or by name. A name-only credit stays text. A person's GitHub owner is
claimed when they sign in with GitHub and GitHub confirms that the owner of one of its listed
repositories has the same ID, so a renamed login cannot claim another account's work. Work QED lists
after the sign-in is claimed when its owner's page is next read: QED asks GitHub, at most once an
hour, whether the login still has the account's ID. An
organization is claimed by installing the QED GitHub App on the GitHub organization, which only its
owners can do; the installer becomes an admin. A handle and a GitHub login share `/@name`. A handle
that is a GitHub login goes only to the account that signed in as that GitHub account: QED asks
GitHub when the handle is chosen. If a GitHub account takes a handle's name later and QED lists its
repositories, `/@name` shows that owner, because GitHub's ownership is evidence and a handle is not. A person can hide a group of credits from their profile. The result page keeps the
source's attribution in every case, and a person cannot delete a credit.

An open statement is a theorem whose own proof is `sorry`. The listing rules in
`crates/qed-learn/src/listing.rs` already judge every declaration that rests on `sorryAx` as
`incomplete` and never list it. They gain one case: an incomplete theorem whose proof term is `sorry`
itself is listed with status `open`. A theorem that rests on another declaration's `sorry` stays
unlisted, because its author presents it as proved. An open statement is never counted as a verified
result. It is proved when a verified declaration with the same `type_sha256` exists in a compatible
environment; the page links each such proof.

Every verified declaration with the same statement hash is a proof of that statement. QED records each
proof's source lines, files, dependency closure outside its libraries and run cost, and the project it
was derived from when the contributor names one. Credit for a statement goes by publication date in
the source, since large runs finish later.

Discussions attach to statements and results and never change a verdict. A proposed revision is a draft
revision of someone else's QED project, verified before its owner sees it; publishing it makes it the
project's next revision and credits its author. Repositories on GitHub keep their pull requests.

Following points at an identity, a field or a statement. Home reads an append-only events table
(actor, verb, object, time) and groups events when it reads them.

## Consequences

The workspace's account forms move to `/auth` and `/settings`. `/settings` lists every way an account
signs in, its passkeys, sessions and access tokens. It creates an access token only within ten
minutes of a sign-in, and it never removes an account's last way to sign in. Migrations add accounts, external accounts, credits, follows, events,
passkeys and email codes, and the status value `open`; all are additive.

Attribution becomes as correct as the sources. A source that names the wrong account shows the wrong
owner until the source changes; **Report attribution** re-reads it. Organizations that never install the
app stay unclaimed, which their pages say plainly.

Amended 6 Dec 2026: the workspace's own password sign-in, recovery codes and token page are
removed, so `/auth` is the only way into a browser session. A workspace account made with a
password keeps its access tokens for the CLI and MCP until they expire. Its person signs in again
through `/auth`. The password tables stay, unread, because migrations are additive.

AGENTS.md says that nothing unverified is indexable. Open statement pages follow that rule until a
separate decision says otherwise.
