-- Module records: compiled Lean modules that a QED run built and every counted kernel of that run
-- replayed, found by a key over what went into the build (docs/decisions/0023-reusable-modules.md).
-- Additive: one new table. The compiled bytes are in the blob store under compiled_sha256.
--
-- A row is evidence derived from a sealed verification: the worker appends it once the
-- verification is recorded, and nobody but the owner changes or removes it.
-- An internal index digest, not a module key. Ordered JSON of a concrete text[] is
-- deterministic; UTF-8 fixes its encoding. The original array is always compared too.
create function module_imports_digest(text[]) returns bytea
    language sql immutable strict parallel safe
    return sha256(convert_to(array_to_json($1)::text, 'UTF8'));

create table module_records (
    key                 text not null check (key ~ '^[0-9a-f]{64}$'),
    environment_id      text not null references environments(id),
    -- The environment's library image by digest, or '' when it has none.
    environment_image   text not null default '' check (length(environment_image) <= 512),
    module              text not null check (length(module) between 1 and 512),
    source_sha256       text not null check (source_sha256 ~ '^[0-9a-f]{64}$'),
    lean_sha256         text not null check (lean_sha256 ~ '^[0-9a-f]{64}$'),
    -- The compiled SHA-256 of each module the run sealed before this one, in build order.
    imports             text[] not null default '{}' check (cardinality(imports) <= 64),
    imports_digest      bytea generated always as (module_imports_digest(imports)) stored,
    compiled_sha256     text not null check (compiled_sha256 ~ '^[0-9a-f]{64}$'),
    compiled_bytes      bigint not null check (compiled_bytes between 1 and 67108864),
    -- The verification whose build step compiled it, and that step's name.
    verification_id     uuid not null references verifications(id),
    attestation_sha256  text not null check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    step                text not null,
    -- kernels_accepted: the kernels that accepted the run's modules meet the listing rule's
    -- kernel count; unchecked: they took a library as given or were too few
    -- (crates/qed-core/src/module.rs, `status`). Says nothing of axioms or sorry.
    status              text not null check (status in ('kernels_accepted', 'unchecked')),
    -- A private verification's record is seen only by the identity that requested it.
    visibility          text not null check (visibility in ('public', 'private')),
    owner_id            uuid references identities(id),
    created_at          timestamptz not null default now(),
    check ((visibility = 'public') = (owner_id is null))
);

-- One public record per key (no owner), and one private record per key and owner: the first one
-- recorded stays. A lookup by key reads this index's rows of that key.
create unique index module_records_key on module_records (key, owner_id) nulls not distinct;
-- POST /api/v1/modules/find: look up the inputs within the public or requester's ownership
-- range, newest first, regardless of how many other clients compiled the same module.
create index module_records_public_inputs on module_records
    (environment_id, source_sha256, module, imports_digest, created_at desc) where owner_id is null;
create index module_records_private_inputs on module_records
    (owner_id, environment_id, source_sha256, module, imports_digest, created_at desc)
    where owner_id is not null;
-- Rebuild diagnostics seek to distinct differing digests without scanning identical owners.
create index module_records_compiled on module_records (key, compiled_sha256);
create index module_records_verification on module_records (verification_id);

-- The worker appends; it never changes or removes a record (0401_access_roles.sql gave it every
-- verb on later tables by default).
revoke update, delete on module_records from qed_worker_access;
