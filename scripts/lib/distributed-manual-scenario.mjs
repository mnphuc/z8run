import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";

export const until = async (label, check, timeoutMs = 10_000) => {
  const end = Date.now() + timeoutMs;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(100);
  }
  throw new Error(`Timed out: ${label}`);
};

// Shared acceptance criteria for process-only and isolated container runs.
export async function checkDistributedManualQueue(topology) {
  const { sinkUrl } = topology;
  let cookie;
  const fetchLocal = (path, method = "GET", body) => topology.fetchApi(path, method, body, cookie);
  const startApi = async () => {
    const api = await topology.startApi();
    await until("API ready", async () => {
      await topology.assertAlive(api);
      try { return (await fetchLocal("/api/v1/health")).ok; } catch { return false; }
    }, 20_000);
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

  const first = await topology.startWorker(1);
  await until("first worker wrote side effect", async () => (await topology.readHits()).includes("/interrupted"));
  await until("first worker persisted history", async () => await executionStatus(crashFlow, crashJob) === "running");

  // API restart must leave the worker lease and running history untouched.
  await topology.kill(api);
  api = await startApi();
  assert.equal(await queueState(crashJob), "leased");
  assert.equal(await executionStatus(crashFlow, crashJob), "running");

  const second = await topology.startWorker(2);
  const okJob = await enqueue(okFlow);
  await until("second worker ran independent job", async () => await queueState(okJob) === "completed");
  await until("survivor history completed", async () => await executionStatus(okFlow, okJob) === "completed");
  assert.equal(await queueState(crashJob), "leased", "survivor worked while first job was active");
  await topology.assertNetwork();

  await topology.kill(first);
  await until("crashed job lease expired", async () => await queueState(crashJob) === "interrupted", 42_000);
  assert.equal(await executionStatus(crashFlow, crashJob), "stopped");
  await sleep(650);
  assert.deepEqual(await topology.readHits(), ["/interrupted", "/survivor"], "interrupted side effect is not replayed");

  const survived = await enqueue(okFlow);
  await until("surviving worker still consumes jobs", async () => await queueState(survived) === "completed");
  assert.deepEqual(await topology.readHits(), ["/interrupted", "/survivor", "/survivor"]);

  await topology.kill(api);
  await topology.kill(second);
  await startApi();
  await topology.startWorker(1);
  await topology.startWorker(2);
  assert.equal(await queueState(crashJob), "interrupted");
  assert.equal(await executionStatus(crashFlow, crashJob), "stopped");

  const another = await enqueue(okFlow);
  await until("workers still consume jobs after all role processes restart", async () => await queueState(another) === "completed");
  await topology.assertNetwork();
  assert.equal(await queueState(crashJob), "interrupted");
  assert.deepEqual(await topology.readHits(), ["/interrupted", "/survivor", "/survivor", "/survivor"]);
}
