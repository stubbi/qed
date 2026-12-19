-- Profile settings (ADR 0051): a removed picture stays removed, and an account whose handle
-- became reserved can change it.
alter table identities add column avatar_removed_at timestamptz;

-- A rename moves the follows that point at the account to its new handle.
grant update (handle) on table follows to qed_web_access;
