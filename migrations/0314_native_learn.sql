-- The course on /learn (docs/learn.md). Additive: new tables and one identity.
-- Described for the site in docs/schema-changes.md.

-- Someone taking a course: an account, or a browser that has not signed in, known by the SHA-256
-- of a random secret in its cookie. Signing in moves a browser's progress to the account.
create table learners (
    id            uuid primary key default gen_random_uuid(),
    account_id    uuid unique references identities(id),
    guest_sha256  text unique check (length(guest_sha256) = 64),
    created_at    timestamptz not null default now(),
    seen_at       timestamptz not null default now(),
    check ((account_id is null) <> (guest_sha256 is null))
);

-- An episode a learner marked as watched, or watched to the end in the page's player.
create table learner_episodes (
    learner_id  uuid not null references learners(id) on delete cascade,
    course      text not null,
    episode     text not null,
    watched_at  timestamptz not null default now(),
    primary key (learner_id, course, episode)
);

-- A proof a learner sent. QED checks the file as a private native draft owned by the course's
-- identity, so identical files share one verification. `reference_id` is the draft of the same
-- file with `sorry` as the proof: the theorem it declares has the task's statement, and the
-- learner's must have the same exported type. `statement_sha256` names the task's text (preamble
-- and statement), so a task changed later is solved again. `proof_line` is the file's line where
-- the learner's text starts, to point at their own lines in Lean's messages.
create table learner_checks (
    id                uuid primary key default gen_random_uuid(),
    learner_id        uuid not null references learners(id) on delete cascade,
    course            text not null,
    task              text not null,
    theorem           text not null,
    statement_sha256  text not null check (length(statement_sha256) = 64),
    candidate_id      uuid not null references candidates(id),
    reference_id      uuid not null references candidates(id),
    proof_line        int not null check (proof_line > 0),
    created_at        timestamptz not null default now(),
    -- Set once the verification finished. Only `solved` counts.
    outcome           text check (outcome in ('solved', 'sorry', 'axioms', 'changed', 'failed', 'missing', 'fault')),
    verification_id   uuid references verifications(id),
    detail            text,
    settled_at        timestamptz
);
create index learner_checks_learner on learner_checks (learner_id, course, created_at desc);
create index learner_checks_open on learner_checks (learner_id) where settled_at is null;

-- A task a learner solved: the first check of each version of the task that QED verified with
-- the task's statement and Lean's standard axioms.
create table learner_solved (
    learner_id        uuid not null references learners(id) on delete cascade,
    course            text not null,
    task              text not null,
    statement_sha256  text not null,
    check_id          uuid not null references learner_checks(id),
    solved_at         timestamptz not null,
    primary key (learner_id, course, task, statement_sha256)
);

-- A module quiz a learner passed: every question answered right in one go.
create table learner_quizzes (
    learner_id  uuid not null references learners(id) on delete cascade,
    course      text not null,
    module      text not null,
    passed_at   timestamptz not null default now(),
    primary key (learner_id, course, module)
);

-- A certificate QED issued to an account: for the course (`part` = 'course') or for an optional
-- module (its ID), shown as a badge on the profile. `tasks` records each solved task with the
-- log entry of its verification. `ai_use` is the holder's own statement, which QED cannot
-- check: 'none', 'some', or null when they chose not to say. Never deleted; a revoked one says so.
create table certificates (
    id           text primary key check (id ~ '^[0-9A-HJKMNP-TV-Z]{8}$'),
    account_id   uuid not null references identities(id),
    course       text not null,
    part         text not null,
    holder       text not null check (length(holder) between 1 and 120),
    solved       int not null check (solved > 0),
    total        int not null check (total >= solved),
    tasks        jsonb not null,
    ai_use       text check (ai_use in ('none', 'some')),
    shown        boolean not null default true,
    -- The Lean release every listed task was checked with.
    toolchain    text not null,
    issued_at    timestamptz not null default now(),
    revoked_at   timestamptz,
    unique (account_id, course, part)
);
create index certificates_account on certificates (account_id) where revoked_at is null;

-- The identity that owns the course's private drafts. Its handle is not a `qed:` account, so
-- nobody can sign in as it or take its name.
insert into identities (kind, handle, display_name)
values ('agent', 'agent:qed-learn', 'QED course checks')
on conflict (handle) do nothing;
