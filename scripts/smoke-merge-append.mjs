import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

assert.ok(process.argv[2], "Usage: node scripts/smoke-merge-append.mjs /path/to/z8run");
const listen = createServer().listen(0, "127.0.0.1");
await once(listen, "listening");
const { port } = listen.address();
await new Promise((done) => listen.close(done));
const root = await mkdtemp(resolve(tmpdir(), "z8-merge-"));
const base = `http://127.0.0.1:${port}`;
const child = spawn(resolve(process.argv[2]), ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: root,
  env: { PATH: "", SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR,
    Z8_DATA_DIR: root, Z8_NO_BROWSER: "1", Z8_EGRESS_POLICY: "strict" },
  stdio: "ignore",
});
const closed = once(child, "close");
let cookie, ws;
function request(path, method = "GET", data) {
  return fetch(base + path, {
    method, signal: AbortSignal.timeout(5_000),
    headers: {
      ...(cookie ? { cookie } : {}),
      ...(data === undefined ? {} : { "content-type": "application/json" }),
    },
    ...(data === undefined ? {} : { body: JSON.stringify(data) }),
  });
}
const ports = (names) => names.map((id) => ({ id, name: id, type: "any" }));
const node = (id, type, config, inputs, outputs) => ({
  id, type: "z8node", position: { x: 0, y: 0 },
  data: { type, label: id, config, inputs: ports(inputs), outputs: ports(outputs) },
});
const edge = (source, target, targetHandle = "input") => ({
  id: `${source}-${target}-${targetHandle}`, source, target, sourceHandle: "output", targetHandle,
});
function document(connected) {
  return { export_format: 1, flow: {
    name: "Merge Append smoke",
    canvas_nodes: [
      node("hook", "webhook-trigger", { method: "POST", path: "/append", authType: "none" }, [], ["output"]),
      node("extract-a", "json", { action: "extract", path: "body.a" }, ["input"], ["output"]),
      node("extract-b", "json", { action: "extract", path: "body.b" }, ["input"], ["output"]),
      node("extra-a", "debug", { logPayload: false }, ["input"], ["output"]),
      node("split-a", "split-out", { field: "lines", itemField: "line", includeFields: "orderId" }, ["input"], ["output"]),
      node("split-b", "split-out", { field: "lines", itemField: "line", includeFields: "orderId" }, ["input"], ["output"]),
      node("merge", "merge-append", {}, ["input-1", "input-2"], ["output"]),
      node("map", "mapper", { mappings: [{ from: "orderId", to: "seenOrder" }, { from: "line.sku", to: "seenSku" }] }, ["input"], ["output"]),
      node("debug", "debug", {}, ["input"], []),
      node("respond", "http-out", { statusCode: 200 }, ["input"], []),
    ],
    canvas_edges: [
      edge("hook", "extract-a"), edge("hook", "extract-b"), edge("hook", "respond"),
      edge("extract-a", "extra-a"), edge("extra-a", "split-a"), edge("extract-b", "split-b"),
      ...(connected ? [edge("split-b", "merge", "input-2")] : []),
      edge("split-a", "merge", "input-1"), edge("merge", "map"), edge("map", "debug"),
    ],
  } };
}
const events = [];
const order = (orderId, skus) => ({ orderId, lines: skus.map((sku) => ({ sku })) });
async function collect(id, a, b) {
  const since = events.length;
  const reply = await request(`/hook/${id}/append`, "POST", { a, b });
  assert.ok(reply.ok, await reply.text());
  for (let i = 0; i < 100; i++) {
    const run = events.slice(since).filter((event) => event.flow_id === id);
    const failed = run.find((event) => event.type === "flow_error");
    assert.ok(!failed, failed?.error);
    if (run.some((event) => event.type === "flow_completed")) {
      return run.filter(({ type, payload }) => type === "message_sent" && payload?.seenOrder)
        .map(({ payload }) => [payload.seenOrder, payload.seenSku]);
    }
    await sleep(25);
  }
  assert.fail("No successful terminal event");
}
async function importFlow(connected) {
  const imported = await request("/api/v1/flows/import", "POST", document(connected));
  assert.ok(imported.ok, await imported.clone().text());
  const flow = await imported.json();
  assert.equal(flow.status, "idle");
  return flow.id;
}
try {
  let ready = false;
  for (let i = 0; i < 120 && child.exitCode === null; i++) {
    try { if ((await request("/api/v1/health")).ok) { ready = true; break; } } catch {}
    await sleep(50);
  }
  assert.ok(ready, "Disposable z8run did not start");
  const registered = await request("/auth/register", "POST", {
    username: "merge_smoke", email: "merge@example.test", password: randomBytes(24).toString("hex"),
  });
  assert.ok(registered.ok);
  cookie = registered.headers.getSetCookie().find((c) => c.startsWith("z8_session="))?.split(";")[0];
  assert.ok(cookie);
  ws = new WebSocket(`ws://127.0.0.1:${port}/ws/engine`, ["z8.jwt", cookie.slice("z8_session=".length)]);
  ws.addEventListener("message", (event) => events.push(JSON.parse(event.data)));
  await once(ws, "open", { signal: AbortSignal.timeout(5_000) });

  const id = await importFlow(true);
  const start = await request(`/api/v1/flows/${id}/start`, "POST", {});
  assert.ok(start.ok, await start.text());
  assert.deepEqual(await collect(id, order("A", ["shared", "extra"]), order("B", ["shared"])),
    [["A", "shared"], ["A", "extra"], ["B", "shared"]]);
  assert.deepEqual(await collect(id, order("A", []), order("B", ["shared"])), [["B", "shared"]]);
  assert.deepEqual(await collect(id, order("A", ["shared"]), order("B", [])), [["A", "shared"]]);
  assert.deepEqual(await collect(id, order("A", []), order("B", [])), []);

  const invalid = await importFlow(false);
  const invalidStart = await request(`/api/v1/flows/${invalid}/start`, "POST", {});
  if (invalidStart.ok) {
    const since = events.length;
    const result = await request(`/hook/${invalid}/append`, "POST", { a: order("A", ["shared"]), b: order("B", []) });
    assert.ok(!result.ok, await result.text());
    assert.ok(!events.slice(since).some((e) => e.flow_id === invalid && e.type === "flow_completed"));
  } else {
    assert.match(await invalidStart.text(), /merge|input-2/i);
  }
  console.log("Merge Append: ordered rows, correct source order IDs, connected empty branches and unconnected port verified.");
} finally {
  ws?.close();
  if (child.exitCode === null) child.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(root, { recursive: true, force: true });
}
