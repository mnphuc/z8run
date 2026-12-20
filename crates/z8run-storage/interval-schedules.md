# PostgreSQL interval jobs (explicit operator CLI)

This lane accepts only one saved, standalone literal Function node without
a handler, environment overrides, or Vault references. It is separate from
the manual job queue. It is not general workflow scheduling: ordinary
`serve` and Start never create, enable, poll, or run interval jobs. There is
no recurring process unless explicitly launched by an operator, and no cron
syntax, editor control, or scheduled subflow support.

An operator with access to migrated PostgreSQL may use `Z8_DB_URL` (or
`interval-schedule --db-url`). Do not run these commands against a live database
unless you intend to manage its schedules. Run normal database migrations
before using the commands; this CLI does not migrate implicitly.

1. `z8run interval-schedule create-disabled --owner OWNER --flow FLOW --revision SAVED_UPDATED_AT --seconds 60`
   creates a disabled schedule pinned to the exact revision. Intervals supported
   are 60 seconds through one day.
2. `z8run interval-schedule enable --owner OWNER --schedule ID --generation 1`
   explicitly enables the new schedule and sets the first due time one interval
   later. To revoke it, use `disable` with the current generation.
3. `z8run interval-schedule tick` polls once. It atomically advances one due
   cursor, inserts one receipt, and queues its job if the lane has no unfinished
   job. It does not execute the workflow. Late polls retain the fixed-rate grid:
   on a 60-second cadence due at 12:01:00, polling at 12:01:08 handles the
   12:01:00 slot and leaves the next due at 12:02:00. After downtime it handles
   only the oldest pending slot, reports how many later due slots were skipped
   (`skipped_slots`), and advances to the first future slot. Re-enabling starts
   a new grid. Upgrades preserve the existing stored due time as the next
   anchor; they do not reconstruct historical cadence.
4. `z8run interval-schedule run-one` explicitly starts at most one queued job.
   Ownership, enablement, generation, revision, and the literal shape are
   checked under database locks immediately before the run authorization.
   Revocation that takes effect before claim prevents execution; it does not
   interrupt a job already authorized to start. The runner executes only the
   pinned literal and never loads Vault, plugins, saved inputs, or a provider.
5. `z8run interval-schedule run-loop --poll-ms 1000` is an explicit foreground
   operator command for the selected database. Each pass runs the same
   `tick` and `run-one` paths, then waits the configured delay
   (100–60,000 ms; default 1,000 ms). It does not enable anything. It emits
   JSON lines on stdout for readiness and non-idle work (logs go to stderr),
   does not launch alongside
   `serve`, and exits on database errors for external supervision. Interrupt
   (Ctrl-C or SIGTERM on Unix) waits for the current pass to finish.
6. `z8run interval-schedule status --owner OWNER --schedule ID` shows the
   current generation and latest 20 job states without literal data. This
   lightweight lane does not write ordinary editor execution history.

A crash after start leaves the job visible as `started`, blocking the lane
rather than risking a replay. There is no automatic recovery or reset; inspect
an unknown outcome before considering a new schedule. An old receipt without a
job does not backfill. Workflow deletion cascades to this lane. A changed saved
revision or different owner invalidates pending work. This is PostgreSQL only.
