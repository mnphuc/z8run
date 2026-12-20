import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import net from "node:net";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

assert.ok(process.argv[2], "Usage: node scripts/smoke-workflow-core.mjs /path/to/z8run");
const testDb = process.env.Z8_TEST_POSTGRES_URL;
if (testDb) {
  const u = new URL(testDb);
  assert.ok(["postgres:", "postgresql:"].includes(u.protocol)
    && ["127.0.0.1", "localhost", "[::1]"].includes(u.hostname)
    && /^\/\w+_test$/.test(u.pathname) && !u.search,
  "The optional database must be a disposable PostgreSQL database on loopback.");
}

const portCheck = net.createServer().listen({ host: "127.0.0.1", port: 0 });
await once(portCheck, "listening");
const { port } = portCheck.address();
await new Promise((ok, bad) => portCheck.close((e) => e ? bad(e) : ok()));
const dir = await mkdtemp(join(tmpdir(), "z8run-workflow-"));
const serverEnv = {
  PATH: process.env.PATH, Z8_DATA_DIR: dir, Z8_NO_BROWSER: "1",
  Z8_EGRESS_POLICY: "strict", Z8_EGRESS_ALLOW: "127.0.0.1",
  ...(testDb ? {
    Z8_DB_URL: testDb,
    Z8_JWT_SECRET: randomBytes(32).toString("base64"),
    Z8_VAULT_SECRET: randomBytes(32).toString("base64"),
  } : {}),
};
let runtime;
async function startServer() {
  assert.equal(runtime, undefined);
  const child = spawn(resolve(process.argv[2]), ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
    cwd: dir, env: serverEnv, stdio: "ignore",
  });
  const closed = once(child, "close");
  closed.catch(() => {});
  runtime = { child, closed };
  await once(child, "spawn");
  for (let i = 0; i < 120 && child.exitCode === null && child.signalCode === null; i++) {
    try { if ((await req("/api/v1/health")).ok) return; } catch {}
    await sleep(100);
  }
  assert.fail("Disposable z8run did not start");
}
async function stopServer(signal = "SIGTERM") {
  if (!runtime) return;
  const { child, closed } = runtime;
  if (child.exitCode === null && child.signalCode === null) child.kill(signal);
  await Promise.race([closed, sleep(4000, undefined, { ref: false }).then(() => {
    assert.fail("Disposable z8run did not stop");
  })]);
  runtime = undefined;
}
const req = (path, method = "GET", data, cookie) => fetch(`http://127.0.0.1:${port}${path}`, {
  method, signal: AbortSignal.timeout(8000),
  headers: { ...(data === undefined ? {} : { "content-type": "application/json" }), ...(cookie ? { cookie } : {}) },
  body: data === undefined ? undefined : JSON.stringify(data),
});
const node = (id, type, config = {}) => ({ id, data: { type, config, label: id } });
const wire = (source, target, sourceHandle = "output") => ({ source, target, sourceHandle });
const suffix = randomBytes(5).toString("hex");
// Release neither synthetic upstream response until both hook executions
// are waiting. Then release one and wait for its client before the other.
const blocked = [];
const barrier = createServer(async (request, response) => {
  try {
    let payload = "";
    for await (const chunk of request) payload += chunk;
    const { marker } = JSON.parse(payload);
    const branch = { "/accepted": "accepted", "/rejected": "rejected" }[request.url];
    if (request.method !== "POST" || !branch || !/^fixture-[0-3]$/.test(marker)) {
      response.writeHead(400).end();
      return;
    }
    blocked.push({ marker, branch, release: () => {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ marker, branch }));
    } });
  } catch {
    response.writeHead(400).end();
  }
}).listen(0, "127.0.0.1");
try {
  await once(barrier, "listening");
  await startServer();
  const register = async (kind) => {
    const username = kind + suffix;
    const response = await req("/auth/register", "POST", {
      username, email: `${username}@example.test`, password: "Local-smoke-fixture-2026!",
    });
    assert.equal(response.status, 200);
    const cookie = response.headers.getSetCookie().find((s) => s.startsWith("z8_session="))?.split(";")[0];
    assert.ok(cookie);
    return cookie;
  };
  const owner = await register("owner");
  const other = await register("other");
  const body = async (res, expected = 200) => {
    const value = await res.json();
    assert.equal(res.status, expected, JSON.stringify(value));
    return value;
  };
  const call = (path, method, data) => req(path, method, data, owner);
  const save = (path, nodes, edges) => call(path, "PUT", { canvas_nodes: nodes, canvas_edges: edges }).then((r) => body(r));
  const create = async (name, nodes, edges) => {
    const { id } = await body(await call("/api/v1/flows", "POST", { name }));
    assert.match(id, /^[a-f\d-]{36}$/i);
    const path = `/api/v1/flows/${id}`;
    await save(path, nodes, edges);
    return { id, path };
  };
  const awaitRun = async (path, test) => {
    for (let i = 0; i < 100; i++) {
      const history = await body(await call(`${path}/executions`));
      const run = history.executions.find((e) => e.status !== "running" && test(e));
      if (run) return run;
      await sleep(35);
    }
    assert.fail("Execution was not visible");
  };

  // A representative intake: route by a real POST field and return a deliberate
  // status/body from exactly the selected branch. No network actions in the graph.
  const intake = await create("Intake", [
    node("receive", "webhook-trigger", { method: "POST", path: "/intake" }),
    node("validate", "if-else", { field: "body.reference", operator: "is_not_empty" }),
    node("accept", "function", { outputValue: { accepted: true } }),
    node("reject", "function", { outputValue: { accepted: false, error: "reference_required" } }),
    node("created", "http-out", { statusCode: 201 }),
    node("invalid", "http-out", { statusCode: 422 }),
  ], [
    wire("receive", "validate"), wire("validate", "accept", "true"), wire("validate", "reject", "false"),
    wire("accept", "created"), wire("reject", "invalid"),
  ]);
  const hook = `/hook/${intake.id}/intake`;
  assert.ok(!(await req(hook, "POST", {})).ok, "Saving a canvas must not expose a hook");
  await body(await call(`${intake.path}/start`, "POST"));
  assert.deepEqual(await body(await req(hook, "POST", { reference: "example", extra: "do-not-echo" }), 201), { accepted: true });
  assert.deepEqual(await body(await req(hook, "POST", { extra: "do-not-echo" }), 422),
    { accepted: false, error: "reference_required" });

  assert.deepEqual(await body(await req(hook, "POST", { reference: "" }), 422),
    { accepted: false, error: "reference_required" });

  // Same published graph, overlapping real requests with different input
  // and response destinations. A local barrier guarantees overlap without
  // relying on elapsed time or throttling the server.
  const upstream = `http://127.0.0.1:${barrier.address().port}`;
  const concurrent = await create("Concurrent intake", [
    node("receive", "webhook-trigger", { method: "POST", path: "/overlap" }),
    node("validate", "if-else", { field: "body.reference", operator: "is_not_empty" }),
    node("accept", "http-request", { url: upstream + "/accepted", method: "POST", bodyPath: "body", timeout: 6000 }),
    node("reject", "http-request", { url: upstream + "/rejected", method: "POST", bodyPath: "body", timeout: 6000 }),
    node("accepted-json", "json", { action: "extract", path: "body" }),
    node("rejected-json", "json", { action: "extract", path: "body" }),
    node("created", "http-out", { statusCode: 201 }),
    node("invalid", "http-out", { statusCode: 422 }),
  ], [
    wire("receive", "validate"), wire("validate", "accept", "true"), wire("validate", "reject", "false"),
    wire("accept", "accepted-json", "response"), wire("reject", "rejected-json", "response"),
    wire("accepted-json", "created"), wire("rejected-json", "invalid"),
  ]);
  await body(await call(`${concurrent.path}/start`, "POST"));
  const concurrentHook = `/hook/${concurrent.id}/overlap`;
  for (const first of [0, 1]) {
    const inputs = [
      { request: { reference: "example", marker: `fixture-${first * 2}` }, status: 201, branch: "accepted" },
      { request: { marker: `fixture-${first * 2 + 1}` }, status: 422, branch: "rejected" },
    ];
    const replies = inputs.map(({ request }) => req(concurrentHook, "POST", request));
    // Attach handlers immediately so fixture failure still tears down cleanly.
    replies.forEach((reply) => reply.catch(() => {}));
    for (let i = 0; blocked.length < 2 && i < 160; i++) await sleep(25);
    assert.equal(blocked.length, 2, "both hook runs reached the loopback barrier before either response");
    const arrivals = blocked.splice(0);
    for (const index of [first, 1 - first]) {
      const { request, status, branch } = inputs[index];
      const arrived = arrivals.find((item) => item.marker === request.marker && item.branch === branch);
      assert.ok(arrived, "each branch received its own synthetic JSON input");
      arrived.release();
      assert.deepEqual(await body(await replies[index], status), { marker: request.marker, branch });
    }
  }
  let history;
  for (let i = 0; i < 100; i++) {
    history = await body(await call(`${concurrent.path}/executions`));
    if (history.executions.length === 4 && history.executions.every((e) => e.status === "completed")) break;
    await sleep(25);
  }
  assert.equal(history.executions.length, 4);
  assert.equal(new Set(history.executions.map((e) => e.id)).size, 4);
  assert.equal(new Set(history.executions.map((e) => e.trace_id)).size, 4);
  assert.ok(history.executions.every((e) => e.status === "completed" && !e.no_trigger_payload));
  assert.equal((await req(`${concurrent.path}/executions`, "GET", undefined, other)).status, 404);

  // A separate, input-free manual workflow can be retried by its owner.
  // This must not be confused with replaying an original webhook payload.
  const sandbox = await create("Local parsing", [
    node("sample", "function", { outputValue: { unexpected: true } }),
    node("parse", "csv", { action: "parse" }),
  ], [wire("sample", "parse")]);
  const started = await body(await call(`${sandbox.path}/start`, "POST"));
  const failed = await awaitRun(sandbox.path, (e) => e.trace_id === started.trace_id);
  assert.equal(failed.status, "error");
  assert.match(failed.error ?? "", /CSV parse expects a string/);
  assert.equal(failed.no_trigger_payload, true);
  const retry = `${sandbox.path}/executions/${failed.id}/retry`;
  const retryRequest = { mode: "current_saved" };
  assert.equal((await req(retry, "POST", retryRequest, other)).status, 404);
  await save(sandbox.path, [
    node("sample", "function", { outputValue: "status,count\nready,1\n" }),
    node("parse", "csv", { action: "parse" }),
  ], [wire("sample", "parse")]);
  const retried = await body(await call(retry, "POST", retryRequest));
  assert.equal(retried.retry_of, failed.id);
  assert.notEqual(retried.trace_id, started.trace_id);
  assert.equal((await awaitRun(sandbox.path, (e) => e.trace_id === retried.trace_id)).status, "completed");
  // New canvas, route and response are stored but must not go live on restart.
  const draftRoute = "/intake-next";
  const draftHook = `/hook/${intake.id}${draftRoute}`;
  await save(intake.path, [
    node("receive", "webhook-trigger", { method: "POST", path: draftRoute }),
    node("transform", "function", { template: { version: "v2", reference: "{body.reference}" } }),
    node("reply", "http-out", { statusCode: 202 }),
  ], [wire("receive", "transform"), wire("transform", "reply")]);
  const assertDraftIsNotPublished = async () => {
    assert.deepEqual(
      await body(await req(hook, "POST", { reference: "synthetic" }), 201), { accepted: true },
    );
    assert.equal((await req(draftHook, "POST", { reference: "synthetic" })).status, 404);
  };
  await assertDraftIsNotPublished();
  await stopServer();
  await startServer();
  await assertDraftIsNotPublished();
  const saved = await body(await call(intake.path));
  assert.equal(saved.canvas_nodes[0].data.config.path, draftRoute, "editable draft survives too");
  assert.equal((await req(intake.path, "GET", undefined, other)).status, 404);
  assert.equal((await req(`${intake.path}/executions`, "GET", undefined, other)).status, 404);
  assert.equal((await req(`${intake.path}/start`, "POST", undefined, other)).status, 404);
  assert.equal((await req(`${intake.path}/stop`, "POST", undefined, other)).status, 404);
  await assertDraftIsNotPublished();

  // Only the owner's explicit publish replaces the old route and response.
  await body(await call(`${intake.path}/start`, "POST"));
  assert.equal((await req(hook, "POST", { reference: "synthetic" })).status, 404);
  assert.deepEqual(
    await body(await req(draftHook, "POST", { reference: "synthetic" }), 202),
    { version: "v2", reference: "synthetic" },
  );
  await body(await call(`${intake.path}/stop`, "POST"));
  for (const path of [hook, draftHook]) {
    assert.equal((await req(path, "POST", {})).status, 404);
  }
  await stopServer();
  await startServer();
  for (const path of [hook, draftHook]) {
    assert.equal((await req(path, "POST", {})).status, 404, "stopped routes stay stopped on restart");
  }
  console.log(`Workflow core on ${testDb ? "PostgreSQL" : "SQLite"}: published webhook versions, overlapping responses, restart and stop, owner isolation, and manual retry.`);
} finally {
  try { await stopServer("SIGKILL"); } catch {}
  await new Promise((resolve) => {
    barrier.close(resolve);
    barrier.closeAllConnections();
  });
  await rm(dir, { recursive: true, force: true });
}
