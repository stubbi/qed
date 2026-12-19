-- IndexNow (AGENTS.md, Search and agents): qed-web tells search engines about theorem pages whose
-- status or last verification changed. `changed_at` moves with either; `indexnow_cursor` holds the
-- last page sent, so a restart resumes where the sender stopped.
alter table theorems add column changed_at timestamptz;

create function theorems_changed_at() returns trigger
language plpgsql as $$
begin
    if tg_op = 'INSERT'
        or new.status is distinct from old.status
        or new.last_verified_at is distinct from old.last_verified_at then
        new.changed_at := clock_timestamp();
    end if;
    return new;
end
$$;

create trigger theorems_changed_at
    before insert or update on theorems
    for each row execute function theorems_changed_at();

-- Pages that were listed once. The first round sends all of them.
update theorems set changed_at = coalesce(last_verified_at, first_verified_at)
    where first_verified_at is not null;

create index theorems_changed on theorems (changed_at, id) where first_verified_at is not null;

create table indexnow_cursor (
    one        boolean primary key default true check (one),
    changed_at timestamptz not null,
    theorem_id uuid not null
);
insert into indexnow_cursor (changed_at, theorem_id)
    values ('-infinity', '00000000-0000-0000-0000-000000000000');

-- qed-web sends the rounds (crates/qed-web/src/seo.rs, `send_changed_pages`).
grant update on indexnow_cursor to qed_web_access;
