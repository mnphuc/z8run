import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { once } from "node:events";
import test from "node:test";
import { fetchBridge, runDockerQueueSmoke } from "./lib/distributed-manual-docker.mjs";
import { createMockSink } from "./lib/distributed-manual-sink.mjs";

test("HTTP bridge and in-memory ledger run over real TCP and do not log payloads", async () => {
  const sink = createMockSink().listen(0, "127.0.0.1");
  await once(sink, "listening");
  const base = "http://127.0.0.1:" + sink.address().port;
  const request = (path, method) => new Promise((resolve, reject) => {
    const child = execFile(process.execPath, ["--input-type=module", "-e", fetchBridge], (error, out) => {
      if (error) reject(error);
      else resolve(JSON.parse(out));
    });
    child.stdin.end(JSON.stringify({ url: base + path, method, ...(method === "POST" ? { body: { dontLog: true } } : {}) }));
  });
  try {
    assert.equal((await request("/survivor", "GET")).status, 404);
    assert.equal((await request("/unknown", "POST")).status, 404);
    assert.deepEqual(JSON.parse((await request("/hits", "GET")).payload), []);
    assert.equal((await request("/interrupted", "POST")).status, 200);
    assert.equal((await request("/survivor", "POST")).status, 200);
    assert.deepEqual(JSON.parse((await request("/hits", "GET")).payload), ["/interrupted", "/survivor"]);
  } finally {
    await new Promise((resolve) => sink.close(resolve));
  }
});

function fakeDaemon({ failCreateRole, duplicateAddress = false } = {}) {
  const live = new Map();
  const calls = [];
  const names = new Map();
  const docker = async (args, options = {}) => {
    calls.push({ args, options });
    if (args[0] === "create") {
      const name = args[args.indexOf("--name") + 1];
      const role = args[args.indexOf("--network-alias") + 1];
      if (role === failCreateRole) throw new Error("simulated create failure");
      assert.equal(live.has(name), false);
      live.set(name, false);
      names.set(role, name);
    } else if (args[0] === "start" || args[0] === "kill") {
      const name = args.at(-1);
      assert.ok(live.has(name));
      live.set(name, args[0] === "start");
    } else if (args[0] === "rm") {
      assert.ok(live.delete(args.at(-1)));
    } else if (args[0] === "inspect") {
      assert.equal(live.get(args.at(-1)), true);
      if (args[2].includes("IPAddress")) {
        const role = args.at(-1).split("-").at(-1);
        return { api: "172.22.0.2", worker1: "172.22.0.3", worker2: duplicateAddress ? "172.22.0.3" : "172.22.0.4" }[role];
      }
      return "true";
    } else if (args[0] === "exec" && args.includes("psql")) {
      assert.match(args.at(-1), /pg_stat_activity.*client_addr/s);
      return "172.22.0.2\n172.22.0.3\n172.22.0.4";
    } else if (args[0] === "exec" && args.includes("node")) {
      assert.equal(JSON.parse(options.input).url, "http://fixture:8080/hits");
      return '{"status":200,"cookies":[],"payload":"[]"}';
    }
    return "";
  };
  return { calls, live, names, docker };
}

test("Docker plan uses private DNS/TCP, independent role containers, preloaded images and owned cleanup", async () => {
  const daemon = fakeDaemon();
  await runDockerQueueSmoke({
    docker: daemon.docker, image: "z8run:test", announce: () => {},
    check: async (topology) => {
      const initialApi = await topology.startApi();
      const first = await topology.startWorker(1);
      await topology.startWorker(2);
      await topology.assertNetwork();
      await topology.kill(initialApi);
      await topology.startApi();
      await topology.kill(first);
      assert.deepEqual(await topology.readHits(), []);
    },
  });
  const calls = daemon.calls;
  const prefix = calls[3].args.at(-1);
  assert.ok(prefix.startsWith("z8-queue-test-"));
  assert.deepEqual(calls[3].args.slice(0, 3), ["network", "create", "--internal"]);
  assert.deepEqual(calls.at(-1).args, ["network", "rm", prefix]);
  const app = calls.filter(({ args }) => args[0] === "create" && args.includes("z8run:test"));
  assert.deepEqual(app.map(({ options }) => options.env.Z8_MANUAL_QUEUE), ["api", "worker", "worker", "api"]);
  assert.equal(new Set(app.map(({ options }) => options.env.Z8_DB_URL)).size, 1);
  assert.equal(new URL(app[0].options.env.Z8_DB_URL).hostname, "database");
  for (const { args, options } of calls.filter(({ args }) => args[0] === "create")) {
    assert.ok(args.includes("--pull=never"));
    assert.ok(!args.some((arg) => ["--publish", "--volume", "-p", "-v"].includes(arg)));
    for (const key of ["Z8_JWT_SECRET", "Z8_VAULT_SECRET", "Z8_DB_URL", "POSTGRES_PASSWORD"]) {
      const value = options.env[key];
      if (value) assert.ok(!args.includes(value));
    }
  }
  assert.equal(daemon.live.size, 0);
});

test("Docker plan cleans up on partial create failure and rejects identical client addresses", async () => {
  for (const setup of [{ failCreateRole: "worker2" }, { duplicateAddress: true }]) {
    const daemon = fakeDaemon(setup);
    await assert.rejects(runDockerQueueSmoke({
      docker: daemon.docker, image: "z8run:test", announce: () => {},
      check: async (topology) => {
        await topology.startApi();
        await topology.startWorker(1);
        await topology.startWorker(2);
        await topology.assertNetwork();
      },
    }), setup.failCreateRole ? /simulated create failure/ : /distinct network addresses/);
    assert.equal(daemon.live.size, 0);
    assert.deepEqual(daemon.calls.at(-1).args.slice(0, 2), ["network", "rm"]);
  }
});
