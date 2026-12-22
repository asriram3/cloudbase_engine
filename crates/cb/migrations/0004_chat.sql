-- Chat: messages can be addressed to a place in a chat (chat:<adapter>.<place>), say where answers
-- go, name the task they are about, and say who wrote them on a chat surface. The chat adapter keeps
-- its map from projects and tasks to channels and threads here, and how far it has read the events.

alter table messages drop constraint messages_to_kind_check;
alter table messages add constraint messages_to_kind_check check (to_kind in ('instance', 'role', 'task', 'chat'));
alter table messages add column task text;
alter table messages add column reply_to text;
alter table messages add column author text;

-- A project's channel, a task's thread, or the home channel, in one chat adapter.
create table chat_places (
    adapter     text not null,
    kind        text not null check (kind in ('project', 'task', 'home')),
    key         text not null,
    place       text not null,
    parent      text,
    created     timestamptz not null default now(),
    primary key (adapter, kind, key)
);
create index chat_places_place on chat_places(adapter, place);

-- The last event each adapter has handled, so a restart picks up where it stopped.
create table chat_cursors (
    adapter     text primary key,
    last_event  bigint not null,
    updated     timestamptz not null default now()
);
