import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

if (!process.argv[2]) throw new Error("Usage: node scripts/smoke-manual-queue.mjs /path/to/z8run");
const testDb = process.env.Z8_TEST_POSTGRES_URL;
if (testDb) {
  const url = new URL(testDb);
  assert.ok(["127.0.0.1", "localhost", "[::1]"].includes(url.hostname) && /^\/\w+_test$/.test(url.pathname),
    "The optional database must be a disposable PostgreSQL database on loopback.");
}
const listener = net.createServer().listen({ host: "127.0.0.1", port: 0 });
await once(listener, "listening");
const { port } = listener.address();
await new Promise((resolve, reject) => listener.close((error) => error ? reject(error) : resolve()));

const dir = await mkdtemp(join(tmpdir(), "z8run-queue-"));
const base = `http://127.0.0.1:${port}`;
const binary = resolve(process.argv[2]);
const app = spawn(binary, ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: dir,
  env: {
    PATH: process.env.PATH, Z8_DATA_DIR: dir, Z8_NO_BROWSER: "1", Z8_MANUAL_QUEUE: "1",
    ...(testDb ? {
      Z8_DB_URL: testDb,
      Z8_JWT_SECRET: randomBytes(32).toString("base64"),
      Z8_VAULT_SECRET: randomBytes(32).toString("base64"),
    } : {}),
  },
  stdio: "ignore",
});
const closed = once(app, "close");
try {
  await once(app, "spawn");
  const fetchLocal = (path, init) => fetch(base + path, { signal: AbortSignal.timeout(5000), ...init });
  let healthy = false;
  for (let i = 0; i < 100 && app.exitCode === null; i++) {
    try { if ((await fetchLocal("/api/v1/health")).ok) { healthy = true; break; } } catch {}
    await sleep(100);
  }
  assert.ok(healthy, "Disposable z8run server did not start");

  const post = (path, body, cookie) => fetchLocal(path, {
    method: "POST",
    headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
    body: JSON.stringify(body),
  });
  const registered = await post("/auth/register", {
    email: "migration@example.test", username: "migration", password: "Smoke-test-only-3!",
  });
  assert.ok(registered.ok, `Register returned ${registered.status}`);
  const cookie = registered.headers.getSetCookie().find((value) => value.startsWith("z8_session="))?.split(";")[0];
  assert.ok(cookie, "Registration did not return a session cookie");

  const other = await post("/auth/register", {
    email: "other@example.test", username: "other", password: "Smoke-test-only-4!",
  });
  const alien = other.headers.getSetCookie().find((value) => value.startsWith("z8_session="))?.split(";")[0];
  assert.ok(alien);

  const put = (path, body, auth = cookie) => fetchLocal(path, {
    method: "PUT", headers: { "content-type": "application/json", cookie: auth }, body: JSON.stringify(body),
  });
  const create = async (kind, config = {}) => {
    const made = await post("/api/v1/flows", { name: "Queue smoke" }, cookie);
    assert.ok(made.ok);
    const { id } = await made.json();
    const saved = await put(`/api/v1/flows/${id}`, {
      canvas_nodes: [{ id: "node", data: { type: kind, config } }], canvas_edges: [],
    });
    assert.ok(saved.ok);
    return id;
  };
  const enqueue = async (flow) => {
    const response = await post(`/api/v1/flows/${flow}/jobs`, {}, cookie);
    assert.equal(response.status, 202);
    const job = await response.json();
    assert.equal(job.state, "queued");
    return job.id;
  };
  const get = async (path, auth = cookie) => fetchLocal(path, { headers: { cookie: auth } });
  const waitState = async (id, accepted) => {
    for (let attempt = 0; attempt < 100; attempt++) {
      const response = await get(`/api/v1/jobs/${id}`);
      assert.equal(response.status, 200);
      const job = await response.json();
      if (accepted.includes(job.state)) return job.state;
      await sleep(50);
    }
    throw new Error("Workflow job did not reach the expected state");
  };

  const busyFlow = await create("delay", { delayMs: 1700 });
  const busy = await enqueue(busyFlow);
  assert.equal(await waitState(busy, ["leased"]), "leased");
  assert.equal((await post(`/api/v1/flows/${busyFlow}/jobs`, {}, alien)).status, 404);
  assert.equal((await get(`/api/v1/jobs/${busy}`, alien)).status, 404);

  const staleFlow = await create("function", { outputValue: { ok: true } });
  const stale = await enqueue(staleFlow);
  assert.equal((await put(`/api/v1/flows/${staleFlow}`, { name: "Changed after enqueue" })).status, 200);
  assert.equal(await waitState(busy, ["completed"]), "completed");
  assert.equal(await waitState(stale, ["failed"]), "failed");
  assert.deepEqual((await (await get(`/api/v1/flows/${staleFlow}/executions`)).json()).executions, []);

  const done = await enqueue(staleFlow);
  assert.equal(await waitState(done, ["completed"]), "completed");
  let found = false;
  for (let attempt = 0; attempt < 40; attempt++) {
    const { executions } = await (await get(`/api/v1/flows/${staleFlow}/executions`)).json();
    if (executions.some((run) => run.trace_id === done && run.status === "completed")) {
      found = true;
      break;
    }
    await sleep(50);
  }
  assert.ok(found, "Completed job must use the same ID as its engine trace");
  const broken = await create("nonexistent-queue-test-type");
  assert.equal(await waitState(await enqueue(broken), ["failed"]), "failed");
  const webhook = await create("webhook-trigger");
  assert.equal((await post(`/api/v1/flows/${webhook}/jobs`, {}, cookie)).status, 400);
  console.log("Queued jobs executed; stale revision, foreign access and webhook submission were rejected.");
} finally {
  if (app.exitCode === null) app.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(dir, { recursive: true, force: true });
}
