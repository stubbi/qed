-- Every project gets an address its pages live under (docs/superpowers/specs/
-- 2026-12-18-registry-ux-design.md, Addresses). The database sets it, so that every writer of
-- `projects` gives the same address. Additive: one column, two functions, a trigger and a unique
-- index. Described for the site in docs/schema-changes.md.

alter table projects add column address text;

-- The address a project's identity names, before another project may hold it. First match wins:
--
-- | Project | Address |
-- | --- | --- |
-- | `repo_key = 'github.com/{o}/{r}'` | `{o}/{r}` |
-- | `repo_key = 'github.com/{o}/{r}//{dir}'` | `{o}/{r}/{dir}` |
-- | another `repo_key` (`{host}/{path}`, maybe `//{dir}`), not `file:` | `src/{host}/{path}[/{dir}]` |
-- | no `repo_key`, owned by the identity `qed:{a}` | `{a}/{project}` |
-- | no `repo_key`, `repo_url` a github.com repository | `{o}/{r}`, lower case |
-- | anything else, `file:` keys included | `p/{slug}` |
--
-- `{project}` is the slug without the `~{a}.` that QED projects' slugs start with. GitHub keys are
-- lower case already (RepoId::parse folds them). Registered projects without a key (`mathlib`)
-- take the name of their GitHub repository from `repo_url`, folded the same way. An owner or
-- handle named `p` or `src` would read as QED's own prefix, so it takes the next rule that
-- applies: a repository of the GitHub owner `p` is `src/github.com/p/{r}`. A segment `-` (a
-- repository or directory named so) would read as the `/-/` of a project's own pages, so such a
-- project is `p/{slug}`.
create function project_address(repo_key text, slug text, owner_id uuid, repo_url text default null)
returns text language sql stable as $$
    with handle as (
        select substr(i.handle, 5) as a
        from identities i
        where i.id = project_address.owner_id and i.handle like 'qed:%'
          and lower(substr(i.handle, 5)) not in ('p', 'src')
    ),
    github as (
        select lower(m[1]) as o, lower(m[2]) as r
        from (select regexp_match(
                  regexp_replace(regexp_replace(project_address.repo_url, '/+$', ''), '\.git$', '', 'i'),
                  '^https://(?:www\.)?github\.com/([A-Za-z0-9-]+)/([A-Za-z0-9._-]+)$', 'i') as m) x
        where m is not null and lower(m[1]) not in ('p', 'src')
    )
    select case when '-' = any(string_to_array(c, '/')) then 'p/' || project_address.slug else c end
    from (select case
        when project_address.repo_key ~ '^github\.com/[^/]+/[^/]+(//.+)?$'
             and split_part(project_address.repo_key, '/', 2) not in ('p', 'src')
            then replace(substr(project_address.repo_key, length('github.com/') + 1), '//', '/')
        when project_address.repo_key is not null and project_address.repo_key not like 'file:%'
            then 'src/' || replace(project_address.repo_key, '//', '/')
        when project_address.repo_key is null and exists (select 1 from handle)
            then (select a || '/' ||
                         case when starts_with(project_address.slug, '~' || a || '.')
                              then substr(project_address.slug, length(a) + 3)
                              else project_address.slug end
                  from handle)
        when project_address.repo_key is null and exists (select 1 from github)
            then (select o || '/' || r from github)
        else 'p/' || project_address.slug
    end as c) candidate
$$;

-- Sets `address` when a project is written. An address another project holds already falls back
-- to `p/{slug}`, which is free because slugs are unique. Two writers that compute one address
-- take the same transaction lock first, so the second waits until the first commits. Its check
-- then runs in a new snapshot (read committed), sees the first row and falls back, instead of
-- failing on the unique index. `p/{slug}` needs neither lock nor check: the unique slug guards it.
create function projects_set_address() returns trigger language plpgsql as $$
declare
    a text := project_address(new.repo_key, new.slug, new.owner_id, new.repo_url);
begin
    if a <> 'p/' || new.slug then
        perform pg_advisory_xact_lock(hashtextextended('qed:project-address:' || a, 0));
        if exists (select 1 from projects where address = a and id <> new.id) then
            a := 'p/' || new.slug;
        end if;
    end if;
    new.address := a;
    return new;
end $$;

-- Both resolve names in this schema only, whoever calls them.
do $$
declare s text := current_schema();
begin
    execute format('alter function %I.project_address(text,text,uuid,text) set search_path to pg_catalog,%I,pg_temp', s, s);
    execute format('alter function %I.projects_set_address() set search_path to pg_catalog,%I,pg_temp', s, s);
end $$;

create trigger projects_address before insert or update of repo_key, slug, owner_id, repo_url
    on projects for each row execute function projects_set_address();

-- Backfill, in one statement with the trigger off: the `alter table` above holds the table's
-- exclusive lock, so no writer can race it, and a per-row trigger would take one advisory lock
-- per project until commit. Of the projects that name one address, the first in this order keeps
-- it: repositories (so that a GitHub owner holds its address against a QED project of the same
-- name, ADR 0013), then registered projects, then the projects of accounts; each group oldest
-- first, then by id. The others get `p/{slug}`.
alter table projects disable trigger projects_address;
update projects p
set address = case when r.n = 1 then r.a else 'p/' || p.slug end
from (
    select id, a, row_number() over (
               partition by a
               order by case when repo_key is not null then 0
                             when owner_id is null then 1
                             else 2 end,
                        created_at, id) as n
    from (select id, repo_key, owner_id, created_at,
                 project_address(repo_key, slug, owner_id, repo_url) as a
          from projects) c
) r
where r.id = p.id;
alter table projects enable trigger projects_address;

-- Constraints, built right after the backfill, so that the index is made once over the final
-- values.
alter table projects alter column address set not null;
create unique index projects_address on projects (address);
