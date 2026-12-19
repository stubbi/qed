-- An index for project pages (crates/qed-core/src/read/registry.rs, `repository_projects`).

-- The Lake projects of one repository: the part of the key before `//{dir}`.
create index web_projects_repository on projects (split_part(repo_key, '//', 1))
    where repo_key is not null;
