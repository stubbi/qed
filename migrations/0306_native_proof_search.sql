-- Published results are frozen. Index their names and statements without copying draft data.
create table native_proof_search (
    id uuid primary key default gen_random_uuid(),
    release_id uuid not null references native_releases(id) on delete cascade,
    ordinal bigint not null,
    name text not null,
    status text not null check (status in ('verified', 'conditional')),
    document tsvector not null,
    unique (release_id, ordinal)
);

create index native_proof_search_document on native_proof_search using gin (document);
-- Index the digest so even long Lean names fit. Search also compares the full name.
create index native_proof_search_exact on native_proof_search (md5(name), id);

create function native_proof_search_entries(account_text text, project_text text, results jsonb)
returns table (ordinal bigint, name text, status text, document tsvector)
language sql immutable as $$
    select item.ordinal, item.proof->>'name', item.proof->>'status',
           setweight(to_tsvector('simple', left(item.proof->>'name', 2048) || ' ' ||
               regexp_replace(translate(left(item.proof->>'name', 2048), '._''', '   '),
                   '([[:lower:]])([[:upper:]])', '\1 \2', 'g')), 'A') ||
           setweight(to_tsvector('simple', account_text || ' ' || replace(project_text, '-', ' ')), 'B') ||
           setweight(to_tsvector('simple', left(coalesce(item.proof->>'statement', ''), 16384)), 'D')
    from jsonb_array_elements(results) with ordinality as item(proof, ordinal)
    where item.proof->>'status' in ('verified', 'conditional')
$$;

create function index_native_proofs() returns trigger language plpgsql as $$
begin
    insert into native_proof_search (release_id, ordinal, name, status, document)
    select new.id, entry.*
    from native_proof_search_entries(new.account, new.project, new.results) entry;
    return new;
end;
$$;

create trigger native_releases_index_proofs
    after insert on native_releases for each row execute function index_native_proofs();

insert into native_proof_search (release_id, ordinal, name, status, document)
select r.id, entry.*
from native_releases r
cross join lateral native_proof_search_entries(r.account, r.project, r.results) entry;
