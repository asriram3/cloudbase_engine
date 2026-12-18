-- The hub's live state. Only the engine touches these tables; lasting content stays in git.

create table users (
    id          text primary key,
    name        text not null,
    clearance   text not null default 'personal' check (clearance in ('open', 'personal', 'private')),
    admin       boolean not null default false,
    created     timestamptz not null default now()
);

create table nodes (
    id          text primary key,
    title       text,
    created     timestamptz not null default now(),
    last_seen   timestamptz
);

-- Bearer tokens. Only a SHA-256 hash is stored; the token itself is shown once when issued.
create table tokens (
    id          bigserial primary key,
    hash        text not null unique,
    prefix      text not null,
    subject_kind text not null check (subject_kind in ('user', 'node')),
    subject     text not null,
    label       text,
    created     timestamptz not null default now(),
    last_used   timestamptz,
    revoked     timestamptz
);

-- The roster: lasting, named slots such as builder.claude.box1.k3f9.
create table instances (
    id          text primary key,
    role        text not null,
    runtime     text not null,
    node        text not null references nodes(id),
    created     timestamptz not null default now(),
    retired     timestamptz
);

-- One run of a runtime holding one slot under a lease.
create table sessions (
    id          text primary key,
    instance    text not null references instances(id),
    owner_kind  text not null,
    owner       text not null,
    client      text,
    started     timestamptz not null default now(),
    heartbeat   timestamptz not null default now(),
    lease_until timestamptz not null,
    ended       timestamptz,
    end_reason  text
);
create unique index sessions_one_live_per_instance on sessions(instance) where ended is null;

-- Work waiting in a role's queue, or assigned to one instance, and who holds it.
create table work (
    id          text primary key,
    kind        text not null default 'ticket' check (kind in ('ticket', 'task', 'side-quest', 'run')),
    title       text not null,
    role        text not null,
    instance    text references instances(id),
    project     text,
    task        text,
    priority    integer not null default 0,
    status      text not null default 'queued' check (status in ('queued', 'claimed', 'done', 'failed', 'cancelled')),
    session     text references sessions(id),
    result      text,
    created_by  text not null,
    created     timestamptz not null default now(),
    updated     timestamptz not null default now()
);
create index work_queue on work(role, status, priority desc, created);

-- The record of what happened. cb log writes here; task log.md files are generated from it.
create table events (
    id          bigserial primary key,
    at          timestamptz not null default now(),
    kind        text not null,
    actor       text not null,
    instance    text,
    session     text,
    work        text,
    task        text,
    data        jsonb not null default '{}'
);
create index events_kind on events(kind, id);
create index events_work on events(work, id);
create index events_task on events(task, id);

create table messages (
    id          bigserial primary key,
    at          timestamptz not null default now(),
    sender      text not null,
    to_kind     text not null check (to_kind in ('instance', 'role', 'task')),
    to_id       text not null,
    body        text not null,
    work        text,
    read_at     timestamptz,
    read_by     text
);
create index messages_unread on messages(to_kind, to_id) where read_at is null;

-- Wake listeners (cb serve streams these later) whenever an event is recorded.
create function cb_notify_event() returns trigger language plpgsql as $$
begin
    perform pg_notify('cb_events', json_build_object('id', new.id, 'kind', new.kind)::text);
    return new;
end $$;
create trigger events_notify after insert on events for each row execute function cb_notify_event();
