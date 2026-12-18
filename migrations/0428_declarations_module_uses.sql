-- What a declaration of a native run reaches through the run's own module: every constant
-- followed through the constants the module adds, auxiliary and unlisted ones included, and the
-- constants of other modules where the walk stops (qed-verify `Listed::module_uses`). The course
-- on /learn reads it to see past helpers QED does not list. Null for older verifications and for
-- runs that are not native. Additive. Described for the site in docs/schema-changes.md.
alter table declarations add column module_uses text[];
