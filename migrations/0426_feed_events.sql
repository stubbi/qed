-- Indexes for the feed's events (crates/qed-core/src/read/feed.rs).

-- The projects of a GitHub owner, by the owner part of the repository key.
create index web_projects_repo_owner on projects (split_part(repo_key, '/', 2))
    where repo_key like 'github.com/%';

-- The pair candidates of a project, for the runs that checked it again.
create index web_candidates_project on candidates (project_id) where project_id is not null;

-- The results a run took off the list: few, since a listed result is the usual case.
create index web_theorems_unlisted_verification on theorems (latest_verification_id)
    where status not in ('verified', 'conditional');

-- The follows of an account, newest first.
create index web_follows_identity_recent on follows (identity_id, created_at desc);
