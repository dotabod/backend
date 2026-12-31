select json_agg(t) from (
  select u.id as token, u.name, s."steam32Id" as steam, s.mmr,
    exists (select 1 from steam_accounts x where x."userId" = u.id
      and (x.mmr >= 8500 or x.leaderboard_rank is not null)) as high
  from users u
  join accounts a on a."userId" = u.id
  join lateral (
    select * from steam_accounts x where x."userId" = u.id order by updated_at desc limit 1
  ) s on true
  where u.stream_online and u.banned_at is null and not coalesce(a.requires_refresh, false)
    and a.scope like '%channel:manage:predictions%' and s.mmr > 0
    and not exists (select 1 from settings x
      where x."userId" = u.id and x.key = 'commandDisable' and x.value = 'true')
  order by u.id
) t;
