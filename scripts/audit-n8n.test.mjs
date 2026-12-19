import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { auditN8nExport } from "./audit-n8n.mjs";

test("lists candidates without implying compatibility or exposing credential/config values", () => {
  const [report] = auditN8nExport({
    nodes: [
      { type: "n8n-nodes-base.httpRequest", typeVersion: 4.2, credentials: { api: { id: "secret-id" } },
        parameters: { headers: [{ value: "={{ $json.token }}", literal: "secret-value" }] } },
      { type: "@n8n/n8n-nodes-langchain.agent", disabled: true },
    ],
    connections: { Agent: { ai_tool: [[]], main: [[]] } },
    settings: { errorWorkflow: "private-id" },
  });
  assert.equal(report.candidates, 1);
  assert.equal(report.unmapped, 1);
  assert.equal(report.nodes[0].candidate, "http-request");
  assert.equal(report.nodes[0].typeVersion, 4.2);
  assert.equal(report.nodes[1].disabled, true);
  assert.deepEqual(report.blockers, [
    "unmapped-node-types", "credentials-to-reconfigure", "expressions-to-review",
    "non-main-connections", "workflow-settings-to-review",
  ]);
  assert.doesNotMatch(JSON.stringify(report), /secret-id|secret-value|private-id|\$json/);
});

test("rejects malformed exports and supports arrays of workflows", () => {
  assert.throws(() => auditN8nExport({ flow: {} }), /expected nodes and connections/);
  assert.throws(() => auditN8nExport({ nodes: [{}], connections: {} }), /missing node type/);
  const flow = { nodes: [{ type: "n8n-nodes-base.webhook" }], connections: {} };
  assert.deepEqual(auditN8nExport([flow, flow]).map((r) => r.workflow), [1, 2]);
});

test("CLI returns JSON for an export and redacts malformed input from errors", () => {
  const dir = mkdtempSync(join(tmpdir(), "z8run-n8n-"));
  try {
    const path = join(dir, "workflow.json");
    const script = fileURLToPath(new URL("./audit-n8n.mjs", import.meta.url));
    writeFileSync(path, JSON.stringify({ nodes: [{ type: "n8n-nodes-base.scheduleTrigger" }], connections: {} }));
    const result = spawnSync(process.execPath, [script, path], { encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout)[0].nodes[0].candidate, "cron-trigger");
    writeFileSync(path, "private-garbage");
    const invalid = spawnSync(process.execPath, [script, path], { encoding: "utf8" });
    assert.equal(invalid.status, 2);
    assert.doesNotMatch(invalid.stderr, /private-garbage/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
