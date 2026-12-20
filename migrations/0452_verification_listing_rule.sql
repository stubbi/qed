-- Whether a passing run's counted kernels meet the listing rule (crates/qed-core/src/listing.rs):
-- a declaration with only the standard axioms would list from it as verified. False for a run
-- that took its library's compiled modules as given with no basis QED accepts (ADR 0021, ADR 0048,
-- ADR 0058), for a private research dependency trial, for too few kernel families, and for a run
-- that did not pass. The worker sets it once, when it records the run, from the counted kernels
-- that judge the run's declarations, so it never differs from what the listing shows. It is not a
-- verdict and nothing updates it. Older rows keep null, and a project-version DOI never rests on
-- one (docs/dois.md): a DOI is permanent, so such a version waits for a new run.
alter table verifications add column kernels_meet_listing_rule boolean;

-- The runs a project-version DOI can rest on (docs/dois.md). The DOI sweep reads this index, so a
-- build whose runs list nothing costs it no work, however many there are.
create index verifications_listing_build_runs on verifications (build_id)
    where result = 'pass' and runner = 'qed' and visibility = 'public' and build_id is not null
      and kernels_meet_listing_rule;
