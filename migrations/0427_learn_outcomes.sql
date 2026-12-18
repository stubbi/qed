-- Course checks judged by their requirements (qed_core::learn_rules::CODES). Widens the outcomes
-- a check may record and adds where the learner's lines end, so that Lean's messages and the
-- file's declarations can be placed inside or outside them. Existing rows stay valid: their
-- outcomes are among the new ones, and a null `region_end` means the region runs to the end of
-- the file, as a proof did.
-- Described for the site in docs/schema-changes.md.

alter table learner_checks drop constraint learner_checks_outcome_check;
alter table learner_checks add constraint learner_checks_outcome_check
    check (outcome in ('solved', 'failed', 'changed', 'missing', 'sorry', 'axioms', 'warnings',
                       'forbidden', 'other_error', 'not_minimal', 'not_equivalent',
                       'plan_changed', 'fault'));

-- The first line after the learner's region, counted from 1 like `proof_line`.
alter table learner_checks add column region_end int check (region_end >= proof_line);
