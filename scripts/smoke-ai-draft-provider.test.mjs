import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isExactFixture, modelTimeoutSecs, syntheticGraph, vietnameseInstruction, vietnamesePreviewFailure } from "./smoke-ai-draft-provider.mjs";

const revision = "2026-12-20T03:00:00+00:00";
const preview = () => {
  const fixture = syntheticGraph();
  return {
    mode: "preview", requires_review: true, base_updated_at: revision, review_id: "a".repeat(64),
    proposal: { base_updated_at: revision, ...fixture },
    canvas_nodes: fixture.nodes.map((node, index) => ({
      id: node.id,
      data: {
        type: "json", label: node.label,
        config: [
          { action: "extract", path: "triggered" },
          { action: "stringify" },
          { action: "parse" },
        ][index],
      },
    })),
    canvas_edges: fixture.edges.map((edge) => ({ ...edge, sourceHandle: "output", targetHandle: "input" })),
  };
};

test("the probe only recognizes the exact, order-insensitive JSON-only graph", () => {
  const valid = preview();
  valid.proposal.nodes.reverse();
  valid.canvas_nodes.reverse();
  valid.canvas_edges.reverse();
  assert.ok(isExactFixture(valid, revision));
  assert.ok(!isExactFixture(valid, "other revision"));
  for (const modify of [
    (value) => { value.proposal.nodes[0].label += " extra text"; },
    (value) => { value.proposal.nodes[1].operation.kind = "http_request"; },
    (value) => { value.proposal.nodes.push(value.proposal.nodes[0]); },
    (value) => { value.proposal.edges[0].target = "decode"; },
    (value) => { value.canvas_nodes[0].data.type = "function"; },
    (value) => { value.canvas_nodes[0].data.config.token = "vault:synthetic-key"; },
    (value) => { value.canvas_nodes[1] = value.canvas_nodes[0]; },
    (value) => { value.canvas_edges[0].sourceHandle = "error"; },
    (value) => { value.canvas_edges.push(value.canvas_edges[1]); },
    (value) => { value.requires_review = false; },
  ]) {
    const candidate = preview();
    modify(candidate);
    assert.ok(!isExactFixture(candidate, revision));
  }
});

test("live verification refuses to start without an explicit flag and omits supplied settings in errors", () => {
  const script = fileURLToPath(new URL("smoke-ai-draft-provider.mjs", import.meta.url));
  const marker = "not-to-be-printed";
  const env = { PATH: process.env.PATH, Z8_DRAFT_MODEL_PROVIDER: marker,
    Z8_DRAFT_MODEL_API_KEY: marker, Z8_DRAFT_MODEL_NAME: marker };
  const omitted = spawnSync(process.execPath, [script, "/fake/z8run"], { env, encoding: "utf8" });
  assert.equal(omitted.status, 1);
  assert.match(omitted.stderr, /--live-provider/);
  const rejected = spawnSync(process.execPath, [script, "/fake/z8run", "--live-provider"],
    { env, encoding: "utf8" });
  assert.equal(rejected.status, 1);
  assert.match(rejected.stderr, /Set Z8_DRAFT_MODEL_PROVIDER/);
  assert.ok(!rejected.stderr.includes(marker));
  assert.equal(rejected.stdout, "");
});

test("Vietnamese probes send only business language and their own synthetic sample", () => {
  const fixture = JSON.parse(readFileSync(new URL("./fixtures/ai-orders-vi.json", import.meta.url), "utf8"));
  assert.equal(fixture.cases.length, 2);
  for (const [i, entry] of fixture.cases.entries()) {
    const prompt = vietnameseInstruction(fixture, i);
    const [instruction, sample] = prompt.split("\nDữ liệu mẫu: ");
    assert.equal(instruction, fixture.instruction);
    assert.match(instruction, /chữ thường.*paid/);
    assert.deepEqual(JSON.parse(sample), entry.rows);
    assert.ok(!prompt.includes("expectedIndices"));
    assert.ok(!prompt.includes("operation"));
    assert.ok(!prompt.includes("nodes"));
    assert.ok(!prompt.includes("edges"));
    assert.ok(Buffer.byteLength(prompt) < 2_000);
    assert.ok(!prompt.includes(fixture.cases[1 - i].rows[0].order));
  }
  assert.match(vietnamesePreviewFailure(502), /JSON mode and model compatibility/);
  assert.match(vietnamesePreviewFailure(400), /did not pass draft validation/);
});

test("Vietnamese preview cannot run any graph and still requires live opt-in", () => {
  const script = fileURLToPath(new URL("smoke-ai-draft-provider.mjs", import.meta.url));
  for (const [flags, error] of [
    [["--vietnamese-preview"], /--live-provider/],
    [["--live-provider", "--vietnamese-preview", "--run-exact-fixture"], /preview-only/],
  ]) {
    const result = spawnSync(process.execPath, [script, "/fake/z8run", ...flags], {
      env: { PATH: process.env.PATH }, encoding: "utf8",
    });
    assert.equal(result.status, 1);
    assert.match(result.stderr, error);
    assert.equal(result.stdout, "");
  }
});

test("Vietnamese CLI requests two local previews and never calls apply or start", () => {
  if (process.platform === "win32") return;
  const directory = mkdtempSync(join(tmpdir(), "z8-vietnamese-probe-cli-"));
  const binary = join(directory, "fake-z8run");
  const ledger = join(directory, "local-ledger");
  const fixture = JSON.parse(readFileSync(new URL("./fixtures/ai-orders-vi.json", import.meta.url), "utf8"));
  const prompts = fixture.cases.map((_, index) => vietnameseInstruction(fixture, index));
  try {
    writeFileSync(binary, `#!${process.execPath}
const http = require("node:http");
const fs = require("node:fs");
const assert = require("node:assert/strict");
const id = "a".repeat(36);
const path = "/api/v1/flows/" + id;
const ledger = ${JSON.stringify(ledger)};
const revision = ${JSON.stringify(revision)};
const prompts = ${JSON.stringify(prompts)};
const port = Number(process.argv.at(-1));
assert.equal(process.env.Z8_DRAFT_MODEL_TIMEOUT_SECS, "90");
assert.equal(process.env.Z8_DRAFT_MODEL_API_KEY, undefined);
assert.equal(process.env.Z8_DRAFT_MODEL_PROVIDER, undefined);
let generated = 0;
http.createServer(async (req, res) => {
  fs.appendFileSync(ledger, req.method + " " + req.url + String.fromCharCode(10));
  const json = body => res.writeHead(200, {"content-type":"application/json"}).end(JSON.stringify(body));
  if (req.url === "/auth/register") {
    res.setHeader("set-cookie", "z8_session=synthetic; Path=/");
    json({});
  } else if (req.url === "/api/v1/settings/ai" && req.method === "PUT") {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    assert.deepEqual(JSON.parse(Buffer.concat(chunks)),
      {provider:"openai", model:"synthetic", api_key:"synthetic-test-only"});
    json({configured:true,provider:"openai",model:"synthetic"});
  } else if (req.url === "/api/v1/flows" && req.method === "POST") json({id});
  else if (req.url === path && req.method === "GET") json({updated_at:revision,deployed:false});
  else if (req.url === path + "/executions" && req.method === "GET") json({executions:[]});
  else if (req.url === path + "/drafts/generate" && req.method === "POST") {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = JSON.parse(Buffer.concat(chunks));
    assert.deepEqual(body, {base_updated_at:revision,intent:"create",
      allow_model_request:true,instruction:prompts[generated++]});
    json({mode:"preview",requires_review:true,base_updated_at:revision,review_id:"b".repeat(64),
      unexpectedText:"do-not-print-provider-content"});
  } else res.writeHead(400).end();
}).listen(port, "127.0.0.1", () => console.log("Server ready: 127.0.0.1:" + port));
`, { mode: 0o700 });
    const script = fileURLToPath(new URL("smoke-ai-draft-provider.mjs", import.meta.url));
    const result = spawnSync(process.execPath, [script, binary, "--live-provider", "--vietnamese-preview"], {
      env: { PATH: process.env.PATH, Z8_DRAFT_MODEL_PROVIDER: "openai",
        Z8_DRAFT_MODEL_NAME: "synthetic", Z8_DRAFT_MODEL_API_KEY: "synthetic-test-only",
        Z8_DRAFT_MODEL_TIMEOUT_SECS: "90" },
      encoding: "utf8", timeout: 15_000,
    });
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /Vietnamese case 1:.*task outcome not evaluated/);
    assert.match(result.stdout, /Vietnamese case 2:.*task outcome not evaluated/);
    assert.doesNotMatch(result.stdout, /do-not-print-provider-content/);
    const calls = readFileSync(ledger, "utf8").trim().split("\n");
    assert.equal(calls.filter((call) => call.endsWith("/drafts/generate")).length, 2);
    assert.ok(!calls.some((call) => /\/(drafts\/apply|start)$/.test(call)));
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});


test("probe validates the bounded operator timeout and forwards it only when provided", () => {
  assert.equal(modelTimeoutSecs(undefined), 20);
  for (const secs of [5, 20, 90]) assert.equal(modelTimeoutSecs(String(secs)), secs);
  for (const bad of ["", "4", "91", "00", " 20", "20 ", "5e1", "999"]) {
    assert.throws(() => modelTimeoutSecs(bad), /integer from 5 to 90/);
  }
});
