import assert from "node:assert/strict";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import net from "node:net";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

if (!process.argv[2]) throw new Error("Usage: node scripts/smoke-http-pagination.mjs /path/to/z8run");
const listener = net.createServer().listen({ host: "127.0.0.1", port: 0 });
await once(listener, "listening");
const { port } = listener.address();
await new Promise((resolve, reject) => listener.close((error) => error ? reject(error) : resolve()));

const pathHits = [];
const captured = [];
const mock = createServer(async (request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  pathHits.push([request.method, url.pathname, url.search]);
  if (request.method === "GET" && url.pathname === "/items") {
    const page = Number(url.searchParams.get("page"));
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ data: { items: page === 1 ? [1, 2] : [3] } }));
  } else if (request.method === "POST" && url.pathname === "/capture") {
    let body = "";
    for await (const chunk of request) body += chunk;
    captured.push(JSON.parse(body));
    response.end("{}");
  } else {
    response.writeHead(404).end();
  }
}).listen(0, "127.0.0.1");
await once(mock, "listening");
const mockBase = `http://127.0.0.1:${mock.address().port}`;
const dir = await mkdtemp(join(tmpdir(), "z8run-pagination-"));
const base = `http://127.0.0.1:${port}`;
const binary = resolve(process.argv[2]);
const app = spawn(binary, ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: dir,
  env: { PATH: process.env.PATH, Z8_DATA_DIR: dir, Z8_NO_BROWSER: "1", Z8_EGRESS_POLICY: "strict", Z8_EGRESS_ALLOW: "127.0.0.1" },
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

  const run = async (nodeConfig, outputPort, expectedCaptures) => {
    const toNode = (id, config) => ({
      id, data: {
        type: "http-request", config, inputs: [{id:"input",type:"any"}],
        outputs: [{id:"response",type:"any"},{id:"error",type:"any"}],
      },
    });
    const imported = await post("/api/v1/flows/import", { flow: {
      name: "HTTP pagination smoke",
      canvas_nodes: [
        toNode("collect", nodeConfig),
        toNode("capture", {url: `${mockBase}/capture`, method: "POST", bodyPath: outputPort === "response" ? "body" : "error"}),
      ],
      canvas_edges: [{source:"collect",target:"capture",sourceHandle:outputPort,targetHandle:"input"}],
    } }, cookie);
    assert.ok(imported.ok, `Import returned ${imported.status}`);
    const { id } = await imported.json();
    const started = await post(`/api/v1/flows/${id}/start`, {}, cookie);
    assert.ok(started.ok, `Start returned ${started.status}`);
    for (let i = 0; i < 100 && captured.length < expectedCaptures; i++) await sleep(50);
    assert.equal(captured.length, expectedCaptures);
  };

  await run({ url: `${mockBase}/items?test=yes`, method: "GET", timeout: 4000,
    pagination: { pageParam: "page", sizeParam: "size", startPage: 1, pageSize: 2, maxPages: 3, itemsPath: "data.items" },
  }, "response", 1);
  assert.deepEqual(captured[0], [1, 2, 3]);
  assert.deepEqual(pathHits, [
    ["GET", "/items", "?test=yes&page=1&size=2"], ["GET", "/items", "?test=yes&page=2&size=2"],
    ["POST", "/capture", ""],
  ]);
  await run({url:`${mockBase}/blocked?private=hidden`, method:"GET", auth:{type:"bearer",token:"fixture-value"}}, "error", 2);
  assert.match(captured[1], /fixed origin|HTTPS/);
  assert.deepEqual(pathHits.at(-1), ["POST", "/capture", ""]);
  assert.equal(pathHits.length, 4, "Authenticated request must not reach the plaintext endpoint");
  console.log("HTTP pagination grouped two mock pages and refused plaintext authentication before sending.");
} finally {
  if (app.exitCode === null) app.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(dir, { recursive: true, force: true });
  await new Promise((resolve) => mock.close(resolve));
}
