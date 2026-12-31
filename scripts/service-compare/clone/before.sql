-- Accounts with a password that only exists in the copy, and roles that production has.
create schema if not exists _realtime;
alter schema _realtime owner to supabase_admin;
alter role authenticator with login password 'clone';
do $$ declare r text; begin
  foreach r in array array['audit_role', 'newrelic', 'snaplet_readonly', 'supabase_functions_admin', 'supabase_realtime_admin'] loop
    if not exists (select 1 from pg_roles where rolname = r) then
      execute format('create role %I', r);
    end if;
  end loop;
end $$;
drop schema public cascade;
