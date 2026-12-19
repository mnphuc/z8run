import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { convertN8nExport } from "./convert-n8n.mjs";

const fixture = new URL("./fixtures/n8n-webhook.json", import.meta.url);
const example = () => JSON.parse(readFileSync(fixture, "utf8"));

test("converts a static webhook into a connected z8run canvas", () => {
  const result = convertN8nExport(example());
  assert.equal(result.export_format, 1);
  const { canvas_nodes: nodes, canvas_edges: edges } = result.flow;
  assert.deepEqual(nodes.map((node) => node.data.type), ["webhook-trigger", "function", "http-out"]);
  assert.equal(nodes[0].data.config.path, "/migration-check");
  assert.equal(nodes[0].data.config.method, "POST");
  assert.deepEqual(nodes[1].data.config.outputValue, { ok: true });
  assert.equal(nodes[2].data.config.statusCode, 201);
  assert.deepEqual(edges.map(({ source, target }) => [source, target]),
    [[nodes[0].id, nodes[1].id], [nodes[1].id, nodes[2].id]]);
});

test("rejects expressions, vault references, changed auth, and unsupported connections", () => {
  const cases = [
    [(w) => { w.nodes[1].parameters.responseBody = '={"ok":true}'; }, /Invalid literal JSON/],
    [(w) => { w.nodes[1].parameters.responseBody = '{"nested":["vault:secret"]}'; }, /vault reference/],
    [(w) => { w.nodes[0].parameters.authentication = "headerAuth"; }, /no auth/],
    [(w) => { w.nodes[0].parameters.path = ":variable"; }, /literal path/],
    [(w) => { w.nodes[1].parameters.options.responseCode = 204; }, /permits a body/],
    [(w) => { w.connections.Webhook.main.push([]); }, /single main connection/],
    [(w) => { w.settings.errorWorkflow = "other"; }, /no custom workflow settings/],
    [(w) => { w.nodes[0].typeVersion = 7; }, /type\/version/],
  ];
  for (const [mutate, error] of cases) {
    const workflow = example();
    mutate(workflow);
    assert.throws(() => convertN8nExport(workflow), error);
  }
});

test("CLI emits exactly the import document", () => {
  const converter = fileURLToPath(new URL("./convert-n8n.mjs", import.meta.url));
  const result = spawnSync(process.execPath, [converter, fileURLToPath(fixture)], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), convertN8nExport(example()));
});
