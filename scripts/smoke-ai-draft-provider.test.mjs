import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isExactFixture, syntheticGraph } from "./smoke-ai-draft-provider.mjs";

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
  const env = { PATH: process.env.PATH, Z8_DRAFT_MODEL_URL: `https://${marker}@fixture.invalid`,
    Z8_DRAFT_MODEL_API_KEY: marker, Z8_DRAFT_MODEL_NAME: marker };
  const omitted = spawnSync(process.execPath, [script, "/fake/z8run"], { env, encoding: "utf8" });
  assert.equal(omitted.status, 1);
  assert.match(omitted.stderr, /--live-provider/);
  const rejected = spawnSync(process.execPath, [script, "/fake/z8run", "--live-provider"],
    { env, encoding: "utf8" });
  assert.equal(rejected.status, 1);
  assert.match(rejected.stderr, /without credentials/);
  assert.ok(!rejected.stderr.includes(marker));
  assert.equal(rejected.stdout, "");
});
