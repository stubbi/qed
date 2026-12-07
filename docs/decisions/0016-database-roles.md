# 0016 The site, the worker and the signer have database roles of their own

Status: proposed, 6 Dec 2026.

## Context

Every QED pod connected as `qed`, the owner of the database that CloudNativePG made for the
cluster `qed-db` (Secret `qed-db-app`). The worker applied the migrations at start, so it needed
the owner's privileges, and so did everything else that shared the credential.

The worker runs the code that unpacks and parses what step pods return. ADR 0015 took the signing
key out of that process. The database credential stayed: a compromised worker could still update
or delete verifications, rewrite `log_entries`, and delete or forge heads. The signer refuses a
chain that does not extend the head it signed last, so such a rewrite stops signing and is
visible against Rekor. It was not prevented (stubbi/qed#132).

## Decision

1. **Access roles.** `migrations/0401_access_roles.sql` grants to three roles without login:
   `qed_web_access`, `qed_worker_access` and `qed_signer_access`. CloudNativePG creates them, and
   the logins `qed_web`, `qed_worker` and `qed_signer` that are members of them, with passwords
   from 1Password. QED's code names only the access roles. The owner may not create roles in
   production; the migration creates them only where they are missing, which happens in
   development and CI, where the connection is a superuser.
2. **Evidence.** The evidence tables are the verdict and the log: `verifications`,
   `declarations`, `statements` (what `record` writes in one transaction with the log entry),
   `log_entries`, `log_heads`, `log_head_anchors` and `signing_keys`. No code path updates or
   deletes a row of them. The worker only inserts into the first four, and the signer only
   inserts into the last three, each `on conflict do nothing`.
3. **Grants.**

   | Role | Reads | Writes |
   | --- | --- | --- |
   | site | every table and view | only the tables its code writes, with only the verbs it uses: accounts and sign-in, sessions and tokens, discussions and follows, the course, native drafts and releases, witness runs, search counts, the statement shape index (the list is in the migration); MAINTAIN on the summary views it refreshes (PostgreSQL 17 and later) |
   | worker | every table and view | insert, update, delete on every table that is not evidence; insert only on `verifications`, `declarations`, `statements`, `log_entries` |
   | signer | `log_entries`, `log_heads`, `log_head_anchors`, `signing_keys`, `_sqlx_migrations` | insert on `log_heads`, `log_head_anchors`, `signing_keys` |

   All three read `_sqlx_migrations` and none writes it. Nobody gets TRUNCATE, REFERENCES or
   TRIGGER. Views are only read. MAINTAIN on a table would let the site lock it, so the site has
   MAINTAIN on the summary views only. Default privileges in the schema let the site read tables
   of later migrations and let the worker read and write them. A migration that adds a table the
   site writes grants it there; one that adds an evidence table revokes the worker's writes. The
   test `every_relation_has_the_privileges_of_its_kind` pins every relation's privileges,
   including the site's exact write set.
4. **One migrator.** Services no longer migrate. `qed-worker migrate`, run as the owner by a Job
   before a release's pods start, is the only migrator. The site, `qed-worker serve` and `drain`,
   and `qed-worker sign` wait up to 90 seconds for every migration their binary embeds to be
   recorded, then stop with an error that names the missing versions and says to run
   `qed-worker migrate`. A newer schema is accepted, so a rollback still starts.
5. **Rollout.**
   1. stubbi/cloud adds the three access roles, the three logins and their 1Password items to
      the cluster `qed-db`. Nothing uses them yet.
   2. stubbi/cloud adds the migration Job, which runs `qed-worker migrate` as the owner on each
      release. The Deployments still connect as the owner.
   3. This release's images are pinned. The Job's first run applies 0401. The worker and the
      signer use the Recreate strategy; their new pods wait up to 90 seconds for the Job. The
      site's rolling update keeps its old pods serving until the new ones are ready.
   4. Only then do the Deployments switch to their own logins.

   Rollback has a limit. Once the Deployments use their logins, an image older than this release
   cannot start: its `serve` migrates and needs CREATE on the schema. Roll back past this release
   only after switching the Deployments back to the owner.

## Consequences

- Evidence is append-only for the worker, even a compromised one. It cannot update or delete a
  verdict or a log entry, and it cannot store, change or remove a head, an anchor or a key. It
  can still append a fabricated record, as ADR 0015 says; witnesses remain the check on content.
- The site cannot write evidence, the listing, runs or witnesses. A fault in a page or an API
  handler cannot change a verdict or what is listed.
- The signer reads only the log and writes only heads, anchors and keys.
- The owner's credential lives only in the migration Job. Repairs by hand stay forbidden; the
  credential is no longer in any long-running pod.
- `qed-worker sign-head` builds no worker state and needs only the signer's role, so it runs in
  the signer's pod. `verify-log` reads verifications and runs with the worker's role.
- Tests run the worker's recording path, the signer's process and the site's pages and API as
  the access roles, so a missing grant on a path they cover fails CI. A site path no test covers
  could still lack a grant; it fails with permission denied, not silently.
- The worker's job loops, qed-doi and qed-review write only tables that are not evidence. They
  rely on the worker's broad grants on those tables; their tests do not run as the worker's role.
- The dedicated archive role in [operations.md](../operations.md) is unchanged.
