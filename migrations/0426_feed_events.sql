-- Indexes for the feed's events (crates/qed-core/src/read/feed.rs).

-- The projects of a GitHub owner, by the owner part of the repository key.
create index web_projects_repo_owner on projects (split_part(repo_key, '/', 2))
    where repo_key like 'github.com/%';

-- Every listed public result, newest first, with its project: New across QED steps from one
-- (time, project) pair to the next.
create index web_theorems_listed_public_new on theorems (first_verified_at desc, project_id desc)
    where status in ('verified', 'conditional') and visibility = 'public';

-- A project's listed public results, newest first: its days, the count of one day, and whether
-- it had results before a run started, each read within the project.
create index web_theorems_project_listed_new
    on theorems (project_id, first_verified_at desc nulls last, id desc)
    where status in ('verified', 'conditional') and visibility = 'public';

-- The follows of an account, newest first.
create index web_follows_identity_recent on follows (identity_id, created_at desc);
