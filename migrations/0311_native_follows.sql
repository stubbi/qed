-- Following (docs/decisions/0013-accounts-and-attribution.md). Additive: one new table.
-- Described for the site in docs/schema-changes.md.

-- An account follows a page at /@handle: another account, or a GitHub owner QED lists. `handle` is
-- in lower case. Home shows the new results of what an account follows.
create table follows (
    follower_id  uuid not null references identities(id),
    handle       text not null check (handle = lower(handle) and handle ~ '^[a-z0-9-]{1,39}$'),
    created_at   timestamptz not null default now(),
    primary key (follower_id, handle)
);
create index follows_handle on follows (handle);
