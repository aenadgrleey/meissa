-- Sync experiment only. Not a Server migration: apply by hand, see ../README.md.
-- Everything is prefixed exp_sync_ so it never collides with the real schema in server/.
create table if not exists public.exp_sync_records (
  id         uuid primary key,                      -- UUIDv7, made on the device
  author_id  uuid not null,
  dialog_id  uuid,
  type       text not null,
  data       jsonb not null default '{}',
  created_at timestamptz not null,
  server_seq bigint generated always as identity unique
);

create index if not exists exp_sync_records_author_idx on public.exp_sync_records (author_id);

-- Nothing goes through the Data API: RLS on, no policies.
alter table public.exp_sync_records enable row level security;

-- PowerSync replication role and publication are shared with the Server. Create them only if missing.
do $$
begin
  if not exists (select from pg_roles where rolname = 'powersync_role') then
    create role powersync_role with login replication bypassrls;
  end if;
  if not exists (select from pg_publication where pubname = 'powersync') then
    create publication powersync;
  end if;
  if not exists (select from pg_publication_tables where pubname = 'powersync' and tablename = 'exp_sync_records') then
    alter publication powersync add table public.exp_sync_records;
  end if;
end $$;

grant usage on schema public to powersync_role;
grant select on public.exp_sync_records to powersync_role;
