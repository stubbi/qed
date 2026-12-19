-- An index and a projection for project pages (crates/qed-core/src/read/registry.rs,
-- `repository_projects`; crates/qed-core/src/read/verifications.rs, `of_project`).
--
-- Plain builds in the migration's transaction, as in 0419: `create index concurrently` waits for
-- every transaction with an older snapshot, and a second `qed-worker migrate` waiting for the
-- migrator's advisory lock is one, so the two would deadlock. The index holds SHARE on
-- `projects`, a table of thousands of rows, for a moment. Creating the trigger locks
-- `verifications` against writes until the migration commits, so a run recorded meanwhile waits
-- and then passes through the trigger. The backfill reads each QED run once and changes none.

-- The Lake projects of one repository: the part of the key before `//{dir}`.
create index web_projects_repository on projects (split_part(repo_key, '//', 1))
    where repo_key is not null;

-- Each QED run under the project it checked: its build's project, else its candidate's. A
-- project's list of runs reads one page of `web_project_runs_recent`, however many builds and
-- candidates the project has. A run's build, candidate and runner never change after it is
-- recorded, so its row is written once, by the trigger. Visibility can change, so the list reads
-- it from the run, its build and its candidate.
create table web_project_runs (
    verification_id uuid primary key references verifications (id),
    project_id uuid not null references projects (id),
    finished_at timestamptz not null
);
create index web_project_runs_recent
    on web_project_runs (project_id, finished_at desc, verification_id desc);

create function web_project_runs_add() returns trigger language plpgsql as $$
declare
    pid uuid;
begin
    if new.runner <> 'qed' then
        return null;
    end if;
    if new.build_id is not null then
        select b.project_id into pid from builds b where b.id = new.build_id;
    elsif new.candidate_id is not null then
        select c.project_id into pid from candidates c where c.id = new.candidate_id;
    end if;
    if pid is not null then
        insert into web_project_runs (verification_id, project_id, finished_at)
        values (new.id, pid, new.finished_at);
    end if;
    return null;
end; $$;
-- It runs as the role that records a run (the worker): it resolves names in this schema only.
do $$
declare s text := current_schema();
begin
    execute format('alter function %I.web_project_runs_add() set search_path to pg_catalog,%I,pg_temp', s, s);
end $$;
create trigger web_project_runs_add after insert on verifications
    for each row execute function web_project_runs_add();

insert into web_project_runs (verification_id, project_id, finished_at)
select v.id, coalesce(b.project_id, c.project_id), v.finished_at
from verifications v
left join builds b on b.id = v.build_id
left join candidates c on c.id = v.candidate_id and v.build_id is null
where v.runner = 'qed' and coalesce(b.project_id, c.project_id) is not null;
