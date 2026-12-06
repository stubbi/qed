-- /explore: popular searches, how often each theorem is used, and the counts beside each filter.
-- Additive only. The tables hold no verdict; the views are derived and can be dropped and rebuilt.

-- Popular searches. A visitor is counted once per query and UTC day, as the first 16 bytes of
-- SHA-256(salt of the day, client address, user agent). The salt of a day is random, is deleted
-- the day after, and is never written anywhere else, so no stored row can be linked back to an
-- address. Rows older than 8 days are deleted (qed_core::read::explore::forget_old_searches).
create table if not exists search_salts (
    day   date primary key,
    salt  bytea not null
);

create table if not exists search_visits (
    day        date not null,
    query_key  text not null,   -- lower case, whitespace collapsed
    query      text not null,   -- as typed, whitespace collapsed
    visitor    bytea not null,
    primary key (day, query_key, visitor)
);

-- How many listed theorems use each constant in their latest declaration, all of them and those
-- first verified in the last 30 days. "Most used" and "Rising" sort by it. It counts the same
-- dependents as the theorem page (`theorems::dependents`), without its cap.
create materialized view if not exists web_usage_stats as
select u.name,
       count(*) as used_by,
       count(*) filter (where t.first_verified_at >= now() - interval '30 days') as used_recently
from theorems t
join projects p on p.id = t.project_id
join declarations d on d.id = t.latest_declaration_id
cross join lateral (select distinct x from unnest(d.uses) x) as u(name)
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
  and u.name <> t.name
group by u.name;
create unique index if not exists web_usage_stats_key on web_usage_stats (name);
create index if not exists web_usage_stats_used on web_usage_stats (used_by desc, name);
create index if not exists web_usage_stats_rising on web_usage_stats (used_recently desc, used_by desc, name)
    where used_recently > 0;

-- Listed theorems by field, status and age, for the counts beside each filter while browsing.
-- `field` is '' for every theorem once, an area, or a top-level field (each theorem once). `age`
-- is the smallest of 7, 30 and 365 days the first verification falls within, or 0 when older.
create materialized view if not exists web_explore_stats as
select f.field, t.status,
       case when t.first_verified_at >= now() - interval '7 days' then 7
            when t.first_verified_at >= now() - interval '30 days' then 30
            when t.first_verified_at >= now() - interval '365 days' then 365
            else 0 end as age,
       count(*) as theorems
from theorems t
join projects p on p.id = t.project_id
cross join lateral (
    select '' union
    select g from unnest(t.fields) g union
    select split_part(g, '/', 1) from unnest(t.fields) g
) as f(field)
where t.status in ('verified', 'conditional') and t.visibility = 'public' and p.visibility = 'public'
group by 1, 2, 3;
create unique index if not exists web_explore_stats_key on web_explore_stats (field, status, age);
