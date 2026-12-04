-- Jobs and historical verifications name the candidate inputs they ran.
alter table candidates add column input_generation bigint not null default 0;
alter table verifications add column candidate_input_generation bigint not null default 0;

create function advance_candidate_input_generation() returns trigger language plpgsql as $$
begin
    new.input_generation := old.input_generation + 1;
    return new;
end;
$$;

create trigger candidate_input_changed before update of payload on candidates
    for each row when (old.payload is distinct from new.payload)
    execute function advance_candidate_input_generation();

create index verifications_candidate_input_pass
    on verifications (candidate_id, candidate_input_generation, finished_at desc)
    where result = 'pass' and runner = 'qed' and environment_id is not null;
