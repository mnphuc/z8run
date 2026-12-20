import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, mkdir, rm } from "node:fs/promises";
import { createServer, createConnection } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { checkDistributedManualQueue } from "./lib/distributed-manual-scenario.mjs";
import { createMockSink } from "./lib/distributed-manual-sink.mjs";

assert.ok(process.argv[2], "Usage: node scripts/smoke-distributed-manual-queue.mjs /path/to/z8run");
const database = new URL(process.env.Z8_TEST_POSTGRES_URL ?? "");
assert.ok(
  ["postgres:", "postgresql:"].includes(database.protocol) &&
    ["127.0.0.1", "localhost", "[::1]"].includes(database.hostname) &&
    /^\/\w+_test$/.test(database.pathname) && !database.search && !database.hash,
  "Use a disposable, clear-TCP PostgreSQL database on loopback with a name ending in _test (no URL options).",
);

const binary = resolve(process.argv[2]);
const dir = await mkdtemp(join(tmpdir(), "z8run-multi-worker-"));
const children = [];
const listeners = [];
const sockets = new Set();
const routes = new Map();
let launchCount = 0;
const ephemeral = async (server) => {
  listeners.push(server);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
};
const close = (server) => new Promise((done) => server.close(done));
const track = (socket) => {
  sockets.add(socket);
  socket.once("close", () => sockets.delete(socket));
};
const env = {
  PATH: process.env.PATH, Z8_NO_BROWSER: "1", Z8_RATE_LIMIT_API: "0",
  Z8_JWT_SECRET: randomBytes(32).toString("base64"),
  Z8_VAULT_SECRET: randomBytes(32).toString("base64"),
  Z8_EGRESS_POLICY: "strict", Z8_EGRESS_ALLOW: "127.0.0.1",
};

// Local fallback: each role gets its own directory and its own TCP route
// to a single externally provisioned disposable loopback PostgreSQL DB.
const launch = async (role, key, apiPort) => {
  const route = { connections: 0 };
  const port = await ephemeral(createServer((src) => {
    const host = database.hostname.replace(/^\[|\]$/g, "");
    const dst = createConnection(Number(database.port || 5432), host);
    track(src);
    track(dst);
    dst.once("connect", () => ++route.connections);
    src.on("error", () => dst.destroy());
    dst.on("error", () => src.destroy());
    src.once("close", () => dst.destroy());
    dst.once("close", () => src.destroy());
    src.pipe(dst).pipe(src);
  }));
  routes.set(key, route);
  const url = new URL(database);
  url.hostname = "127.0.0.1";
  url.port = String(port);
  // The test proxy is purely TCP; SSL negotiation would add no local isolation.
  url.searchParams.set("sslmode", "disable");
  const data = join(dir, String(++launchCount));
  await mkdir(data);
  const child = spawn(binary, ["serve", "--bind", "127.0.0.1", "--port", String(apiPort)], {
    cwd: data,
    env: { ...env, Z8_DB_URL: url.toString(), Z8_DATA_DIR: data, Z8_MANUAL_QUEUE: role },
    stdio: "ignore",
  });
  child.done = once(child, "close");
  child.done.catch(() => {});
  children.push(child);
  return child;
};
const kill = async (child) => {
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
  await child.done;
};

try {
  const sink = createMockSink();
  const sinkUrl = "http://127.0.0.1:" + await ephemeral(sink);
  const probe = createServer();
  const port = await ephemeral(probe);
  await close(probe);
  const apiUrl = "http://127.0.0.1:" + port;
  await checkDistributedManualQueue({
    sinkUrl,
    startApi: () => launch("api", "api", port),
    startWorker: (number) => launch("worker", "worker" + number, port),
    kill,
    assertAlive: (child) => {
      assert.ok(child.pid);
      assert.equal(child.exitCode, null);
      assert.equal(child.signalCode, null);
    },
    fetchApi: (path, method, body, cookie) => fetch(apiUrl + path, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
      headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
      redirect: "error",
      signal: AbortSignal.timeout(2000),
    }),
    readHits: async () => (await fetch(sinkUrl + "/hits", { signal: AbortSignal.timeout(2000) })).json(),
    assertNetwork: () => {
      assert.equal(routes.size, 3);
      for (const [name, route] of routes) {
        assert.ok(route.connections > 0, name + " must connect to PostgreSQL via its own TCP listener");
      }
    },
  });
  console.log("Three separate local process TCP routes passed PostgreSQL leases, crashes, restarts and no replay.");
} finally {
  await Promise.allSettled(children.map(kill));
  for (const socket of sockets) socket.destroy();
  await Promise.all(listeners.map(close));
  await rm(dir, { recursive: true, force: true });
}
