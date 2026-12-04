-- Preserve the original run's published theorem edges for existing releases.
update native_releases as r
set results = (
    select jsonb_agg(member.theorem || jsonb_build_object('uses', coalesce((
        select jsonb_agg(distinct dependency.name order by dependency.name)
        from unnest(d.uses) as dependency(name)
        where dependency.name <> d.name
          and r.results @> jsonb_build_array(jsonb_build_object('name', dependency.name))
    ), '[]'::jsonb)) order by member.ordinal)
    from jsonb_array_elements(r.results) with ordinality as member(theorem, ordinal)
    left join declarations d on d.verification_id = r.verification_id
                            and d.name = member.theorem->>'name'
)
where jsonb_array_length(r.results) > 0
  and exists (
      select 1 from jsonb_array_elements(r.results) as old(theorem)
      where not (old.theorem ? 'uses')
  );
