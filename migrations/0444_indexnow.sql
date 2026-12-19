-- IndexNow (AGENTS.md, Search and agents): qed-web tells search engines about theorem pages whose
-- status, statement or visibility changed. Triggers queue the theorem; the sender claims queued
-- rows for a while, sends the public pages among them and deletes what it handled (docs/seo.md,
-- IndexNow).
-- A row is queued when its change commits, however long the transaction ran. The theorems table
-- gains no column, so this migration rewrites no row.
create table indexnow_queue (
    theorem_id    uuid primary key references theorems(id) on delete cascade,
    queued_at     timestamptz not null default now(),
    claimed_until timestamptz
);
create index indexnow_queue_ready on indexnow_queue (queued_at);

-- A change of status, statement or visibility queues the theorem again and frees a claim on it,
-- so that a round in flight cannot delete the newer change.
create function indexnow_queue_theorem() returns trigger
language plpgsql as $$
begin
    if tg_op = 'INSERT'
        or new.status is distinct from old.status
        or new.statement_sha256 is distinct from old.statement_sha256
        or new.visibility is distinct from old.visibility then
        insert into indexnow_queue (theorem_id) values (new.id)
            on conflict (theorem_id) do update
            set queued_at = excluded.queued_at, claimed_until = null;
    end if;
    return null;
end
$$;

create trigger theorems_indexnow
    after insert or update of status, statement_sha256, visibility on theorems
    for each row execute function indexnow_queue_theorem();

-- A project that turns public or private changes the page of each of its theorems.
create function indexnow_queue_project() returns trigger
language plpgsql as $$
begin
    insert into indexnow_queue (theorem_id)
        select t.id from theorems t where t.project_id = new.id
        on conflict (theorem_id) do update
        set queued_at = excluded.queued_at, claimed_until = null;
    return null;
end
$$;

create trigger projects_indexnow
    after update of visibility on projects
    for each row when (new.visibility is distinct from old.visibility)
    execute function indexnow_queue_project();

-- qed-web claims and deletes rows (crates/qed-web/src/seo.rs, `send_changed_pages`), and queues
-- them through the triggers when it changes a project's or a theorem's visibility.
grant insert, update, delete on indexnow_queue to qed_web_access;
