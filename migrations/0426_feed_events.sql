-- Indexes for the feed's events (crates/qed-core/src/read/feed.rs).

-- The projects of a GitHub owner, by the owner part of the repository key.
create index web_projects_repo_owner on projects (split_part(repo_key, '/', 2))
    where repo_key like 'github.com/%';

-- Every listed public result, newest first, with its project: New across QED steps from one
-- (time, project) pair to the next.
create index web_theorems_listed_public_new on theorems (first_verified_at desc, project_id desc)
    where status in ('verified', 'conditional') and visibility = 'public';

-- The QED runs of a build that have a verdict, newest first.
create index web_verifications_build_checked on verifications (build_id, finished_at desc, id desc)
    where runner = 'qed' and visibility = 'public' and result in ('pass', 'fail');

-- The follows of an account, newest first.
create index web_follows_identity_recent on follows (identity_id, created_at desc);
