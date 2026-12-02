-- Engine, version 4: a project's identity is its repository (docs/decisions/0004-project-names.md).
-- Additive: one column and one index. Described for the site in docs/schema-changes.md.

-- `github.com/owner/repo`, as qed_core::project::RepoId::key writes it. A repository has at most
-- one project. Projects without a repository have none.
alter table projects add column repo_key text;
create unique index projects_repo_key on projects (repo_key) where repo_key is not null;

-- Projects made before this migration, from GitHub URLs, keyed as RepoId keys them: trailing
-- slashes and one `.git` removed, owner and repository in lower case. When two projects have one
-- repository, the older keeps it; the other stays without a key and is never chosen for it.
update projects p
set repo_key = k.key
from (
    select distinct on (key) id, key
    from (
        select id, created_at, 'github.com/' || lower(m[1]) || '/' || lower(m[2]) as key
        from projects
        cross join lateral regexp_match(
            regexp_replace(regexp_replace(repo_url, '/+$', ''), '\.git$', ''),
            '^https://github\.com/([A-Za-z0-9-]+)/([A-Za-z0-9._-]+)$'
        ) as m
        where m is not null
    ) s
    order by key, created_at, id
) k
where p.id = k.id;
