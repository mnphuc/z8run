import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { fileURLToPath } from "node:url";
import { checkDistributedManualQueue, until } from "./distributed-manual-scenario.mjs";

const pgImage = "postgres:17-bookworm";
const nodeImage = "node:24-bookworm-slim";
const pgUser = "z8test";
const pgDb = "manual_workers_test";
const fixture = fileURLToPath(new URL("./distributed-manual-sink.mjs", import.meta.url));
const pgClientQuery = `SELECT DISTINCT host(client_addr) FROM pg_stat_activity
  WHERE datname = current_database() AND client_addr IS NOT NULL`;

export const fetchBridge = `
const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const { url, method, body, cookie } = JSON.parse(Buffer.concat(chunks));
const response = await fetch(url, {
  method,
  body: body === undefined ? undefined : JSON.stringify(body),
  headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
  redirect: "error",
  signal: AbortSignal.timeout(2000),
});
const payload = await response.text();
console.log(JSON.stringify({ status: response.status, cookies: response.headers.getSetCookie(), payload }));
`;

export async function runDockerQueueSmoke({ docker, image, announce = console.log, check = checkDistributedManualQueue }) {
  assert.match(image, /^[a-zA-Z0-9][a-zA-Z0-9._:/@-]*$/, "Specify a previously built local z8run image.");
  // Do not pull anything, implicitly or otherwise, from this test.
  for (const name of [image, pgImage, nodeImage]) {
    await docker(["image", "inspect", name]);
  }

  const prefix = "z8-queue-test-" + randomBytes(6).toString("hex");
  const password = randomBytes(24).toString("hex");
  const shared = {
    Z8_DATA_DIR: "/tmp/z8-test-data",
    Z8_DB_URL: `postgresql://${pgUser}:${password}@database:5432/${pgDb}?sslmode=disable`,
    Z8_JWT_SECRET: randomBytes(32).toString("base64"),
    Z8_VAULT_SECRET: randomBytes(32).toString("base64"),
    Z8_NO_BROWSER: "1", Z8_RATE_LIMIT_API: "0",
    Z8_EGRESS_POLICY: "strict", Z8_EGRESS_ALLOW: "fixture",
  };
  const containers = new Set();
  let ownsNetwork = false;
  const start = async (role, image, flags, env, command, beforeStart) => {
    const name = prefix + "-" + role;
    await docker([
      "create", "--pull=never", "--network", prefix, "--network-alias", role,
      "--name", name, "--label", "org.z8run.smoke=" + prefix,
      ...flags, ...Object.keys(env).flatMap((key) => ["--env", key]), image, ...command,
    ], { env });
    containers.add(name);
    if (beforeStart) await beforeStart(name);
    await docker(["start", name]);
    return name;
  };
  const app = (name, role) => start(name, image, [], { ...shared, Z8_MANUAL_QUEUE: role },
    ["serve", "--bind", "0.0.0.0", "--port", "7700"]);
  const remove = async (name) => {
    await docker(["rm", "-fv", name]);
    containers.delete(name);
  };
  const kill = async (name) => {
    await docker(["kill", "--signal", "SIGKILL", name]);
    await remove(name);
  };
  const assertAlive = async (name) => {
    assert.equal((await docker(["inspect", "--format", "{{.State.Running}}", name])).trim(), "true",
      name + " must still be running");
  };
  const use = async (name, url, method, body, cookie) => {
    const result = JSON.parse(await docker(["exec", "-i", name, "node", "--input-type=module", "-e", fetchBridge],
      { input: JSON.stringify({ url, method, body, cookie }) }));
    return { status: result.status, ok: result.status >= 200 && result.status < 300,
      headers: { getSetCookie: () => result.cookies }, json: async () => JSON.parse(result.payload) };
  };

  announce("Disposable Docker project: " + prefix);
  try {
    await docker(["network", "create", "--internal", "--label", "org.z8run.smoke=" + prefix, prefix]);
    ownsNetwork = true;
    const database = await start("database", pgImage, [], {
      POSTGRES_USER: pgUser, POSTGRES_PASSWORD: password, POSTGRES_DB: pgDb,
    }, []);
    await until("PostgreSQL TCP ready", async () => {
      await assertAlive(database);
      try {
        await docker(["exec", database, "pg_isready", "-h", "127.0.0.1", "-U", pgUser, "-d", pgDb]);
        return true;
      } catch { return false; }
    }, 45_000);
    const sinkUrl = "http://fixture:8080";
    const sink = await start("fixture", nodeImage, [], {}, ["node", "/tmp/sink.mjs"],
      (name) => docker(["cp", fixture, name + ":/tmp/sink.mjs"]));
    await until("mock sink ready", async () => {
      try { return (await use(sink, sinkUrl + "/hits", "GET")).ok; } catch { return false; }
    });
    await check({
      sinkUrl,
      startApi: () => app("api", "api"),
      startWorker: (number) => app("worker" + number, "worker"),
      kill,
      assertAlive,
      fetchApi: (path, method, body, cookie) => use(sink, "http://api:7700" + path, method, body, cookie),
      readHits: async () => (await use(sink, sinkUrl + "/hits", "GET")).json(),
      assertNetwork: async () => {
        const ips = await Promise.all(["api", "worker1", "worker2"].map(async (role) => {
          const name = prefix + "-" + role;
          await assertAlive(name);
          return (await docker(["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", name])).trim();
        }));
        assert.ok(ips.every(Boolean) && new Set(ips).size === 3, "Runtime roles require distinct network addresses.");
        await until("PostgreSQL sees all three remote clients", async () => {
          const clients = (await docker(["exec", database, "psql", "-XAt", "-U", pgUser, "-d", pgDb, "-c", pgClientQuery]))
            .trim().split(/\r?\n/);
          return ips.every((ip) => clients.includes(ip));
        });
      },
    });
  } finally {
    const results = await Promise.allSettled([...containers].map(remove));
    if (ownsNetwork) results.push(...await Promise.allSettled([docker(["network", "rm", prefix])]));
    if (results.some((result) => result.status === "rejected")) {
      throw new Error("Could not clean up every disposable Docker resource labelled org.z8run.smoke=" + prefix);
    }
  }
}
