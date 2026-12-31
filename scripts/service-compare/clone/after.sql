-- Sequences and the publication are not part of the copied schema.
do $$ declare s record; begin
  for s in
    select c.oid::regclass as seq, a.attrelid::regclass as tab, a.attname as col
    from pg_class c
    join pg_namespace n on n.oid = c.relnamespace
    join pg_depend d on d.objid = c.oid and d.deptype in ('a', 'i')
    join pg_attribute a on a.attrelid = d.refobjid and a.attnum = d.refobjsubid
    where c.relkind = 'S' and n.nspname = 'public'
  loop
    execute format('select setval(%L, coalesce((select max(%I) from %s), 0) + 1, false)', s.seq, s.col, s.tab);
  end loop;
end $$;
drop publication if exists supabase_realtime;
create publication supabase_realtime for table accounts, settings, steam_accounts, streams, users,
  subscriptions, gift_subscriptions, win_loss_adjustments;

-- Every write is logged, so that two runs can be compared.
create schema clone;
create table clone.audit (
  id bigserial primary key, at timestamptz default clock_timestamp(), tab text, op text, old jsonb, new jsonb
);
create function clone.log() returns trigger language plpgsql security definer as $$ begin
  insert into clone.audit (tab, op, old, new) values (
    tg_table_name, tg_op,
    case when tg_op <> 'INSERT' then to_jsonb(old) end,
    case when tg_op <> 'DELETE' then to_jsonb(new) end
  );
  return null;
end $$;
do $$ declare t text; begin
  for t in select tablename from pg_tables where schemaname = 'public' loop
    execute format('create trigger clone_audit after insert or update or delete on public.%I
      for each row execute function clone.log()', t);
  end loop;
end $$;
analyze;

-- Stops here if anything private came along, or a trigger that could call a real server.
do $$ begin
  if exists (select 1 from users where email not like 'user-%@example.invalid')
    or exists (select 1 from accounts where access_token <> 'access-' || "providerAccountId"
      or refresh_token <> 'refresh-' || "providerAccountId" or id_token is not null)
    or exists (select 1 from information_schema.triggers where action_statement like '%http%') then
    raise exception 'The copy holds private values or a webhook';
  end if;
end $$;
select relname || ' ' || n_live_tup from pg_stat_user_tables
  where schemaname = 'public' and n_live_tup > 0 order by n_live_tup desc;
checkpoint;
