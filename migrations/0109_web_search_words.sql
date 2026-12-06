-- The registry's vocabulary: each word of the names, titles and docstrings of listed public
-- theorems (weights A to C of `theorems.search`) that at least two of them use, with how many do.
-- Search corrects a misspelt word to the nearest of these, and the suggestions under the search
-- field complete a word from them. Refreshed hourly with `web_usage_stats`.
-- The words are read with unnest, not ts_stat: ts_stat runs its query from a string, and since
-- PostgreSQL 17 a materialized view is refreshed with a search_path that names no schema of ours.
create materialized view if not exists web_search_words as
select x.lexeme as word, count(*)::int as n
from theorems t
join projects p on p.id = t.project_id
cross join lateral unnest(ts_filter(t.search, '{a,b,c}')) x
where t.status in ('verified', 'conditional') and t.visibility = 'public'
  and p.visibility = 'public'
  and length(x.lexeme) between 2 and 40 and x.lexeme ~ '^[a-z][a-z0-9]*$'
group by x.lexeme
having count(*) >= 2;
create unique index if not exists web_search_words_key on web_search_words (word collate "C");
create index if not exists web_search_words_trgm on web_search_words using gist (word gist_trgm_ops);

-- Suggestions complete a Lean name in any letter case: `nat.prime.tw` finds `Nat.Prime.two_le`.
-- A range of this index bounds the work however many names share a common start.
create index if not exists web_theorems_name_lower
    on theorems (lower(name) text_pattern_ops)
    where status in ('verified', 'conditional');
