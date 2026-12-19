-- Profile fields, avatars and follows by identity (ADR 0051).
alter table identities
    add column biography   text not null default '' check (length(biography) <= 160),
    add column affiliation text not null default '' check (length(affiliation) <= 100),
    add column location    text not null default '' check (length(location) <= 60),
    add column website     text check (website ~ '^https://' and length(website) <= 200),
    add column orcid       text check (orcid ~ '^\d{4}-\d{4}-\d{4}-\d{3}[\dX]$'),
    add column pinned      uuid[] not null default '{}' check (cardinality(pinned) <= 6);

create table avatars (
    id          uuid primary key default gen_random_uuid(),
    identity_id uuid unique references identities(id),
    github_id   text unique,
    source      text not null check (source in ('upload', 'github')),
    large       bytea not null check (length(large) <= 524288),
    small       bytea not null check (length(small) <= 131072),
    sha256      text not null,
    stored_at   timestamptz not null default now(),
    check (num_nonnulls(identity_id, github_id) = 1)
);

-- A follow points at the person, so a handle that changes hands does not move the followers.
alter table follows add column identity_id uuid references identities(id);
create index follows_identity on follows (identity_id);
update follows f set identity_id = i.id
    from identities i where i.handle = 'qed:' || f.handle;
update follows f set identity_id = c.identity_id
    from owner_claims c where f.identity_id is null and c.login = f.handle;

grant insert, update, delete on table avatars to qed_web_access;
grant update (identity_id) on table follows to qed_web_access;
