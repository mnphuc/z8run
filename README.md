<h1 align="center">z8run</h1>

<h3 align="center">Open-Source Visual Flow Engine</h3>

<p align="center">
  Build, connect, and automate anything - visually.<br/>
  Self-hosted alternative to <b>n8n</b> and <b>Node-RED</b>, built with Rust + React.
</p>

<p align="center">
  <a href="https://github.com/z8run/z8run/actions/workflows/ci.yml"><img src="https://github.com/z8run/z8run/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/z8run/z8run/releases"><img src="https://img.shields.io/github/v/release/z8run/z8run?style=flat-square&color=06B6D4" alt="Release" /></a>
  <a href="https://github.com/z8run/z8run/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0%20%2F%20MIT-blue?style=flat-square" alt="License" /></a>
  <a href="https://github.com/z8run/z8run/stargazers"><img src="https://img.shields.io/github/stars/z8run/z8run?style=flat-square" alt="Stars" /></a>
  <a href="https://crates.io/crates/z8run"><img src="https://img.shields.io/crates/v/z8run?style=flat-square&color=e6522c" alt="Crates.io" /></a>
  <a href="https://github.com/z8run/z8run/pkgs/container/z8run-api"><img src="https://img.shields.io/badge/ghcr.io-z8run--api-2496ED?style=flat-square&logo=docker" alt="Docker" /></a>
</p>

<p align="center">
  <a href="https://app.z8run.org">Live Demo</a> &bull;
  <a href="https://z8run.org">Website</a> &bull;
  <a href="https://github.com/z8run/z8run/discussions">Community</a> &bull;
  <a href="#quick-start">Quick Start</a>
</p>

<p align="center">
  <img src="assets/demo.gif" alt="z8run flow editor demo" width="800" />
</p>

---

## Why z8run?

> Most workflow tools are either slow (Node.js), locked-in (SaaS), or hard to extend. z8run is none of those.

z8run is an open-source visual flow engine built from the ground up in **Rust** for performance, safety, and extensibility. Inspired by tools like Node-RED and n8n, z8run is designed for developers who need real-time automation with a modern stack.

**Key principles:**

- **Fast** - Rust + Tokio async runtime, compiled to native code
- **Visual** - Drag-and-drop node editor with real-time WebSocket sync
- **Extensible** - WebAssembly plugin sandbox (write plugins in any language that compiles to WASM)
- **Lightweight** - Single binary, embedded SQLite, zero external dependencies to get started
- **Secure** - AES-256-GCM credential vault, JWT auth, sandboxed plugin execution

## Comparison

| Feature | z8run | Node-RED | n8n |
|---|:---:|:---:|:---:|
| Language | Rust | Node.js | Node.js |
| Visual editor | Yes | Yes | Yes |
| Self-hosted | Yes | Yes | Yes |
| WASM plugins | Yes | No | No |
| AI nodes (LLM, embeddings, agents) | 12 built-in | Community | Limited |
| Credential vault (AES-256-GCM) | Built-in | Separate | Built-in |
| Single binary deploy | Yes | No | No |
| Open source | Apache-2.0 / MIT | Apache-2.0 | Sustainable Use |

## Quick Start

### Standalone binary (Windows, macOS, Linux)

One file with the editor built in: no Docker, Node.js or database server
needed. Download it from [Releases](https://github.com/z8run/z8run/releases):

| Platform | File |
|---|---|
| Windows x86_64 | `z8run-windows-x86_64.zip` (contains `z8run.exe`) |
| macOS Apple Silicon | `z8run-macos-arm64` |
| Linux x86_64 | `z8run-linux-x86_64` |

Each file has a `.sha256` next to it to verify the download.

Start it by double-clicking it, or from a terminal:

```bash
./z8run                       # Windows: z8run.exe
```

It opens the editor at `http://localhost:7700` in your browser; create an
account with **Create one** on the sign-in page. Started this way, z8run:

- listens on `127.0.0.1` only, so other machines on your network can't reach it;
- stores everything (SQLite database, keys, plugins) in your user folder:
  `%APPDATA%\z8run` on Windows, `~/Library/Application Support/z8run` on
  macOS, `~/.local/share/z8run` on Linux;
- if it is already running, just opens the browser again.

To use PostgreSQL, another SQLite file or another port, run the setup once:

```bash
z8run init
```

It asks, checks that the database works, and saves the answers for later
starts (`--db-url`, `--port` and `--force` skip the questions).

> **The binaries are not code-signed yet**, so the first start shows a warning:
> - **Windows:** SmartScreen says "Windows protected your PC". Click
>   **More info → Run anyway**.
> - **macOS:** right-click the file → **Open**, then **Open** again. Or, from a
>   terminal: `xattr -d com.apple.quarantine z8run-macos-arm64 && chmod +x z8run-macos-arm64`.
> - **Linux:** `chmod +x z8run-linux-x86_64`.
>
> Compare the `.sha256` before bypassing the warning.

Back up the data folder, in particular `secrets/vault.key`: without it, the
credentials stored in the vault can't be decrypted.

### From Source

**Requirements:** [Rust](https://rustup.rs/) 1.91+, Node.js 22+ and `npm` (for frontend)

```bash
git clone https://github.com/z8run/z8run.git
cd z8run
npm --prefix frontend ci && npm --prefix frontend run build
cargo build --release --features embed-ui
./target/release/z8run        # desktop mode, as above
```

Without `--features embed-ui` the binary serves only the API, and the editor
runs from the Vite dev server (`npm --prefix frontend run dev`, port 5173),
which proxies to the API on port 7700.

### With Docker

```bash
git clone https://github.com/z8run/z8run.git
cd z8run
cp .env.example .env          # set Z8_JWT_SECRET and POSTGRES_PASSWORD
docker compose up -d
```

Pre-built images are available on [GHCR](https://github.com/z8run/z8run/pkgs/container/z8run-api):

```bash
docker pull ghcr.io/z8run/z8run-api:latest
docker pull ghcr.io/z8run/z8run-nginx:latest
```

The server starts on `http://localhost:7700`.

> **TLS / production deployment:** the bundled Nginx config (`deploy/nginx.conf`)
> listens on plain HTTP (port 80) and assumes TLS is terminated **upstream**
> (Cloudflare, a load balancer, or an ingress). It ships a baseline
> Content-Security-Policy (tune it per deployment) and a **commented-out**
> `Strict-Transport-Security` (HSTS) header — enable HSTS only once TLS is
> served end-to-end. To terminate TLS in Nginx itself, add a `443 ssl` server
> block with your certs and redirect `80 -> 443`; see the header comments in
> `deploy/nginx.conf`.

### Test the API

```bash
# Health check
curl http://localhost:7700/api/v1/health

# Create a flow
curl -X POST http://localhost:7700/api/v1/flows \
  -H "Content-Type: application/json" \
  -d '{"name": "My First Flow"}'

# List all flows
curl http://localhost:7700/api/v1/flows
```

## Architecture

z8run is organized as a Rust workspace with focused crates:

```
z8run/
├── crates/
│   ├── z8run-core       # Flow engine, DAG validation, scheduler, 39 built-in nodes
│   ├── z8run-storage    # SQLite / PostgreSQL persistence layer
│   ├── z8run-runtime    # WASM plugin sandbox (wasmtime)
│   └── z8run-api        # REST + WebSocket server (Axum)
├── bins/
│   └── z8run-cli        # z8run binary (serves the editor with --features embed-ui)
├── frontend/            # React + TypeScript visual editor
│   ├── src/features/    # Editor canvas, node palette, config panel
│   ├── src/stores/      # Zustand state management
│   └── src/lib/         # Node definitions, utilities
└── Cargo.toml           # Workspace root
```

### How it works

1. **Flows** are directed acyclic graphs (DAGs) of nodes connected by typed ports
2. **Nodes** process messages and pass them to connected outputs
3. **The scheduler** compiles flows into parallel execution plans using topological ordering
4. **Plugins** run inside a WebAssembly sandbox with no network, filesystem or clock access, and with per-call CPU, time and memory limits
5. **The editor** receives execution events live over a WebSocket (JSON), only for the flows its user owns

## CLI

```bash
z8run                                  # Desktop mode: 127.0.0.1, per-user data folder, opens the browser
z8run init                             # Choose the database (SQLite/PostgreSQL) and port
z8run serve                            # Server mode: 0.0.0.0, ./data (Docker, services)
z8run serve -p 8080                    # Custom port
z8run migrate                          # Run database migrations
z8run plugin list                      # List installed plugins
z8run plugin install ./csv-parser.wasm # Install a plugin from .wasm file
z8run plugin install ./json-transform/ # Install from directory with manifest.toml
z8run plugin remove csv-parser         # Uninstall a plugin by name
z8run plugin scan                      # Scan plugin directory
z8run validate flow.json               # Validate a flow file
z8run info                             # Show system information
```

### Assessing a migration from n8n

Run the local compatibility audit with Node.js 22 or newer:

```sh
node scripts/audit-n8n.mjs workflow.json
node --test scripts/audit-n8n.test.mjs
```

It accepts a workflow export or an array of exports and reports potential z8run
node replacements, unmapped node types, and items that need manual review:
credentials, expressions, non-main connections (such as AI tool links), and
workflow settings. A candidate is not a guarantee of matching behavior or
version support. The audit does not import, modify, or execute workflows, and
does not print node parameters or credential contents. It is not a full
workflow validator.

#### Convert a static JSON webhook

The converter accepts linear, unauthenticated webhook paths using
[Webhook](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.webhook)
versions 2, 2.1, 2.2, or 2.3. Version 2.2 OAuth redirects and 2.3
authentication-header masking are outside the supported subset:

- Webhook → Respond to Webhook with a literal JSON object.
- Webhook → [Edit Fields (Set)](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.set)
  (3.3–3.5) → Respond to Webhook with **First Incoming Item**. Edit Fields
  supports fixed scalar assignments to unique, simple top-level names.
  It replaces the input; expressions, preserved input fields, type coercion,
  custom options, and branches are rejected, not silently dropped.
- A POST webhook → Edit Fields 3.5 **JSON** mode → **First Incoming Item**
  can select up to eight body fields into unique flat keys. Each entry uses
  a fixed lookup and an explicit null fallback, for example
  `={{ ({ "result": $json.body?.value ?? null }) }}`. The converter translates
  it to a data-only Mapper and never evaluates it. Missing values
  become JSON null; booleans, numbers, strings, arrays, and objects retain
  their JSON types. Use optional named segments for nested data, for example
  `$json.body?.customer?.profile?.name ?? null` (up to three path segments).
  Arrays can be returned as values, but indexing and computed keys are not
  supported. Duplicate output keys, branches, and other expression
  shapes remain unsupported.
- **Webhook 2.3 POST → Respond to Webhook 1.5 (JSON)** also supports the
  same bounded body projection directly in **Response Body**, without an
  Edit Fields node. The converter generates a data-only Mapper and preserves
  the fixed HTTP status. Mixed literals and expressions remain unsupported.
- **Webhook 2.3 → fixed Edit Fields**, with **Respond: When Last Node Finishes**
  and **Response Data: First Entry JSON** (the default), also works without a
  separate Respond to Webhook node. The converter adds a z8run response node
  and preserves a literal HTTP status in the Webhook options. With a POST
  webhook and Edit Fields 3.5 in **JSON** mode, this also supports the same
  bounded body projection without a separate response node in n8n. Other
  response formats and custom options remain unsupported.

```sh
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook.json > example.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-edit-fields.json > edit-fields.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-projection.json > projection.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-multi-projection.json > multi-projection.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-nested-projection.json > nested-projection.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-direct-projection.json > direct-projection.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-last-node.json > last-node.z8flow.json
node scripts/convert-n8n.mjs scripts/fixtures/n8n-webhook-last-projection.json > last-projection.z8flow.json
node --test scripts/*.test.mjs
# Optional full smoke test against a built z8run CLI on a disposable loopback server:
node scripts/smoke-n8n-migration.mjs ./target/debug/z8run
```

Import the generated document in the z8run flow list and review it before
starting the flow. The webhook will have a new URL. This converter does not
activate a webhook, send requests, or copy credentials.

### Plugins

Plugins are WebAssembly modules that become nodes in the editor, under
**Plugins** in the node palette. Install one with `z8run plugin install` and
restart z8run to load it.

A plugin exports `memory`, `z8_alloc(size) -> ptr` and
`z8_process(ptr, len) -> ptr`. `z8_process` receives the message payload as
JSON and returns a pointer to a 4-byte little-endian length followed by a JSON
array of outputs, e.g. `[{"port": "output", "payload": {...}}]`. Optional
exports: `z8_configure(ptr, len) -> i32` (receives the node config),
`z8_validate() -> i32` and `z8_dealloc(ptr, len)`.

A bare `.wasm` file gets one `input` and one `output` port. For named ports or
editable settings, install a directory with a `manifest.toml`:

```toml
name = "row-scorer"            # node type: lowercase letters, digits, - and _
version = "1.0.0"
description = "Scores rows"
author = "you"
category = "transform"
wasm_file = "row_scorer.wasm"  # inside the plugin directory
inputs = [{ name = "rows", type = "array", required = true }]
outputs = [{ name = "scored", type = "array" }]

[config]                       # default settings, editable in the editor
threshold = 5
```

Only `manifest.toml` and the module are copied on install. Names of built-in
nodes (e.g. `http-request`) are refused. Each call runs under
`Z8_PLUGIN_FUEL`, `Z8_PLUGIN_TIMEOUT_MS` and `Z8_PLUGIN_MAX_MEMORY_MB`; a
manifest can lower its memory limit (`[capabilities] memory_limit_mb`) but not
raise it.

### Environment Variables

| Variable | Default | Description |
|---|---|---|
| `Z8_PORT` | `7700` | HTTP/WebSocket port |
| `Z8_BIND` | `0.0.0.0` (`127.0.0.1` in desktop mode) | Bind address |
| `Z8_DATA_DIR` | `./data` (per-user folder in desktop mode and `init`) | Data directory (database, keys, plugins, `z8run.env` from `init`) |
| `Z8_DB_URL` | SQLite auto | Database URL (`sqlite://` or `postgres://`) |
| `Z8_LOG_LEVEL` | `info` | Log level (trace, debug, info, warn, error) |
| `Z8_JWT_SECRET` | - | JWT signing secret. **Required** for PostgreSQL/MySQL; with SQLite, generated once and kept in `<data dir>/secrets/jwt.key`. Generate with `openssl rand -base64 32` |
| `Z8_VAULT_SECRET` | - | Encryption key for the credential vault. Falls back to `Z8_JWT_SECRET` when that is set, else generated once in `<data dir>/secrets/vault.key` |
| `Z8_NO_BROWSER` | - | Set to `1` so desktop mode doesn't open the browser |
| `POSTGRES_PASSWORD` | - | Password for the PostgreSQL user (Docker deployment) |

Precedence: real environment variables, then `.env` in the working directory,
then `<data dir>/z8run.env` written by `z8run init`. See
[`.env.example`](.env.example) for the rest: rate limits and proxy trust,
outbound (egress) policy for flows, database node limits and webhook limits.

## API

### REST Endpoints

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/health` | Health check |
| `GET` | `/api/v1/info` | Server information |
| `GET` | `/api/v1/flows` | List all flows |
| `POST` | `/api/v1/flows` | Create a new flow |
| `GET` | `/api/v1/flows/{id}` | Get flow by ID |
| `DELETE` | `/api/v1/flows/{id}` | Delete a flow |
| `POST` | `/api/v1/flows/{id}/start` | Start flow execution |
| `POST` | `/api/v1/flows/{id}/stop` | Stop flow execution |
| `POST` | `/api/v1/flows/{id}/executions/{execution_id}/retry` | Rerun a recent failed execution using the current saved flow |

Retry requires the flow owner's session and a JSON body of
`{"mode":"current_saved"}`. It starts a new execution from the beginning,
without the old input or a historical revision. Review any side effects before
retrying. It rejects successful, stopped, legacy and externally triggered
runs, current webhook/scheduled flows, and retries while the flow is active.


### Error workflow for webhook executions

Set `accepts_flow_errors: true` using `PUT /api/v1/flows/{id}` on the handler.
It must have one root node and no webhook, timer, or MQTT triggers. On a source
workflow owned by the same account, set `error_handler_id` to that handler ID
and publish the source using its start endpoint. Use `null` and republish to
clear the association. Disabling a handler stops future dispatch immediately.

Only recorded failures from a published webhook execution dispatch a handler.
Manual runs, timeouts/cancellations, errors before execution starts, and
failure-handler runs do not dispatch. The handler runs its current saved graph
and receives only event and code plus source flow, execution and trace IDs, not
request headers, body, raw errors or secrets. Dispatch is best-effort and
in-process, not a durable queue: a busy or unavailable handler is skipped.

### Call a reusable workflow from a manual run or webhook

Enable the target via `PUT /api/v1/flows/{id}` with
`{"accepts_subflow_calls":true}`. In a caller's canvas, add a node with
`data.type: "subflow"` and `data.config: {"workflow_id":"TARGET_UUID"}`.
Connect its `input` and `output` handles as usual, then start the caller.
The same-owner target must have one entry with an `input` port and one exit
with an `output` port. Links are resolved from the current saved canvases on
each manual run. Disable the target flag to prevent new calls.

The target is inlined and executes as part of the caller: it receives the
incoming message and passes its output forward, without a separate execution
record. A webhook parent freezes the expanded child graphs when published;
saved child edits do not affect its URL until the parent is republished.
Vault references are resolved at invocation, and disabling or deleting any
referenced child makes further invocations fail before execution. In webhook
subflows, only the parent may receive a trigger or send the HTTP response.
Scheduled workflows and error handlers do not support calls yet. Recursion,
foreign targets, and expansion beyond four nested calls, 256 nodes or
1,024 edges are rejected. The expanded webhook snapshot is capped at 1 MiB.

### Durable manual jobs (opt-in)

Set `Z8_MANUAL_QUEUE=1` on a **single** z8run server to enable its local worker.
`POST /api/v1/flows/{id}/jobs` returns HTTP 202 for a saved manual workflow;
`GET /api/v1/jobs/{id}` returns its state to the owner. Its execution trace ID
is the job ID. Webhooks and schedules are not queued by this feature. If the
parent workflow is edited after enqueueing, the worker fails the stale job
rather than running a different revision. Referenced subflows are resolved when
the job starts. The API does not store credentials or trigger payloads in jobs.

Queued jobs survive a restart. The database atomically leases each job once,
and the worker renews its lease while processing. An expired or ambiguous run
becomes interrupted and is **not** automatically rerun. Review possible side
effects before submitting a new job.

For a shared PostgreSQL database, run a single HTTP process with
`Z8_MANUAL_QUEUE=api` and separate `z8run serve` processes with
`Z8_MANUAL_QUEUE=worker`. Each worker runs at most one queued job at a time
and does not bind an HTTP port. Use the same PostgreSQL URL, vault/JWT secrets
and execution configuration (including plugins and egress policy). Stop
legacy worker processes before switching all processes to the new version.
SQLite continues to support only the local `Z8_MANUAL_QUEUE=1` mode.

PostgreSQL serializes leases for queued jobs of the same workflow. The job's
completion and history are fenced by the lease, and restarting the API
does not interrupt a live queued worker. Worker death, lease expiration and
ambiguous completion do not replay the job. This does not guarantee
exactly-once effects, or coordinate direct Start requests, webhooks, or
scheduled workflows across API replicas.

To exercise the API and worker in a disposable local server:
```sh
node scripts/smoke-manual-queue.mjs ./target/debug/z8run
# Linux/macOS; Z8_TEST_POSTGRES_URL must name a disposable loopback *_test DB.
node scripts/smoke-distributed-manual-queue.mjs ./target/debug/z8run
```

See the [network-isolated Docker verification](crates/z8run-api/DISTRIBUTED_MANUAL_VERIFICATION.md)
for separate API and worker addresses with one disposable PostgreSQL.

### Authenticated HTTP requests and page collection

The HTTP Request node accepts optional `auth` and `pagination` objects in
its canvas/API configuration. For example:

```json
{
  "url": "https://api.example.com/items",
  "method": "GET",
  "timeout": 10000,
  "auth": {"type": "bearer", "token": "vault:api_token"},
  "pagination": {
    "pageParam": "page", "sizeParam": "limit",
    "pageSize": 50, "startPage": 1, "maxPages": 10, "itemsPath": "data.items"
  }
}
```

Basic auth uses `{"type":"basic","username":"reader","password":"vault:api_password"}`.
For machine-to-machine APIs, the HTTP Request node also accepts this `auth`
configuration through the canvas JSON/API:

```json
{
  "type": "oauth2_client_credentials",
  "token_url": "https://issuer.example.com/oauth2/token",
  "client_id": "workflow-reader",
  "client_secret": "vault:workflow_reader_secret",
  "scope": "items.read"
}
```

Use the vault for the client secret and trust both the token issuer and the
resource API. The issuer must support OAuth client credentials with
`client_secret_basic`. The node obtains one bearer token per execution and
uses it for every page in that execution. It does not expose the issuer's
response or store the token. There is no user authorization, refresh-token
flow, or cross-execution cache. `scope` is optional. The token URL is static
with no query or fragment, and the token exchange and resource calls share
the node's total timeout.

The resource origin is fixed. Authenticated calls require HTTPS and obey
the server's egress policy; neither authenticated calls nor pagination
follow redirects.

Page collection supports GET with a numeric page parameter. Configure an empty
`itemsPath` for a top-level array. It collects results until an empty or short
page, returns the combined array in `body` and the count in `pages`, and
fails instead of returning partial results if it reaches the page, byte or
time limit. The timeout applies to the entire collection, not each page.
Maximums are 20 pages, 100 items per page, and 1 MiB total response data.

### Review a generated workflow draft

In the visual editor, save any pending changes, then open **AI draft**. Choose
create or repair, review what will be sent to the configured model, and
generate a preview. Inspect the node changes and the exact proposal before
confirming **Save reviewed draft**. If the saved canvas changed in the meantime,
generate a fresh preview. Saving does not run or republish the workflow.

`POST /api/v1/flows/{id}/drafts/preview` validates a bounded proposal and
returns the proposed canvas and its graph differences. It checks ownership
and requires the current `updated_at` from the flow detail as its
`base_updated_at`. The endpoint neither invokes a model nor saves, deploys,
or runs a flow.

A proposal contains `nodes` with `id`, `label` and an `operation`
(`{"kind":"pass"}`, `{"kind":"literal","value":...}`,
`{"kind":"extract","path":"field.subfield"}`,
`{"kind":"parse_json"}`, `{"kind":"stringify_json"}`, or
`{"kind":"map_fields","mappings":[{"from":"customer.name","to":"name"}]}`)
and `edges` with `source` and `target` node IDs. Field mapping selects up
to eight non-overlapping input paths, renames them to unique flat keys, and
omits missing fields and all unmapped data. JSON parse and stringify use the
local JSON Transform node; stringify leaves existing strings as-is.
Unknown operations, vault references,
invalid edges, cycles and stale drafts are rejected. Only the new canvas and
changed node IDs/edge counts are returned, not replaced credentials or old
configs. After review, the owner can send the `proposal` and `review_id` from
the preview plus `confirmed: true` to
`POST /api/v1/flows/{id}/drafts/apply`. The server validates the proposal
again and saves only the editable canvas if its revision still matches. It
does not start the workflow or change a published webhook. Review IDs bind
the proposal content; the owner's session is still required.

An operator can opt in to model-assisted proposals with
`Z8_DRAFT_MODEL_ENABLE=1`, `Z8_DRAFT_MODEL_URL` (a fixed HTTPS Chat
Completions URL), `Z8_DRAFT_MODEL_NAME`, and `Z8_DRAFT_MODEL_API_KEY`.
The configured provider must support JSON object responses and
`max_tokens`. It is disabled by default and never follows redirects.
The model request deadline is 20 seconds by default. An operator may set
`Z8_DRAFT_MODEL_TIMEOUT_SECS` to a whole number from 5 to 90 (e.g. `60`);
if model assistance is enabled, an invalid value fails startup rather than
silently expanding the deadline. Longer requests hold a draft slot longer and may require
a matching reverse-proxy timeout. The token and response-size limits
remain unchanged.

`Z8_DRAFT_MODEL_MAX_CONCURRENT` sets the maximum simultaneous AI draft
generations per API process: 1 to 4, default 4 if unset or empty. Other
values fail startup when model assistance is enabled. Once all slots are
taken, new preview requests receive HTTP 429 immediately, without contacting
the model or being queued by z8run. A value of 1 can suit a single-slot
local CPU model. This is not a provider quota or a shared limit across
replicas. Ending a client request does not guarantee the model stopped work.
Nothing is automatically retried, saved, run, or published.

Send `POST /api/v1/flows/{id}/drafts/generate` with
`base_updated_at`, `intent` (`create` or `repair`), `instruction`,
and `allow_model_request: true`. This sends the instruction to the
operator's configured model and may incur model charges. Do not put secrets
or customer data in the instruction. Create sends no saved graph. Repair
supports the same restricted node set and sends only anonymous node aliases,
operation kinds and wiring, not saved labels, values or credentials. Unchanged
operations can be filled back in locally. Model output is treated as untrusted;
the API returns a validated preview only, with an ownership and revision
check after the response. It does not save or run the proposal.

To verify a configured provider with one synthetic prompt, see
[the disposable AI draft probe](crates/z8run-api/AI_DRAFT_VERIFICATION.md).
It requires explicit opt-in and defaults to preview only.


`z8run validate graph.json` returns a failing exit code on malformed JSON,
cycles, duplicate node IDs or invalid edges/ports in a native core flow file.

### WebSocket

Connect to `ws://localhost:7700/ws/engine` to receive execution events as JSON messages (`flow_started`, `node_completed`, `flow_stopped`, ...). The connection is authenticated with the session cookie, and each user only receives events for their own flows.

## Built-in Nodes

z8run ships with 39 built-in nodes (the authoritative list is the `register_node_type(...)` calls in `crates/z8run-core/src/nodes/mod.rs`):

| Category | Nodes |
|---|---|
| **Input / Trigger** | HTTP In, Timer, Webhook (HMAC-SHA256 signature validation), Webhook Trigger, Cron Trigger |
| **Process** | Function, JSON Transform (parse/stringify/extract), HTTP Request (outbound), Filter |
| **Output** | Debug, HTTP Response |
| **Logic** | Switch (multi-rule routing), Delay |
| **Control flow** | If/Else, Loop |
| **Data** | Database (PostgreSQL, MySQL, SQLite), MQTT (publish/subscribe) |
| **Data engineering** | CSV, Aggregator, Batch |
| **Data shaping** | Mapper |
| **Security** | Sanitize |
| **AI** | LLM, Embeddings, Classifier, Prompt Template, Text Splitter, Vector Store, Structured Output, Summarizer, AI Agent, Image Gen, STT, TTS |
| **Integration** | Twilio (SMS/Call/Lookup), WhatsApp, CRM (HubSpot/Salesforce), Conversation Memory, Human Handoff |

### Test a saved HTTP Request

In the editor, **Test / Mock** still simulates data. For a real connectivity
check, save an HTTP Request node, open its test panel, then choose **Review real request** and confirm. The owner sees the upstream HTTP status and latency without starting
or publishing the workflow.

This check is off by default. Set `Z8_HTTP_NODE_TEST_URLS` on the server to a
comma-separated list of exact public HTTPS URLs the operator is authorized to
test (for example, `https://api.example.com/health`). Restart the server after
editing it. Only GET and HEAD, a literal URL at the usual HTTPS port, and a
credential-free saved node are supported. Select endpoints that intentionally
have no side effects. The tester sends no custom headers, cookies, Vault
secrets, request body or pagination; never follows redirects; and does not show
or store upstream headers or body. Private destinations are not enabled by
workflow egress exceptions. A successful check does not guarantee that later
authenticated or paginated execution succeeds.

### LLM response mode

In the LLM node, **Model response mode** can be Automatic (previous behavior),
Stream model response, or Wait for the full model response. For JSON configs,
use an omitted `stream`, `"stream": true`, or `"stream": false`, respectively.
Downstream nodes receive full text only after the model response completes.

Malformed, truncated, or empty text responses go to the LLM node's **Error**
port. Wire this port explicitly if the workflow should recover or send its own
HTTP response. If an error output is unhandled, the run fails; a waiting
webhook receives a generic HTTP 500 rather than a success response.

Optional loopback regression smoke (synthetic model and disposable database):

```sh
cargo build --locked -p z8run-cli
node scripts/smoke-ai-runtime.mjs ./target/debug/z8run
node scripts/smoke-ai-runtime-providers.mjs ./target/debug/z8run
```

Node.js runs the smoke harness only; it is not needed to run z8run.

### CLI models (experimental)

The **LLM** node can use **Codex CLI (isolated worker)** or **Claude Code CLI
(isolated worker)**. This is text-only, non-streaming inference, not an agent
with access to the workflow server's shell, browser, or code. The normal z8run
server does not execute either CLI and never needs their provider API keys.

Run a separate non-root Linux container/VM per provider. Do not mount the z8run
database, secrets, host home/workspace, sockets, or other project files in the
worker. Use a clean image with no administrator-configured MCP, hooks, or custom
tools, constrain network access to the chosen provider and limit the provider
key's budget. CLI flags are defense in depth, not the isolation boundary.
The worker does not inherit the server's environment, installs nothing, and
does not read a subscription login. Use a tested, pinned CLI that supports the
flags in the adapter; for Claude, bare mode requires Claude Code v2.1.286 or
later and an `ANTHROPIC_API_KEY`. Codex reads a `CODEX_API_KEY`. Load the key
and a separately generated `Z8_MODEL_CLI_TOKEN` (32–128 URL-safe characters)
through the worker's secret manager, not a workflow or command history.

```sh
# Run inside the isolated Linux worker. Use one instance per provider.
z8run model-cli --provider codex --executable /absolute/path/to/codex --acknowledge-isolated-worker
z8run model-cli --provider claude --executable /absolute/path/to/claude --acknowledge-isolated-worker
```

The worker binds to `127.0.0.1:7710`. For a separate host, access it only through
an authenticated private HTTPS proxy (do not publish the worker); restrict the
z8run outbound allowlist to the approved proxy. In the LLM node, set **Base
Url** to the worker's `/v1` base and use a Vault reference to the **bridge
token** in **Api Key**. Do not put the real provider key in z8run. The worker
runs at most one request at a time, has a bounded request and response size,
and times out after 25 seconds by default. Set the LLM/webhook timeouts
accordingly. Prompts go to the selected model provider when that workflow runs.

On Linux, a local smoke test uses a synthetic CLI with no account or external
requests:

```sh
cargo build --locked -p z8run-cli
rustc --edition 2024 scripts/fixtures/model-cli-test-double.rs -o ./target/model-cli-test-double
node scripts/smoke-model-cli.mjs ./target/debug/z8run ./target/model-cli-test-double
```

## Roadmap

- [x] Core engine with DAG validation and topological scheduling
- [x] REST API (Axum 0.8)
- [x] SQLite / PostgreSQL persistence
- [x] Visual node editor (React Flow + Zustand + Tailwind)
- [x] 39 built-in nodes (HTTP In/Out/Request, Debug, Function, Switch, Filter, Delay, Timer, Webhook, JSON Transform, Database, MQTT, CSV, Aggregator, Batch, Mapper, Sanitize, If/Else, Loop, triggers + 12 AI nodes)
- [x] Real-time WebSocket execution events
- [x] Namespaced hook routes (`/hook/{flow_id}/{path}`)
- [x] Smart config UI (dropdowns, password fields, code editors)
- [x] Multi-database support (PostgreSQL, MySQL, SQLite)
- [x] Flow management UI (list, create, delete from browser)
- [x] Deploy & test from UI (save, deploy, stop buttons)
- [x] Authentication & multi-user (JWT + argon2)
- [x] Credential vault (AES-256-GCM encrypted connections)
- [x] Flow import/export (JSON)
- [x] WASM plugin execution (wasmtime sandbox with capabilities)
- [x] MQTT node (publish/subscribe with TLS)
- [x] AI suite: LLM, Embeddings, Classifier, Prompt Template, Text Splitter, Vector Store, Structured Output, Summarizer, AI Agent, Image Gen
- [x] Docker deployment (multi-stage build, GHCR registry)
- [x] CI/CD pipeline (GitHub Actions: build, test, deploy, release)
- [x] Domain setup with Cloudflare (landing + app subdomains)
- [x] Plugin install/remove CLI (`z8run plugin install`, `z8run plugin remove`)
- [x] Standalone binary with embedded editor, including Windows (`--features embed-ui`, desktop mode, `z8run init`)
- [ ] Undo/redo in the flow editor
- [ ] Flow duplication
- [ ] Node search/filter in the palette
- [ ] Rate limiting on the API
- [ ] Integration tests
- [ ] MySQL storage adapter
- [ ] Plugin marketplace
- [ ] Helm chart for Kubernetes

## Contributing

z8run is in early development. Contributions, ideas, and feedback are welcome!

1. Fork the repository
2. Create your feature branch (`git checkout -b feature/amazing-feature`)
3. Commit your changes (`git commit -m 'Add amazing feature'`)
4. Push to the branch (`git push origin feature/amazing-feature`)
5. Open a Pull Request

## Security

If you discover a security vulnerability, please email **security@z8run.org** instead of opening a public issue. We take security seriously and will respond promptly.

## License

z8run is dual-licensed under [Apache 2.0](LICENSE-APACHE) and [MIT](LICENSE-MIT). You may choose either license.

## Support

- Website: [z8run.org](https://z8run.org)
- Email: [hello@z8run.org](mailto:hello@z8run.org)
- GitHub Issues: [z8run/z8run/issues](https://github.com/z8run/z8run/issues)
- Sponsor: [GitHub Sponsors](https://github.com/sponsors/z8run)

---

<p align="center">
  Built with Rust and a lot of coffee.<br/><br/>
  If you find z8run useful, please consider giving it a <a href="https://github.com/z8run/z8run">star on GitHub</a> - it helps others discover the project.
</p>
