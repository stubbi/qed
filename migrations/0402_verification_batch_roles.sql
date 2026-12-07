-- The private pilot's row-lock and advisory-lock implementations do not
-- serialize across a rolling web deployment. Do not activate credentials
-- until every web replica and the issuing worker are on the new code.
lock table verification_client_tokens in share row exclusive mode;
do $$
begin
    if exists (
        select 1 from verification_client_tokens
        where revoked_at is null and expires_at > statement_timestamp()
    ) then
        raise exception 'revoke active verification pilot tokens before changing the admission lock; issue again only after all services run the new release';
    end if;
end
$$;
-- The site may enqueue and read private batch requests, but must not edit
-- verification client grants, credentials or immutable request rows.
grant insert on table verification_batches, verification_batch_items to qed_web_access;
