-- Clearance and sensitivity: nodes get a clearance like users; work, messages and events get a
-- sensitivity, and the hub serves nothing above the caller's clearance.

alter table nodes add column clearance text not null default 'personal'
    check (clearance in ('open', 'personal', 'private'));

alter table work add column sensitivity text not null default 'personal'
    check (sensitivity in ('open', 'personal', 'private'));

alter table messages add column sensitivity text not null default 'personal'
    check (sensitivity in ('open', 'personal', 'private'));

-- An event takes the sensitivity of the work or message it is about (or the one it was logged with).
alter table events add column sensitivity text not null default 'personal'
    check (sensitivity in ('open', 'personal', 'private'));

-- A task's log gathers the events of every work item that names the task.
create index work_task on work(task) where task is not null;
