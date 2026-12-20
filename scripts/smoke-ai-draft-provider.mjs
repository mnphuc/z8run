import { randomBytes } from "node:crypto";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { setTimeout as sleep } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";

const allowedFlags = new Set(["--live-provider", "--run-exact-fixture", "--vietnamese-preview"]);
const runTimeoutMs = 8_000;

class CheckFailure extends Error {}
const check = (condition, message) => {
  if (!condition) throw new CheckFailure(message);
};

export function syntheticGraph() {
  return {
    nodes: [
      { id: "read", label: "Read triggered", operation: { kind: "extract", path: "triggered" } },
      { id: "encode", label: "Encode JSON", operation: { kind: "stringify_json" } },
      { id: "decode", label: "Decode JSON", operation: { kind: "parse_json" } },
    ],
    edges: [
      { source: "read", target: "encode" },
      { source: "encode", target: "decode" },
    ],
  };
}

const configs = new Map([
  ["read", { action: "extract", path: "triggered" }],
  ["encode", { action: "stringify" }],
  ["decode", { action: "parse" }],
]);
const rank = (node) => String(node?.id ?? node?.source);

export function isExactFixture(preview, revision) {
  if (preview?.mode !== "preview" || preview.requires_review !== true
      || preview.base_updated_at !== revision || !/^[a-f0-9]{64}$/.test(preview.review_id ?? "")
      || !Array.isArray(preview.proposal?.nodes) || !Array.isArray(preview.proposal?.edges)
      || !isDeepStrictEqual(Object.keys(preview.proposal).sort(), ["base_updated_at", "edges", "nodes"])
      || preview.proposal.base_updated_at !== revision
      || !Array.isArray(preview.canvas_nodes) || preview.canvas_nodes.length !== configs.size
      || !Array.isArray(preview.canvas_edges)) {
    return false;
  }

  const expected = syntheticGraph();
  const sort = (list) => [...list].sort((a, b) => rank(a).localeCompare(rank(b)));
  if (!isDeepStrictEqual(sort(preview.proposal.nodes), sort(expected.nodes))
      || !isDeepStrictEqual(sort(preview.proposal.edges), sort(expected.edges))) {
    return false;
  }
  const seen = new Set();
  for (const node of preview.canvas_nodes) {
    if (!configs.has(node?.id) || seen.has(node.id) || node.data?.type !== "json"
        || !isDeepStrictEqual(configs.get(node.id), node.data.config)
        || node.data.label !== expected.nodes.find((entry) => entry.id === node.id)?.label) {
      return false;
    }
    seen.add(node.id);
  }

  return isDeepStrictEqual(
    sort(preview.canvas_edges.map((edge) => ({
      source: edge?.source, target: edge?.target,
      sourceHandle: edge?.sourceHandle, targetHandle: edge?.targetHandle,
    }))),
    sort(expected.edges.map((edge) => ({ ...edge, sourceHandle: "output", targetHandle: "input" }))),
  );
}

// Do not send the local grader, expected rows, or a pre-written workflow.
export function vietnameseInstruction(fixture, index) {
  return `${fixture.instruction}\nDữ liệu mẫu: ${JSON.stringify(fixture.cases[index].rows)}`;
}

export function vietnamesePreviewFailure(status) {
  if (status === 502) {
    return "Provider did not return usable content (HTTP 502). Check endpoint, authorization, JSON mode and max_tokens compatibility before judging task quality.";
  }
  if (status === 400) {
    return "Provider proposal did not pass draft validation (HTTP 400). No task outcome was evaluated.";
  }
  return `Vietnamese preview could not be verified (HTTP ${status}). No task outcome was evaluated.`;
}

export function modelTimeoutSecs(value) {
  if (value === undefined) return 20;
  check(/^[1-9][0-9]?$/.test(value) && Number(value) >= 5 && Number(value) <= 90,
    "Z8_DRAFT_MODEL_TIMEOUT_SECS must be an integer from 5 to 90.");
  return Number(value);
}

function modelEnvironment() {
  let endpoint;
  try {
    endpoint = new URL(process.env.Z8_DRAFT_MODEL_URL ?? "");
  } catch {
    throw new CheckFailure("Set a valid HTTPS Z8_DRAFT_MODEL_URL.");
  }
  check(endpoint.protocol === "https:" && !endpoint.username && !endpoint.password && !endpoint.search && !endpoint.hash,
    "Use a fixed HTTPS model URL without credentials, query, or fragment.");
  check(process.env.Z8_DRAFT_MODEL_NAME && process.env.Z8_DRAFT_MODEL_API_KEY,
    "Set Z8_DRAFT_MODEL_NAME and Z8_DRAFT_MODEL_API_KEY before using --live-provider.");
  return {
    Z8_DRAFT_MODEL_ENABLE: "1",
    Z8_DRAFT_MODEL_URL: endpoint.href,
    Z8_DRAFT_MODEL_NAME: process.env.Z8_DRAFT_MODEL_NAME,
    Z8_DRAFT_MODEL_API_KEY: process.env.Z8_DRAFT_MODEL_API_KEY,
    Z8_EGRESS_POLICY: "strict",
    ...(process.env.Z8_EGRESS_ALLOW ? { Z8_EGRESS_ALLOW: process.env.Z8_EGRESS_ALLOW } : {}),
  };
}

async function freePort() {
  const probe = net.createServer();
  await new Promise((resolve, reject) => {
    probe.once("error", reject).listen(0, "127.0.0.1", resolve);
  });
  const { port } = probe.address();
  await new Promise((resolve, reject) => probe.close((error) => error ? reject(error) : resolve()));
  return port;
}

function watchEngine(port, session, flow) {
  const events = [];
  let ready;
  const socket = new WebSocket(`ws://127.0.0.1:${port}/ws/engine`, ["z8.jwt", session]);
  const opened = new Promise((resolve) => {
    ready = resolve;
    socket.addEventListener("open", () => resolve(true), { once: true });
    socket.addEventListener("error", () => resolve(false), { once: true });
  });
  socket.addEventListener("message", (message) => {
    if (typeof message.data !== "string" || events.length >= 128) return;
    try {
      const event = JSON.parse(message.data);
      if (event.flow_id === flow) events.push(event);
    } catch {
      // Unrelated or malformed server event. The exact fixture check still must pass.
    }
  });
  return { socket, events, opened, finish: () => ready?.(false) };
}

async function run(args) {
  const [binary, ...flags] = args;
  check(binary && flags.includes("--live-provider") && new Set(flags).size === flags.length
    && flags.every((flag) => allowedFlags.has(flag)),
    "Usage: node scripts/smoke-ai-draft-provider.mjs /path/to/z8run --live-provider [--run-exact-fixture | --vietnamese-preview]");
  const vietnamesePreview = flags.includes("--vietnamese-preview");
  check(!vietnamesePreview || !flags.includes("--run-exact-fixture"),
    "The Vietnamese probe is preview-only and cannot be combined with --run-exact-fixture.");
  const vnFixture = vietnamesePreview
    ? JSON.parse(await readFile(new URL("./fixtures/ai-orders-vi.json", import.meta.url), "utf8"))
    : null;
  check(typeof WebSocket === "function", "Use Node.js 22 or newer.");
  const model = modelEnvironment();
  const timeoutSecs = modelTimeoutSecs(process.env.Z8_DRAFT_MODEL_TIMEOUT_SECS);
  if (process.env.Z8_DRAFT_MODEL_TIMEOUT_SECS !== undefined) {
    model.Z8_DRAFT_MODEL_TIMEOUT_SECS = String(timeoutSecs);
  }
  // Let z8run apply its own deadline and report the response first.
  const generationTimeoutMs = (timeoutSecs + 7) * 1000;
  const port = await freePort();
  const directory = await mkdtemp(join(tmpdir(), "z8run-ai-fixture-"));
  const origin = `http://127.0.0.1:${port}`;
  let isListening = false;
  let ended = false;
  let logBuffer = "";
  let engine;
  let cookie;
  const app = spawn(resolve(binary), ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
    cwd: directory,
    env: { PATH: process.env.PATH, Z8_DATA_DIR: directory, Z8_NO_BROWSER: "1",
      Z8_LOG_LEVEL: "info", ...model },
    stdio: ["ignore", "pipe", "ignore"],
  });
  const closed = new Promise((resolve) => {
    app.once("error", () => { ended = true; });
    app.once("close", () => { ended = true; resolve(); });
  });
  // Do not echo any child logging, provider bodies, URLs, or authentication.
  app.stdout.on("data", (chunk) => {
    logBuffer = (logBuffer + chunk).slice(-2048);
    if (logBuffer.split("\n").some((line) => line.includes("Server ready") && line.includes(`127.0.0.1:${port}`))) {
      isListening = true;
    }
  });
  const request = (path, body, timeout = 5000) => fetch(origin + path, {
    method: body === undefined ? "GET" : "POST",
    headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    redirect: "error",
    signal: AbortSignal.timeout(timeout),
  });
  try {
    for (let attempt = 0; attempt < 150 && !isListening && !ended; attempt++) await sleep(100);
    check(isListening && !ended, "The isolated z8run binary did not start on its loopback port.");
    const registered = await request("/auth/register", {
      username: "ai_fixture", email: "ai-fixture@example.test",
      password: randomBytes(18).toString("base64url"),
    });
    check(registered.ok, "Could not create the disposable local fixture session.");
    cookie = registered.headers.getSetCookie().find((entry) => entry.startsWith("z8_session="))?.split(";")[0];
    check(cookie, "Fixture session cookie was not issued.");

    const created = await request("/api/v1/flows", { name: "Synthetic JSON draft verification" });
    check(created.ok, "Could not create the synthetic workflow.");
    const { id } = await created.json();
    check(typeof id === "string" && /^[a-f0-9-]{36}$/i.test(id), "Unexpected local workflow ID.");
    const path = `/api/v1/flows/${id}`;
    const original = await (await request(path)).json();
    check(typeof original.updated_at === "string", "Saved workflow revision was not returned.");
    const history = async () => (await (await request(`${path}/executions`)).json()).executions;
    if (vietnamesePreview) {
      for (const index of vnFixture.cases.keys()) {
        const res = await request(`${path}/drafts/generate`, {
          base_updated_at: original.updated_at, intent: "create",
          instruction: vietnameseInstruction(vnFixture, index), allow_model_request: true,
        }, generationTimeoutMs);
        check(res.ok, vietnamesePreviewFailure(res.status));
        const preview = await res.json();
        check(preview.mode === "preview" && preview.requires_review === true
            && preview.base_updated_at === original.updated_at && /^[a-f0-9]{64}$/.test(preview.review_id ?? ""),
          "Expected a validated, review-required Vietnamese preview for the original revision.");
        const unchanged = await (await request(path)).json();
        check(unchanged.updated_at === original.updated_at && unchanged.deployed === false
            && (await history())?.length === 0,
          "Vietnamese preview unexpectedly changed, published or ran the workflow.");
        console.log(`Vietnamese case ${index + 1}: review-required preview accepted; task outcome not evaluated.`);
      }
      console.log("Preview only: no draft applied, published or started.");
      return;
    }
    const instruction = `Return these exact nodes and edges, preserving IDs, labels, operation names, actions and path: ${JSON.stringify(syntheticGraph())}`;
    const res = await request(`${path}/drafts/generate`, {
      base_updated_at: original.updated_at, intent: "create", instruction, allow_model_request: true,
    }, generationTimeoutMs);
    check(res.ok, `The configured provider did not produce an accepted preview (HTTP ${res.status}).`);
    const preview = await res.json();
    check(preview.mode === "preview" && preview.requires_review === true
        && preview.base_updated_at === original.updated_at && /^[a-f0-9]{64}$/.test(preview.review_id ?? ""),
      "Expected a validated, review-required preview for the original revision.");
    const unchanged = await (await request(path)).json();
    check(unchanged.updated_at === original.updated_at && (await history())?.length === 0,
      "Preview unexpectedly changed or ran the workflow.");
    const exact = isExactFixture(preview, original.updated_at);
    console.log(`Review-required model preview accepted; exact synthetic graph: ${exact ? "matched" : "not matched"}.`);
    if (!flags.includes("--run-exact-fixture")) {
      console.log("Preview only: no draft applied or workflow started.");
      return;
    }
    check(exact, "No save or run performed: the preview did not match the exact JSON-only synthetic fixture.");

    const applied = await request(`${path}/drafts/apply`, {
      confirmed: true, review_id: preview.review_id, proposal: preview.proposal,
    });
    check(applied.ok, `Synthetic fixture could not be saved (HTTP ${applied.status}).`);
    check((await history())?.length === 0, "Saving the exact fixture unexpectedly started a workflow.");
    engine = watchEngine(port, cookie.slice("z8_session=".length), id);
    check(await Promise.race([engine.opened, sleep(3000, false)]), "Could not observe the isolated engine event stream.");
    const started = await request(`${path}/start`, {});
    check(started.ok, `Could not manually start the exact fixture (HTTP ${started.status}).`);
    const { node_map, trace_id: trace } = await started.json();
    check(node_map?.decode && trace, "Expected the explicit fixture run and final node mapping.");
    const deadline = Date.now() + runTimeoutMs;
    while (Date.now() < deadline && !engine.events.some((event) =>
      event.type === "flow_completed" && event.trace_id === trace)) {
      check(!engine.events.some((event) => event.type === "flow_error" && event.trace_id === trace),
        "The exact fixture failed during manual execution.");
      await sleep(40);
    }
    check(engine.events.some((event) => event.type === "flow_completed" && event.trace_id === trace)
        && engine.events.some((event) => event.type === "node_completed" && event.node_id === node_map.decode && event.output === true),
      "The exact fixture did not complete with the expected boolean engine output.");
    console.log("Exact JSON-only fixture saved, manually started, and returned the expected boolean output.");
  } finally {
    engine?.finish();
    engine?.socket.close();
    if (!ended) app.kill("SIGKILL");
    await closed;
    await rm(directory, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  run(process.argv.slice(2)).catch((error) => {
    console.error(error instanceof CheckFailure ? error.message : "The isolated probe failed without a verified result.");
    process.exitCode = 1;
  });
}
