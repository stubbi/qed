-- A final project counts for one learner only (docs/learn.md, What counts as solved). When the
-- course's final submission is solved, the site records the project's fingerprint with it:
-- SHA-256 over the sorted statement hashes of the plan's theorems. A later learner whose project
-- has the same fingerprint gets the outcome `same_project` instead. Additive: one column, one
-- index, and one more allowed outcome. Described for the site in docs/schema-changes.md.

-- Both checks are added `not valid`, so that neither scans its table under the `alter`'s ACCESS
-- EXCLUSIVE lock. Nothing is lost: every existing outcome passed the narrower check this one
-- replaces, and `project_sha256` is new, so it is null in every existing row. New and updated
-- rows are checked.
alter table learner_checks drop constraint learner_checks_outcome_check;
alter table learner_checks add constraint learner_checks_outcome_check
    check (outcome in ('solved', 'failed', 'changed', 'missing', 'sorry', 'axioms', 'warnings',
                       'forbidden', 'other_error', 'not_minimal', 'not_equivalent',
                       'plan_changed', 'same_project', 'fault')) not valid;

-- The fingerprint of the project a solved final submission judged; null for every other task
-- and for older rows.
alter table learner_solved add column project_sha256 text;
alter table learner_solved add constraint learner_solved_project_sha256_check
    check (project_sha256 ~ '^[0-9a-f]{64}$') not valid;

-- The lookup of an earlier learner's project with the same fingerprint. A plain build in the
-- migration's transaction, as in 0419: it holds SHARE on `learner_solved`, one row per solved
-- task, so writes wait for it briefly while reads go on.
create index learner_solved_project on learner_solved (course, task, project_sha256)
    where project_sha256 is not null;
