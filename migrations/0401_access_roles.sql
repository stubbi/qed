-- Access roles: the site, the worker and the log signer each get only the privileges their code
-- needs (docs/decisions/0016-database-roles.md). The owner runs this, as it runs every migration,
-- through `qed-worker migrate`.
--
-- Evidence is the verdict and the log: `verifications`, `declarations`, `statements`,
-- `log_entries`, `log_heads`, `log_head_anchors` and `signing_keys`. Nobody but the owner may
-- update or delete it. The worker appends verdicts and log entries; the signer appends heads,
-- anchors and keys; the site only reads.
--
-- Default privileges give every table and view a later migration creates the site's and the
-- worker's read and write privileges, and the site MAINTAIN. A later migration that adds an
-- evidence table must revoke insert, update, delete and maintain on it itself; one that adds a
-- view must revoke insert, update and delete on it; one that recreates one of these seven tables
-- must repeat its grants. Nobody gets TRUNCATE, REFERENCES or TRIGGER. The test
-- `db::roles::every_relation_has_the_privileges_of_its_kind` checks all of it.

-- In production CloudNativePG creates the three roles before this runs, and the owner may not
-- create roles, so this branch is never taken there. Development and CI connect as a superuser and
-- create them here. Tests migrate many schemas of one cluster at once; a concurrent creator raises
-- duplicate_object or unique_violation, and either means the role exists.
do $$
declare
    r text;
begin
    foreach r in array array['qed_web_access', 'qed_worker_access', 'qed_signer_access'] loop
        if not exists (select 1 from pg_roles where rolname = r) then
            begin
                execute format('create role %I nologin', r);
            exception when duplicate_object or unique_violation then
                null;
            end;
        end if;
    end loop;
end
$$;

-- Grants in the schema this migration runs in. Tests give each test a schema of its own, so the
-- schema is current_schema(), never a fixed name.
do $$
declare
    s text := quote_ident(current_schema());
    evidence text[] := array['verifications', 'declarations', 'statements', 'log_entries',
                             'log_heads', 'log_head_anchors', 'signing_keys'];
    t text;
    k "char";
begin
    execute format('grant usage on schema %s to qed_web_access, qed_worker_access, qed_signer_access', s);

    -- The site and the worker: read everything, write the tables that are not evidence. A view
    -- is only read: an updatable view writes its table with its owner's privileges.
    for t, k in select c.relname, c.relkind from pg_class c
                where c.relnamespace = (select oid from pg_namespace where nspname = current_schema()) and c.relkind in ('r', 'p', 'v', 'm')
                order by c.relname loop
        execute format('grant select on %s.%I to qed_web_access, qed_worker_access', s, t);
        if k in ('r', 'p') and not t = any(evidence || array['_sqlx_migrations']) then
            execute format('grant insert, update, delete on %s.%I to qed_web_access, qed_worker_access', s, t);
        end if;
    end loop;
    execute format('grant usage, select on all sequences in schema %s
                    to qed_web_access, qed_worker_access', s);

    -- The worker records a verdict in one transaction (crates/qed-core/src/db/record.rs): the
    -- verification, its declarations, their statements and the log entry. It only appends.
    foreach t in array array['verifications', 'declarations', 'statements', 'log_entries'] loop
        execute format('grant insert on %s.%I to qed_worker_access', s, t);
    end loop;

    -- The signer (crates/qed-worker/src/signer.rs) reads the chain and the heads, and appends
    -- heads, anchors and its public key. Every insert is `on conflict do nothing`: no update.
    foreach t in array array['_sqlx_migrations', 'log_entries', 'log_heads', 'log_head_anchors',
                             'signing_keys'] loop
        -- `_sqlx_migrations` is missing where the files are applied without sqlx, as some tests do.
        if to_regclass(format('%s.%I', s, t)) is not null then
            execute format('grant select on %s.%I to qed_signer_access', s, t);
        end if;
    end loop;
    foreach t in array array['log_heads', 'log_head_anchors', 'signing_keys'] loop
        execute format('grant insert on %s.%I to qed_signer_access', s, t);
    end loop;

    -- Tables of later migrations. Evidence tables among them revoke these (see the top).
    execute format('alter default privileges in schema %s
                    grant select, insert, update, delete on tables to qed_web_access, qed_worker_access', s);
    execute format('alter default privileges in schema %s
                    grant usage, select on sequences to qed_web_access, qed_worker_access', s);

    -- The site refreshes the summary views (crates/qed-core/src/read/stats.rs). Since PostgreSQL 17
    -- that takes MAINTAIN, not ownership. Production runs 18; the development database runs 16 as
    -- a superuser and needs none. Later tables get it by default, so a view recreated by a later
    -- migration can still be refreshed.
    if current_setting('server_version_num')::int >= 170000 then
        for t in select c.relname from pg_class c
                 where c.relnamespace = (select oid from pg_namespace where nspname = current_schema()) and c.relkind in ('r', 'p', 'm')
                   and not c.relname = any(evidence || array['_sqlx_migrations']) loop
            execute format('grant maintain on %s.%I to qed_web_access', s, t);
        end loop;
        execute format('alter default privileges in schema %s grant maintain on tables to qed_web_access', s);
    end if;
end
$$;
