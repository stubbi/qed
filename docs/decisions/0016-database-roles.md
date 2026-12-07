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
   | site | every table and view | insert, update, delete on every table that is not evidence; MAINTAIN on those and on the summary views, to refresh them (PostgreSQL 17 and later) |
   | worker | every table and view | insert, update, delete on every table that is not evidence; insert only on `verifications`, `declarations`, `statements`, `log_entries` |
   | signer | `log_entries`, `log_heads`, `log_head_anchors`, `signing_keys`, `_sqlx_migrations` | insert on `log_heads`, `log_head_anchors`, `signing_keys` |

   All three read `_sqlx_migrations` and none writes it. Nobody gets TRUNCATE, REFERENCES or
   TRIGGER. Views are only read. Default privileges in the schema give tables of later
   migrations the site's and the worker's reads and writes. A migration that adds an evidence
   table revokes them on it. The test `every_relation_has_the_privileges_of_its_kind` fails when
   a relation's privileges differ from this table.
4. **One migrator.** Services no longer migrate. `qed-worker migrate`, run as the owner by a Job
   before a release's pods start, is the only migrator. The site, `qed-worker serve` and `drain`,
   and `qed-worker sign` wait up to 90 seconds for every migration their binary embeds to be
   recorded, then stop with an error that names the missing versions and says to run
   `qed-worker migrate`. A newer schema is accepted, so a rollback still starts.
5. **Rollout.**
   1. stubbi/cloud adds the three access roles, the three logins and their 1Password items to
      the cluster `qed-db`. Nothing uses them yet.
   2. This release ships. Its first `qed-worker migrate` applies the grants.
   3. stubbi/cloud adds the migration Job with the owner's credential, run before the new pods
      on each release, and gives each Deployment its own login. Until the Job runs, new pods wait
      and fail at start, and a rolling update keeps the old pods serving.

## Consequences

- Evidence is append-only for the worker, even a compromised one. It cannot update or delete a
  verdict or a log entry, and it cannot store, change or remove a head, an anchor or a key. It
  can still append a fabricated record, as ADR 0015 says; witnesses remain the check on content.
- The site cannot write evidence at all. A fault in a page or an API handler cannot change a
  verdict.
- The signer reads only the log and writes only heads, anchors and keys.
- The owner's credential lives only in the migration Job. Repairs by hand stay forbidden; the
  credential is no longer in any long-running pod.
- `qed-worker sign-head` builds no worker state and needs only the signer's role, so it runs in
  the signer's pod. `verify-log` reads verifications and runs with the worker's role.
- Tests run the worker's recording path, the signer's process and the site's pages and API as
  the access roles, so a missing grant on a real code path fails CI.
- The dedicated archive role in [operations.md](../operations.md) is unchanged.
