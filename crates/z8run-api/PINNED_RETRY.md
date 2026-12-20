# Retry an opted-in manual revision

Ordinary Start and `current_saved` retry are unchanged. The server cannot
reconstruct a historical workflow from older execution history.

For an input-free local workflow, an owner can explicitly capture an executable
revision when starting it:

```http
POST /api/v1/flows/{flow_id}/start?capture_retry_revision=true
```

The resulting run and its retained graph use the same trace ID. The response
includes `retry_revision`, the original saved canvas timestamp. If the run
fails, use its execution ID from `GET /api/v1/flows/{flow_id}/executions`:

```http
POST /api/v1/flows/{flow_id}/executions/{execution_id}/retry
Content-Type: application/json

{"mode":"previous_revision"}
```

This starts a new run from the beginning on the old graph, even if the editable
canvas changed. It does not restore the editor or resume a partially executed
run. It uses the normal active-run guard, and only a recent failed, input-free
execution with a retained revision is eligible. It never starts automatically.
In the editor, choose **Keep revision for next run** and **Start with pinned
revision**. This option resets when the start is submitted. Open **Run
history**, find an available failed revision, and use **Retry previous
revision**. The history shows only revision timestamps and availability,
not captured graph data.

Pinned runs are limited to local Function (pass, a numeric/boolean/null
literal, or a short list of those values), JSON, at most one bounded Batch,
Debug and bounded Delay nodes. A node can have at most one upstream edge. The stored graph omits
visual metadata and custom labels. Vault lookups, strings or objects in
Function literals, untrusted plugins, external-effecting nodes, subflows,
webhooks, schedules and queued jobs are outside this mode. No execution input,
request headers, output, or resolved credentials are saved in a revision
snapshot. Changing the z8run binary can change a node's implementation; the
saved revision pins the graph and settings, not the binary.

A flow retains up to ten snapshots (each at most 64 KiB); deletion removes them.
The latest 50 execution history rows remain the retry lookup window.
