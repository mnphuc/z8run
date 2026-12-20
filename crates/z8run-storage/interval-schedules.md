# PostgreSQL interval jobs (explicit operator CLI)

This lane runs only a saved literal Function node without a handler,
environment overrides, or Vault references. The operator may separately opt
into a one-node Subflow wrapper of that same literal shape. It is separate from
the manual job queue. It is not general workflow scheduling: ordinary
`serve` and Start never create, enable, poll, or run interval jobs. There is
no recurring process unless explicitly launched by an operator, and no cron
syntax, editor control, or general scheduled subflow support.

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

## Opt-in one-level Subflow wrapper (PostgreSQL migration V14)

Save a standalone wrapper with exactly one Subflow node configured for one
child workflow ID, no edges, and no handler or environment overrides. The
child must belong to the same owner, set `accepts_subflow_calls` to true, and
contain only one eligible literal Function. Loops, nested calls, trigger nodes,
network/provider nodes, request/response nodes, and Vault references are not
supported. This lane does not use the ordinary workflow initializer or accept
runtime inputs.

```text
z8run interval-schedule create-disabled-subflow --owner OWNER --flow PARENT --revision PARENT_UPDATED_AT --child CHILD --child-revision CHILD_UPDATED_AT --seconds 60
```

Require exact saved revisions for both workflows. The schedule stays disabled
until the normal explicit `enable` command. Ownership, the child's opt-in,
and both saved revisions and database write versions are rechecked before
planning and again under row locks before claiming. Re-saving either workflow,
revoking child opt-in, transferring its ownership, or deleting it invalidates
that pin; no fallback to the latest revision. A queued job invalidated at
claim is marked interrupted without a start, and its schedule is disabled.
A temporary child lock delays a poll without changing the schedule. A
successfully claimed job uses only the authorized child's inlined literal;
the wrapper is not a separate execution, and no child data is returned to
CLI status or logs. Revocation that commits *after* a durable claim does not
cancel an already authorized literal.

A crash after start leaves the job visible as `started`, blocking the lane
rather than risking a replay. There is no automatic recovery or reset; inspect
an unknown outcome before considering a new schedule. An old receipt without a
job does not backfill. Workflow deletion cascades to this lane. A changed saved
revision or different owner invalidates pending work. This is PostgreSQL only.

## V14 rollout and rollback order

Do not run a pre-V14 `interval-schedule tick`, `run-one`, or `run-loop`
against a database with enabled Subflow schedules or queued Subflow jobs.
Older runners read the same queue and can mark a wrapper job `interrupted`
without starting it because the wrapper is not a standalone literal Function.
An ordinary literal completing on an old runner does not verify Subflow
compatibility.

- **Upgrade:** Stop all old interval pollers and runners, including supervisor
  restarts and external invocations of the one-shot commands. Apply the V14
  database migration and verify that only V14-or-newer interval executables use
  that database before enabling any Subflow schedule.
- **Rollback:** Stop new pollers so they cannot enqueue. With the V14 CLI, disable
  every enabled Subflow schedule using its current generation. Disable interrupts
  queued jobs. Drain already authorized runs on V14 and verify there are no
  enabled wrappers or remaining queued Subflow jobs before starting old interval
  executables. If a job is still `started` and its outcome is unknown, leave it
  fenced and investigate; do not reset it, edit the queue, or replay the job.
  When the rollout state cannot be verified, leave the old interval lane stopped.
