-- Registry entries and registry modules (docs/decisions/0056-check-submitted-declarations.md,
-- decision 6; docs/verification.md, "Registry entries"). Additive: twelve new tables, nothing
-- else changes. No row is written while QED_EXPORT_CHECKS names no environment, and it names none
-- until ADR 0056's qualification gate passes.
--
-- Every table here is evidence derived from sealed verifications: the worker appends rows and
-- never changes or removes one; the site only reads. Re-checks and the trusted checks of a later
-- verifier are new rows. Whether a module counts in an environment is computed from these rows
-- and the active defect records when it is asked (qed_core::registry_entries::counting), never
-- stored, so nothing here is updated when a record arrives or is withdrawn.
--
-- Safe on the live database: the tables are new and empty, so their indexes build at once. The
-- foreign keys take a brief SHARE ROW EXCLUSIVE lock on environments, identities and verifications
-- until the migration commits, which is milliseconds; lock_timeout makes the migration fail and be
-- retried rather than queue writes to those tables behind a long transaction.
set local lock_timeout = '2s';

-- A namespace belongs to one account, whose name is its first part (`lefttosolve/pr-5812`). In
-- each scope it binds each Lean module name once, to one registry module, and each declaration
-- name and display name once, to one entry, for good.
create table registry_namespaces (
    id          bigint generated always as identity primary key,
    name        text not null unique check (length(name) between 4 and 255),
    owner_id    uuid not null references identities(id),
    created_at  timestamptz not null default now()
);

-- A run's entries, as one module later submissions import by hash (`qed.registry-module/v1`).
-- A module is once per scope: a public one (scope_owner null), and one per owner for private ones.
-- Its own sizes and its closure's sums are what decision 1's closure limit reads at intake; the
-- closure itself is in registry_module_closure, so no reader recurses through imports.
create table registry_modules (
    id                    bigint generated always as identity primary key,
    module_sha256         text not null check (module_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id        text not null references environments(id),
    -- The pinned library image, taken as given (ADR 0058), whose name table is keyed on it alone.
    -- Under module_sha256, from the sealed run's attestation.
    image_digest          text not null check (length(image_digest) between 1 and 512),
    lean_module           text not null check (length(lean_module) between 1 and 512),
    -- The header's imports in order: {"library": "<module>"} or {"registry": "<module_sha256>"}.
    imports               jsonb not null check (jsonb_typeof(imports) = 'array'),
    namespace_id          bigint not null references registry_namespaces(id),
    owner_id              uuid not null references identities(id),
    visibility            text not null check (visibility in ('public', 'private')),
    scope_owner           uuid generated always as
                              (case when visibility = 'private' then owner_id end) stored,
    own_bytes             bigint not null check (own_bytes > 0),
    own_lines             bigint not null check (own_lines >= 0),
    own_declarations      bigint not null check (own_declarations > 0),
    -- The module and every module of its closure together.
    closure_bytes         bigint not null check (closure_bytes >= own_bytes),
    closure_lines         bigint not null check (closure_lines >= own_lines),
    closure_declarations  bigint not null check (closure_declarations >= own_declarations),
    -- Modules of its closure, itself not counted.
    closure_modules       integer not null check (closure_modules >= 0),
    -- The longest chain of registry imports below it: importers come later in import order.
    depth                 integer not null check (depth >= 0),
    verification_id       uuid not null references verifications(id),
    attestation_sha256    text not null check (attestation_sha256 ~ '^[0-9a-f]{64}$'),
    created_at            timestamptz not null default now()
);
-- A lookup probes one scope at a time on this index, so another owner's private module of the same
-- hash is never read (ADR 0025, decision 3).
create unique index registry_modules_key on registry_modules (module_sha256, scope_owner)
    nulls not distinct;
create index registry_modules_verification on registry_modules (verification_id);

-- Every module of a module's transitive registry closure, itself not included. Written once, from
-- its imports' rows, when the module is recorded; at most the closure limit's modules.
create table registry_module_closure (
    module_id  bigint not null references registry_modules(id),
    member_id  bigint not null references registry_modules(id),
    primary key (module_id, member_id)
);
-- Everything whose closure holds a module, for the cascade when it stops counting.
create index registry_module_closure_member on registry_module_closure (member_id, module_id);

-- One Lean declaration that every counted kernel of a run accepted: a definition, theorem or
-- opaque, or an inductive block. Once per scope: entry_sha256 (`qed.entry/v1`, which covers every
-- column here) and scope_owner are its key and scope. A module lists it in
-- registry_module_entries; a later run of the same scope that repeats it lists the same row, so
-- an entry belongs to every module that lists it.
create table registry_entries (
    id              bigint generated always as identity primary key,
    entry_sha256    text not null check (entry_sha256 ~ '^[0-9a-f]{64}$'),
    scope_owner     uuid references identities(id),
    environment_id  text not null references environments(id),
    kind            text not null check (kind in ('definition', 'theorem', 'opaque', 'inductive')),
    levels          text[] not null,
    -- The canonical form's version, its lines and their SHA-256.
    form            text not null check (length(form) between 1 and 512),
    lines           text not null check (length(lines) > 0),
    lines_sha256    text not null check (lines_sha256 ~ '^[0-9a-f]{64}$'),
    -- The key of each entry it refers to.
    entry_refs      text[] not null,
    closure_sha256  text not null check (closure_sha256 ~ '^[0-9a-f]{64}$'),
    axioms          text[] not null,
    -- A theorem from a challenge's `statements` whose value is sorry: a target, never a dependency.
    statement       boolean not null,
    -- A theorem the same as a library theorem of its name (decision 2).
    copy            boolean not null,
    check (not statement or kind = 'theorem'),
    check (not copy or kind = 'theorem')
);
create unique index registry_entries_key on registry_entries (entry_sha256, scope_owner)
    nulls not distinct;

-- The entries of a module, in the run's order. An entry of the same scope may be in many modules.
create table registry_module_entries (
    module_id  bigint not null references registry_modules(id),
    position   integer not null check (position >= 0),
    entry_id   bigint not null references registry_entries(id),
    primary key (module_id, position),
    unique (module_id, entry_id)
);
create index registry_module_entries_entry on registry_module_entries (entry_id, module_id);

-- Each name an entry adds, with the hashes the reader compares a client's types with.
create table registry_constants (
    entry_id          bigint not null references registry_entries(id),
    position          integer not null check (position >= 0),
    name              text not null check (length(name) between 1 and 4096),
    kind              text not null check (kind in ('definition', 'theorem', 'opaque', 'inductive',
                                                    'constructor', 'recursor')),
    type_sha256       text not null check (type_sha256 ~ '^[0-9a-f]{64}$'),
    value_sha256      text check (value_sha256 ~ '^[0-9a-f]{64}$'),
    statement_sha256  text check (statement_sha256 ~ '^[0-9a-f]{64}$'),
    primary key (entry_id, position)
);

-- Each library constant an entry names, by module, name and closure_sha256: what a successor
-- whose image differs compares (decision 6).
create table registry_library_refs (
    entry_id        bigint not null references registry_entries(id),
    module          text not null check (length(module) between 1 and 512),
    name            text not null check (length(name) between 1 and 4096),
    closure_sha256  text not null check (closure_sha256 ~ '^[0-9a-f]{64}$'),
    primary key (entry_id, name)
);

-- What a namespace binds: a Lean module name to a module, or a declaration name to an entry's
-- constant. A name binds once, for good, whatever the scope, so a later public binding never
-- changes what a private one resolves to; scope_owner is the module's, and is null or the
-- namespace's owner. A lookup reads the name's one row on registry_bindings_key and checks its
-- scope. A declaration's display name (the name without a private prefix, as Lean prints it) is
-- bound once too, so no two entries of a namespace print alike.
create table registry_bindings (
    namespace_id  bigint not null references registry_namespaces(id),
    kind          text not null check (kind in ('module', 'constant')),
    name          text not null check (length(name) between 1 and 4096),
    display_name  text not null check (length(display_name) between 1 and 4096),
    module_id     bigint not null references registry_modules(id),
    entry_id      bigint references registry_entries(id),
    position      integer,
    scope_owner   uuid,
    created_at    timestamptz not null default now(),
    check ((kind = 'module') = (entry_id is null)),
    check ((entry_id is null) = (position is null))
);
create unique index registry_bindings_key on registry_bindings (namespace_id, kind, name);
-- Only for uniqueness: it leads with display_name, so a lookup by name never reads it.
create unique index registry_bindings_display on registry_bindings
    (display_name, namespace_id, kind);

-- Each run that checked a module: the runs that recorded it (`made`: the first, and any later run
-- of the same module, in its environment and image, in another namespace), and re-checks in later
-- links of its environment's chain (`recheck`), with the counted kernels' results. Counting reads
-- these with the active defect records; a run's module is found through its `made` check.
create table registry_checks (
    id               bigint generated always as identity primary key,
    module_id        bigint not null references registry_modules(id),
    verification_id  uuid not null references verifications(id),
    kind             text not null check (kind in ('made', 'recheck')),
    environment_id   text not null references environments(id),
    image_digest     text not null check (length(image_digest) between 1 and 512),
    verifier_sha256  text not null check (verifier_sha256 ~ '^[0-9a-f]{64}$'),
    recorded_at      timestamptz not null default now(),
    -- A run checks one module: its kernel steps name it (qed_core::registry_entries::RunFacts).
    unique (verification_id)
);
create index registry_checks_module on registry_checks (module_id);
-- A defect record names verifiers, images, environments, binaries and kernel builds: the modules
-- it touches are found from these (registry_entries::touched_by).
create index registry_checks_verifier on registry_checks (verifier_sha256);
create index registry_checks_image on registry_checks (image_digest);
create index registry_checks_environment on registry_checks (environment_id);

create table registry_check_kernels (
    check_id             bigint not null references registry_checks(id),
    kernel               text not null check (length(kernel) between 1 and 128),
    binary_sha256        text not null check (binary_sha256 ~ '^[0-9a-f]{64}$'),
    kernel_build_sha256  text not null check (kernel_build_sha256 ~ '^[0-9a-f]{64}$'),
    -- The kernel's export parser, by source commit and path (decision 5, rule 2).
    parser               text not null check (length(parser) between 1 and 512),
    verdict              text not null check (verdict in ('accepted', 'rejected')),
    cpu_ms               bigint not null check (cpu_ms >= 0),
    primary key (check_id, kernel)
);
create index registry_check_kernels_binary on registry_check_kernels (binary_sha256);
create index registry_check_kernels_build on registry_check_kernels (kernel_build_sha256);

-- The trusted checks of decisions 2 to 4, run over a module from stored data and without a
-- kernel, once per verifier, environment and library image that uses it: an environment's image
-- may change under the same id. The first result stays.
create table registry_trusted_checks (
    module_id        bigint not null references registry_modules(id),
    verifier_sha256  text not null check (verifier_sha256 ~ '^[0-9a-f]{64}$'),
    environment_id   text not null references environments(id),
    image_digest     text not null check (length(image_digest) between 1 and 512),
    passed           boolean not null,
    reason           text check (length(reason) between 1 and 512),
    checked_at       timestamptz not null default now(),
    primary key (module_id, verifier_sha256, environment_id, image_digest),
    check (passed = (reason is null))
);

-- The registry modules each run of the export kind imported, as its header named them: what
-- relist asks of a run that made no module, or one recorded after relist read the modules a record
-- touches (ADR 0052, decision 6).
create table registry_run_imports (
    verification_id  uuid not null references verifications(id),
    module_id        bigint not null references registry_modules(id),
    primary key (verification_id, module_id)
);
create index registry_run_imports_module on registry_run_imports (module_id, verification_id);

-- The worker appends; it never changes or removes a row (0401_access_roles.sql gave it every verb
-- on later tables by default). The site reads.
revoke update, delete on registry_namespaces, registry_modules, registry_module_closure,
    registry_entries, registry_module_entries, registry_constants, registry_library_refs,
    registry_bindings, registry_checks, registry_check_kernels, registry_trusted_checks,
    registry_run_imports
    from qed_worker_access;
