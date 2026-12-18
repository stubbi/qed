-- Course tasks of four kinds: a Lean proof with requirements, questions, a registry entry and a
-- pull request (docs/learn.md). Additive: existing rows stay valid. Every `learner_checks` row so
-- far is a proof check with a reference and no requirements.
-- Described for the site in docs/schema-changes.md.

-- A Lean check no longer needs a reference file. A task with requirements is judged on the
-- learner's own file: `expect` lists the declarations the task asks for, `requirements` is the
-- snapshot that was judged (a later edit of the task does not change an old check), and
-- `region_sha256` names the part of the file the learner wrote, so identical answers share a
-- result.
alter table learner_checks
    alter column reference_id drop not null,
    add column expect         text[],
    add column requirements   jsonb not null default '{}',
    add column region_sha256  text;
-- Added `not valid`, as every check in the course migrations is, so that no check scans its
-- table under the `alter`'s ACCESS EXCLUSIVE lock. The column is new, so every existing row is
-- null and passes; new rows are checked.
alter table learner_checks add constraint learner_checks_region_sha256_check
    check (length(region_sha256) = 64) not valid;

-- A question task a learner answered right. The answers themselves are not kept: the page
-- grades them and stores only that the task, in this version of its text, is done.
create table learner_answers (
    learner_id    uuid not null references learners(id) on delete cascade,
    course        text not null,
    task          text not null,
    task_sha256   text not null check (length(task_sha256) = 64),
    answered_at   timestamptz not null default now(),
    primary key (learner_id, course, task, task_sha256)
);

-- A registry or pull request task a learner sent. `subject` is the entry or the pull request
-- URL, `answers` what the learner said about it. The finding settles when QED has looked: `solved`
-- or `wrong` are final, `waiting` means the thing is not ready yet (for example a verification
-- still running) and is looked at again. `verification_id` is the run behind it, when there is one.
create table learner_findings (
    id               uuid primary key default gen_random_uuid(),
    learner_id       uuid not null references learners(id) on delete cascade,
    course           text not null,
    task             text not null,
    task_sha256      text not null check (length(task_sha256) = 64),
    kind             text not null check (kind in ('registry', 'pull_request')),
    subject          text not null,
    answers          jsonb not null default '{}',
    state            text not null default 'pending'
                     check (state in ('pending', 'solved', 'wrong', 'waiting')),
    detail           text,
    verification_id  uuid references verifications(id),
    created_at       timestamptz not null default now(),
    settled_at       timestamptz
);
create index learner_findings_learner on learner_findings (learner_id, course, created_at desc);
create index learner_findings_open on learner_findings (created_at)
    where state in ('pending', 'waiting');

-- The site writes both tables (crates/qed-core/src/db/roles.rs lists every table it writes).
grant insert, update on learner_answers, learner_findings to qed_web_access;
