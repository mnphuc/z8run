import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

assert.ok(process.argv[2], "Usage: node scripts/smoke-distributed-manual-queue.mjs /path/to/z8run");
const database = new URL(process.env.Z8_TEST_POSTGRES_URL ?? "");
assert.ok(
  ["postgres:", "postgresql:"].includes(database.protocol) &&
    ["127.0.0.1", "localhost", "[::1]"].includes(database.hostname) &&
    /^\/\w+_test$/.test(database.pathname),
  "Use a disposable PostgreSQL database on loopback with a name ending in _test.",
);

const binary = resolve(process.argv[2]);
const dir = await mkdtemp(join(tmpdir(), "z8run-multi-worker-"));
const hits = [];
const sink = createServer((request, response) => {
  hits.push(request.url);
  response.writeHead(200, { "content-type": "application/json" });
  response.end("{}");
}).listen(0, "127.0.0.1");
await once(sink, "listening");
const sinkUrl = `http://127.0.0.1:${sink.address().port}`;
const probe = createServer().listen(0, "127.0.0.1");
await once(probe, "listening");
const port = probe.address().port;
await new Promise((resolve) => probe.close(resolve));

const children = [];
const logs = [];
const env = {
  PATH: process.env.PATH, Z8_DATA_DIR: dir, Z8_NO_BROWSER: "1", Z8_RATE_LIMIT_API: "0",
  Z8_DB_URL: database.toString(),
  Z8_JWT_SECRET: randomBytes(32).toString("base64"),
  Z8_VAULT_SECRET: randomBytes(32).toString("base64"),
  Z8_EGRESS_POLICY: "strict", Z8_EGRESS_ALLOW: "127.0.0.1",
};
const launch = (role) => {
  const child = spawn(binary, ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
    cwd: dir,
    env: { ...env, Z8_MANUAL_QUEUE: role },
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stdout.on("data", (text) => logs.push(`${role}: ${text}`));
  child.stderr.on("data", (text) => logs.push(`${role}: ${text}`));
  child.done = once(child, "close");
  // Attach immediately so a missing binary does not reject an unhandled promise.
  child.done.catch(() => {});
  children.push(child);
  return child;
};
const kill = async (child) => {
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
  await child.done;
};
const until = async (label, check, timeoutMs = 10_000) => {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(100);
  }
  throw new Error(`Timed out: ${label}`);
};

let cookie;
const fetchLocal = (path, method = "GET", body) => fetch(`http://127.0.0.1:${port}${path}`, {
  method,
  body: body === undefined ? undefined : JSON.stringify(body),
  headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
  signal: AbortSignal.timeout(2000),
});
const startApi = async () => {
  const api = launch("api");
  await until("API ready", async () => {
    assert.equal(api.exitCode, null);
    try { return (await fetchLocal("/api/v1/health")).ok; } catch { return false; }
  });
  return api;
};
const makeFlow = async (name, nodes, edges = []) => {
  const created = await fetchLocal("/api/v1/flows", "POST", { name });
  assert.equal(created.status, 200);
  const { id } = await created.json();
  assert.equal((await fetchLocal(`/api/v1/flows/${id}`, "PUT", {
    canvas_nodes: nodes, canvas_edges: edges,
  })).status, 200);
  return id;
};
const enqueue = async (flow) => {
  const result = await fetchLocal(`/api/v1/flows/${flow}/jobs`, "POST", {});
  assert.equal(result.status, 202);
  return (await result.json()).id;
};
const queueState = async (job) => {
  const result = await fetchLocal(`/api/v1/jobs/${job}`);
  assert.equal(result.status, 200);
  return (await result.json()).state;
};
const executionStatus = async (flow, job) => {
  const result = await fetchLocal(`/api/v1/flows/${flow}/executions`);
  assert.equal(result.status, 200);
  return (await result.json()).executions.find((run) => run.trace_id === job)?.status;
};
const request = (path) => ({
  id: "sink",
  data: {
    type: "http-request",
    config: { url: `${sinkUrl}${path}`, method: "POST" },
    outputs: [{ id: "response", type: "any" }],
  },
});

try {
  let api = await startApi();
  const identity = randomBytes(8).toString("hex");
  const registered = await fetchLocal("/auth/register", "POST", {
    email: `${identity}@example.test`, username: `test_${identity}`, password: "Disposable-workflow-only-1!",
  });
  assert.ok(registered.ok, "Register smoke user");
  cookie = registered.headers.getSetCookie().find((value) => value.startsWith("z8_session="))?.split(";")[0];
  assert.ok(cookie);

  const crashFlow = await makeFlow("Interrupted after effect", [
    request("/interrupted"),
    { id: "wait", data: { type: "delay", config: { delayMs: 60000 } } },
  ], [{ source: "sink", sourceHandle: "response", target: "wait", targetHandle: "input" }]);
  const okFlow = await makeFlow("Completes on surviving worker", [request("/survivor")]);
  const crashJob = await enqueue(crashFlow);
  await sleep(650);
  assert.equal(await queueState(crashJob), "queued", "API-only must not take queue leases");

  const first = launch("worker");
  await until("first worker wrote side effect", () => hits.includes("/interrupted"));
  await until("first worker persisted history", async () => await executionStatus(crashFlow, crashJob) === "running");

  // API restart must leave the worker lease and running history untouched.
  await kill(api);
  api = await startApi();
  assert.equal(await queueState(crashJob), "leased");
  assert.equal(await executionStatus(crashFlow, crashJob), "running");

  const second = launch("worker");
  const okJob = await enqueue(okFlow);
  await until("second worker ran independent job", async () => await queueState(okJob) === "completed");
  await until("survivor history completed", async () => await executionStatus(okFlow, okJob) === "completed");
  assert.equal(await queueState(crashJob), "leased", "survivor worked while first job was active");
  assert.equal(second.exitCode, null, "worker does not try to take the API's port");

  await kill(first);
  await until("crashed job lease expired", async () => await queueState(crashJob) === "interrupted", 42_000);
  assert.equal(await executionStatus(crashFlow, crashJob), "stopped");
  await sleep(650);
  assert.deepEqual(hits, ["/interrupted", "/survivor"], "interrupted side effect is not replayed");

  const another = await enqueue(okFlow);
  await until("second worker still consumes jobs after crash", async () => await queueState(another) === "completed");
  assert.deepEqual(hits, ["/interrupted", "/survivor", "/survivor"]);
  console.log("Two independent workers passed PostgreSQL lease/history, API restart, and crash-without-replay checks.");
} catch (error) {
  console.error(logs.join("").slice(-8000));
  throw error;
} finally {
  await Promise.allSettled(children.map(kill));
  await new Promise((resolve) => sink.close(resolve));
  await rm(dir, { recursive: true, force: true });
}
