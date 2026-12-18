-- A certificate's record of how the work happened (docs/learn.md, Certificates): when the
-- holder solved their first and last task, how many checks they ran on the certificate's path,
-- how many of its Lean tasks passed on the first check, and which check submitted their final
-- project. Computed from the learner's own rows when the certificate is issued and stored with
-- it, so that its page does not change afterwards. Null on certificates issued before this
-- migration; their page shows no record. Additive: one column and its check.
-- Described for the site in docs/schema-changes.md.

alter table certificates add column record jsonb;

-- Added `not valid`, so that it does not scan the table under the `alter`'s lock. The column is
-- new, so every existing row holds null.
alter table certificates add constraint certificates_record_check
    check (record is null or jsonb_typeof(record) = 'object') not valid;
