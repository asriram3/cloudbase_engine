-- The agent tree: every slot has a parent and may have a readable name; sessions carry live facts
-- (where they run and what they are doing); requests carry spawn, kill, read and interrupt to the
-- account that runs an agent. Everything is optional, so slots and sessions from before still work.

-- parent: null means "under the hub's root slot (agents.root)", or top level when there is none.
-- ephemeral: made for one agent, and retired when that agent goes; other slots are lasting.
-- spawned_by: the slot, or the user or node token, that started the agent.
alter table instances add column name text;
alter table instances add column parent text references instances(id);
alter table instances add column ephemeral boolean not null default false;
alter table instances add column spawned_by text;
create unique index instances_live_name on instances(name) where retired is null and name is not null;
create index instances_parent on instances(parent) where retired is null;

-- token: the token that started the session; only it may control agents as this session.
-- key: chosen by the client, so asking twice for the same agent gives the same session.
alter table sessions add column token bigint;
alter table sessions add column key text;
alter table sessions add column kind text not null default 'joined' check (kind in ('joined', 'herdr', 'hook', 'runner'));
alter table sessions add column terminal text;
alter table sessions add column os_user text;
alter table sessions add column cwd text;
alter table sessions add column status text not null default 'unknown'
    check (status in ('working', 'idle', 'blocked', 'error', 'unknown'));
alter table sessions add column status_at timestamptz not null default now();
alter table sessions add column task text;
alter table sessions add column task_sensitivity text not null default 'personal'
    check (task_sensitivity in ('open', 'personal', 'private'));

-- The agent that queued the work, when one did: a runner's session goes under it in the tree.
alter table work add column queued_by text references instances(id);

-- Typing a message into a terminal: 'typing' once a service has taken it, 'typed' when it went in.
alter table messages add column delivery text check (delivery in ('typing', 'typed'));
alter table messages add column delivery_session text;
create index messages_typing on messages(delivery_session) where delivery = 'typing';

-- One row per operating-system account running `cb agent serve`, and what it says it accepts.
create table agent_hosts (
    node        text not null references nodes(id),
    os_user     text not null,
    accept      text[] not null default '{}',
    runtimes    text[] not null default '{}',
    herdr       boolean not null default false,
    last_seen   timestamptz not null default now(),
    primary key (node, os_user)
);

-- What one account asks another to do. The hub checks who may ask; the account asked decides again
-- by its own settings. A request never carries a command line.
create table agent_requests (
    id          text primary key,
    kind        text not null check (kind in ('spawn', 'kill', 'read', 'interrupt')),
    node        text not null,
    os_user     text not null,
    from_kind   text not null,
    from_id     text not null,
    from_token  bigint,
    from_slot   text,
    instance    text not null references instances(id),
    session     text,
    payload     jsonb not null default '{}',
    sensitivity text not null default 'personal' check (sensitivity in ('open', 'personal', 'private')),
    status      text not null default 'pending' check (status in ('pending', 'running', 'done', 'refused', 'failed', 'expired')),
    result      jsonb,
    error       text,
    created     timestamptz not null default now(),
    updated     timestamptz not null default now()
);
create index agent_requests_open on agent_requests(node, os_user) where status in ('pending', 'running');
