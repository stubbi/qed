-- The site may enqueue and read private batch requests, but must not edit
-- verification client grants, credentials or immutable request rows.
grant insert on table verification_batches, verification_batch_items to qed_web_access;
