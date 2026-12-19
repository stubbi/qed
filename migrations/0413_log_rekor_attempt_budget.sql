-- A reservation is durable before the signer makes one logical Rekor submit.
-- Failed, interrupted and duplicate attempts still spend the rolling budget.
create table log_rekor_attempts (
    id bigint generated always as identity primary key,
    head_seq bigint not null references log_heads(seq),
    attempted_at timestamptz not null default clock_timestamp()
);
create index log_rekor_attempts_time on log_rekor_attempts(attempted_at);
revoke all on log_rekor_attempts from public,qed_web_access,qed_worker_access,qed_signer_access;
revoke all on sequence log_rekor_attempts_id_seq from public,qed_web_access,qed_worker_access,qed_signer_access;
grant select on log_rekor_attempts to qed_signer_access;

-- Serialize count and insert across all database sessions. The volatile function
-- reads current committed rows after the lock; a stale repeatable-read snapshot
-- must not reserve. Use the exact table identity to scope the lock to this DB schema.
create function log_rekor_reserve_attempt(p_seq bigint)
returns table(allowed boolean,recent_attempts bigint)
language plpgsql volatile security definer as $$
declare v_now timestamptz; v_recent bigint;
begin
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'Rekor attempt reservation requires read committed';
    end if;
    perform pg_advisory_xact_lock(hashtextextended('qed.rekor-attempt/v1:' || ('log_rekor_attempts'::regclass)::oid::text,0));
    if not exists (
        select 1 from log_heads h where h.seq=p_seq and not exists (
            select 1 from log_head_anchors a where a.seq=h.seq and a.service='rekor'
        )
    ) then
        raise exception 'Rekor attempt requires an unanchored signed head';
    end if;
    v_now:=clock_timestamp();
    -- Include the exact boundary and future timestamps after a clock regression.
    -- At most twelve rows are needed to establish refusal.
    select count(*) into v_recent from (
        select 1 from log_rekor_attempts where attempted_at >= v_now - interval '1 hour' limit 12
    ) recent;
    if v_recent >= 12 then
        return query select false,v_recent;
        return;
    end if;
    insert into log_rekor_attempts(head_seq,attempted_at) values(p_seq,v_now);
    return query select true,v_recent+1;
end $$;

do $$
declare s text:=current_schema(); f text:='log_rekor_reserve_attempt(bigint)';
begin
    execute format('alter function %I.%s set search_path to pg_catalog,%I,pg_temp',s,f,s);
    execute format('alter function %I.%s set lock_timeout to ''2s''',s,f);
    execute format('revoke all on function %I.%s from public,qed_web_access,qed_worker_access',s,f);
    execute format('grant execute on function %I.%s to qed_signer_access',s,f);
end $$;
