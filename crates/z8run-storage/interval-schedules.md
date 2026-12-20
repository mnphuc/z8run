# PostgreSQL interval schedule groundwork

This module stores interval configuration and records due **planning receipts**.
It does not run workflows, dispatch jobs, register webhooks, send reminders, or
change what the editor's Start action does. Nothing polls it by default.

A trusted integration may call `PgIntervalSchedules::create_disabled` with the
authenticated owner's ID and the exact saved flow revision. Only a standalone
literal Function node is accepted in this initial slice. Intervals range from
60 seconds to one day. Enable explicitly with the current generation using
`set_enabled`; the first due time is one full interval later. Disable using
the same compare-and-set call. To replace the pinned revision, remove the old
schedule and create and enable a new one.

Each explicit `tick_once` uses PostgreSQL time and row locks. At most one receipt
per schedule generation and due time is recorded, in the same transaction as
the advance to the next slot. After downtime it records one overdue slot, not
a backlog. Changed ownership or a different saved revision invalidates the
schedule without recording a receipt; deleting a flow removes its schedules.
Removing a schedule deletes its planning receipts. Successful receipt creation
does not imply workflow activation, delivery, or even execution eligibility
later. A future dispatcher must revalidate ownership, enablement, generation,
and revision before starting work. There is no cron syntax, UI, SQLite schedule
support, or production polling loop in this slice.
