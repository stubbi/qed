-- Discussions on results (docs/decisions/0013-accounts-and-attribution.md). Additive: new tables.
-- Described for the site in docs/schema-changes.md. A discussion never changes a verdict.

create table discussions (
    id          bigint generated always as identity primary key,
    theorem_id  uuid not null references theorems(id),
    author_id   uuid not null references identities(id),
    title       text not null check (length(title) between 1 and 140),
    created_at  timestamptz not null default now(),
    updated_at  timestamptz not null default now()
);
create index discussions_theorem on discussions (theorem_id, updated_at desc);

create table discussion_comments (
    id             bigint generated always as identity primary key,
    discussion_id  bigint not null references discussions(id),
    author_id      uuid not null references identities(id),
    body           text not null check (length(body) between 1 and 10000),
    created_at     timestamptz not null default now()
);
create index discussion_comments_discussion on discussion_comments (discussion_id, id);
create index discussion_comments_author on discussion_comments (author_id, created_at desc);
