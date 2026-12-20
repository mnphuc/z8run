import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { convertN8nExport } from "./convert-n8n.mjs";

const fixture = new URL("./fixtures/n8n-webhook.json", import.meta.url);
const editFieldsFixture = new URL("./fixtures/n8n-webhook-edit-fields.json", import.meta.url);
const directProjectionFixture = new URL("./fixtures/n8n-webhook-direct-projection.json", import.meta.url);
const directProjectionExample = () => JSON.parse(readFileSync(directProjectionFixture, "utf8"));
const nestedProjectionFixture = new URL("./fixtures/n8n-webhook-nested-projection.json", import.meta.url);
const nestedProjectionExample = () => JSON.parse(readFileSync(nestedProjectionFixture, "utf8"));
const multiProjectionFixture = new URL("./fixtures/n8n-webhook-multi-projection.json", import.meta.url);
const multiProjectionExample = () => JSON.parse(readFileSync(multiProjectionFixture, "utf8"));
const projectionFixture = new URL("./fixtures/n8n-webhook-projection.json", import.meta.url);
const lastNodeFixture = new URL("./fixtures/n8n-webhook-last-node.json", import.meta.url);
const lastProjectionFixture = new URL("./fixtures/n8n-webhook-last-projection.json", import.meta.url);
const lastProjectionExample = () => JSON.parse(readFileSync(lastProjectionFixture, "utf8"));
const lastNodeExample = () => JSON.parse(readFileSync(lastNodeFixture, "utf8"));
const example = () => JSON.parse(readFileSync(fixture, "utf8"));
const editFieldsExample = () => JSON.parse(readFileSync(editFieldsFixture, "utf8"));
const projectionExample = () => JSON.parse(readFileSync(projectionFixture, "utf8"));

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

test("converts fixed Edit Fields and preserves JSON types and response status", () => {
  for (const version of [3.3, 3.4, 3.5]) {
    const w = editFieldsExample();
    w.nodes[1].typeVersion = version;
    const { canvas_nodes: nodes, canvas_edges: edges } = convertN8nExport(w).flow;
    assert.deepEqual(nodes.map((node) => node.data.type), ["webhook-trigger", "function", "http-out"]);
    assert.equal(nodes[1].data.label, "Edit Fields");
    assert.deepEqual(nodes[1].data.config.outputValue, { service: "migration", count: 3, active: false });
    assert.equal(nodes[2].data.config.statusCode, 202);
    assert.deepEqual(edges.map(({ source, target }) => [source, target]),
      [[nodes[0].id, nodes[1].id], [nodes[1].id, nodes[2].id]]);
  }
});

const rawLiteralFixture = new URL("./fixtures/n8n-webhook-static-json.json", import.meta.url);
const rawLiteralExample = () => JSON.parse(readFileSync(rawLiteralFixture, "utf8"));

test("imports Edit Fields JSON literals through both supported response modes", () => {
  for (const lastNode of [false, true]) {
    const w = rawLiteralExample();
    if (lastNode) {
      w.nodes.pop();
      delete w.connections["Edit Fields"];
      w.nodes[0].parameters.httpMethod = "GET";
      w.nodes[0].parameters.responseMode = "lastNode";
    }
    const { canvas_nodes: [hook, body, response] } = convertN8nExport(w).flow;
    assert.equal(hook.data.config.method, lastNode ? "GET" : "POST");
    assert.equal(body.data.type, "function");
    assert.deepEqual(body.data.config.outputValue, {
      order: { lines: [{ sku: "A-1", quantity: 2 }], paid: false },
      tags: ["việt", 0], note: null, message: "",
    });
    assert.equal(response.data.config.statusCode, lastNode ? 200 : 202);
  }
});

test("rejects raw Edit Fields JSON shapes that are not safe literal objects", () => {
  const cases = [
    ['[{}]', /literal JSON object/],
    ['null', /literal JSON object/],
    ['{"order.id": 1}', /simple top-level/],
    ['{"a[0]": 1}', /simple top-level/],
    ['{"nested":{"__proto__":{"unexpected":true}}}', /reserved key/],
    ['{"total":1e999}', /finite numbers/],
    ['{"total":"={{ $json.body.total }}"}', /expression/],
    ['{"outer":{"{{ $json.body.key }}":1}}', /expression/],
    [String.raw`{"outer":{"\u007b\u007b $json.body.key }}":1}}`, /expression/],
    [String.raw`{"outer":"\ud800"}`, /valid Unicode/],
    ['{"nested":' + "[".repeat(32) + "0" + "]".repeat(32) + '}', /32 nesting levels/],
    ['{"nested":["vault:synthetic"]}', /vault reference/],
    ['{"x":"' + "1".repeat(16384) + '"}', /at most 16384/],
    ['{"invalid":}', /valid literal JSON/],
  ];
  for (const [jsonOutput, message] of cases) {
    const w = rawLiteralExample();
    w.nodes[1].parameters.jsonOutput = jsonOutput;
    assert.throws(() => convertN8nExport(w), message);
  }
});

test("rejects Edit Fields semantics that cannot be preserved", () => {
  const assignments = (w) => w.nodes[1].parameters.assignments.assignments;
  const cases = [
    [(w) => { assignments(w)[0].value = "={{ $json.body.secret }}"; }, /expression/],
    [(w) => { assignments(w)[0].value = "vault:not-a-real-secret"; }, /vault reference/],
    [(w) => { assignments(w)[1].value = "3"; }, /without coercion/],
    [(w) => { assignments(w)[2].value = null; }, /without coercion/],
    [(w) => { assignments(w)[0].value = ""; }, /without coercion/],
    [(w) => { assignments(w)[0].name = "service.name"; }, /field names/],
    [(w) => { assignments(w)[0].name = "__proto__"; }, /field names/],
    [(w) => { assignments(w)[0].name = assignments(w)[1].name; }, /field names/],
    [(w) => { w.nodes[1].parameters.includeOtherFields = true; }, /retained input/],
    [(w) => { w.nodes[1].parameters.mode = "raw"; }, /1–8 fixed body fields/],
    [(w) => { w.nodes[1].parameters.options.ignoreConversionErrors = true; }, /custom options/],
    [(w) => { w.nodes[1].typeVersion = 3.2; }, /versions 3.3/],
    [(w) => { w.nodes[2].parameters.respondWith = "allIncomingItems"; }, /First Incoming Item/],
    [(w) => { w.nodes[2].parameters.responseBody = "{}"; }, /First Incoming Item/],
    [(w) => { w.connections.Webhook.main[0][0].node = w.nodes[2].name; }, /single main connection/],
    [(w) => { delete w.connections["Edit Fields"]; }, /linear webhook flow/],
    [(w) => { w.connections[w.nodes[2].name] = { main: [[]] }; }, /linear webhook flow/],
  ];
  for (const [mutate, error] of cases) {
    const workflow = editFieldsExample();
    mutate(workflow);
    assert.throws(() => convertN8nExport(workflow), error);
  }
});

test("accepts Webhook 2.2 and 2.3 only in the unchanged fixed unauthenticated slices", () => {
  for (const version of [2.2, 2.3]) {
    for (const sample of [example, editFieldsExample]) {
      const w = sample();
      w.nodes[0].typeVersion = version;
      const current = convertN8nExport(w);
      w.nodes[0].typeVersion = 2.1;
      assert.deepEqual(current, convertN8nExport(w));
    }
  }

  const cases = [
    [(p) => { p.authentication = "n8nOAuth2"; }, /no auth/],
    [(p) => { p.authentication = "headerAuth"; }, /no auth/],
    [(p) => { p.options.oauthClient = "browser"; }, /no auth or extra options/],
    [(p) => { p.options.onlyRunIf = "={{ true }}"; }, /no auth or extra options/],
    [(p) => { p.responseMode = "streaming"; }, /Respond to Webhook mode/],
    [(p) => { p.multipleMethods = true; p.httpMethod = ["GET", "POST"]; }, /literal path/],
  ];
  for (const [mutate, error] of cases) {
    const workflow = editFieldsExample();
    mutate(workflow.nodes[0].parameters);
    assert.throws(() => convertN8nExport(workflow), error);
  }
});

test("translates a single fixed JSON projection to a Mapper without preserving expressions", () => {
  const result = convertN8nExport(projectionExample());
  const node = result.flow.canvas_nodes[1];
  assert.equal(node.data.type, "mapper");
  assert.deepEqual(node.data.config, {
    mappings: [{ from: "body.value", to: "result", default: null }], passThrough: false,
  });
  assert.ok(!JSON.stringify(result).includes("$json"));
});

test("projects multiple body fields to unique flat keys without carrying an expression", () => {
  const result = convertN8nExport(multiProjectionExample());
  assert.deepEqual(result.flow.canvas_nodes[1].data.config, {
    mappings: [
      { from: "body.id", to: "request-id", default: null },
      { from: "body.value", to: "result", default: null },
      { from: "body.enabled", to: "enabled", default: null },
    ],
    passThrough: false,
  });
  assert.ok(!JSON.stringify(result).includes("$json"));
});

test("rejects duplicates, extra syntax, and more than eight projection entries", () => {
  const item = (key) => '"' + key + '": $json.body?.value ?? null';
  const compile = (inside) => {
    const workflow = multiProjectionExample();
    workflow.nodes[1].parameters.jsonOutput = "={{ ({" + inside + "}) }}";
    return convertN8nExport(workflow);
  };
  const maximum = Array.from({ length: 8 }, (_, i) => item("field" + i));
  assert.equal(compile(maximum.join(",")).flow.canvas_nodes[1].data.config.mappings.length, 8);
  for (const invalid of [
    "", maximum.concat(item("extra")).join(","), [item("field"), item("field")].join(","),
    item("field") + ",", item("a") + ', "fromQuery": $json.query?.field ?? null',
    item("a") + ', ...$json.body', item("a") + ', "constructor": $json.body?.id ?? null',
  ]) assert.throws(() => compile(invalid), /1–8 fixed body fields/);
});

test("converts nested optional body paths with flat output and explicit null fallbacks", () => {
  const result = convertN8nExport(nestedProjectionExample());
  assert.deepEqual(result.flow.canvas_nodes[1].data.config, {
    mappings: [
      { from: "body.customer.profile.name", to: "customerName", default: null },
      { from: "body.customer.enabled", to: "enabled", default: null },
      { from: "body.reference", to: "reference", default: null },
    ],
    passThrough: false,
  });
  assert.ok(!JSON.stringify(result).includes("$json"));
});

test("rejects deeper, indexed, computed, and inherited body paths at any depth", () => {
  for (const path of [
    "?.customer?.profile?.address?.city", "?.customer?.items?.[0]", '?.customer?.["name"]',
    "?.customer?.[$json.key]", "?.customer?.constructor?.name", "?.customer?.__proto__",
    "?.customer?.name?.length", "?.customer?.toString", "?.customer?.name?.trim()",
    "?.customer?.profile.name",
  ]) {
    const workflow = nestedProjectionExample();
    workflow.nodes[1].parameters.jsonOutput = '={{ ({ "value": $json.body' + path + ' ?? null }) }}';
    assert.throws(() => convertN8nExport(workflow), /1–8 fixed body fields/);
  }
});

test("refuses dynamic behavior beyond the fixed body-key grammar", () => {
  const cases = [
    '={{ ({ "result": $json.body?.value || null }) }}',
    '={{ ({ "result": $json.body?.value ?? (1+1) }) }}',
    '={{ ({ "result": $json.body?.value.nested ?? null }) }}',
    '={{ ({ "result": $json.body?.value ?? null, "extra": 1 }) }}',
    '={{ ({ "result": $json.body?.constructor ?? null }) }}',
    '={{ ({ "result": $json.body?.length ?? null }) }}',
    '={{ ({ "__proto__": $json.body?.value ?? null }) }}',
    '={{ ({ "result": $json.query?.value ?? null }) }}',
    '={{ ({ "result": $json.body?.value ?? null }) }}suffix',
  ];
  for (const jsonOutput of cases) {
    const workflow = projectionExample();
    workflow.nodes[1].parameters.jsonOutput = jsonOutput;
    assert.throws(() => convertN8nExport(workflow), /1–8 fixed body fields/);
  }
  for (const mutate of [
    (w) => { w.nodes[1].parameters.includeOtherFields = true; },
    (w) => { w.nodes[1].parameters.options.dotNotation = false; },
    (w) => { w.nodes[1].typeVersion = 3.4; },
  ]) {
    const workflow = projectionExample();
    mutate(workflow);
    assert.throws(() => convertN8nExport(workflow), /1–8 fixed body fields/);
  }
  const workflow = projectionExample();
  workflow.nodes[0].parameters.httpMethod = "GET";
  assert.throws(() => convertN8nExport(workflow), /requires a POST webhook/);
});


test("converts Webhook 2.3 last-node JSON through a generated response node", () => {
  const w = lastNodeExample();
  for (const [options, status] of [
    [undefined, 200], [{}, 200],
    [{ responseCode: { values: { responseCode: 201 } } }, 201], [w.nodes[0].parameters.options, 202],
  ]) {
    const example = lastNodeExample();
    const p = example.nodes[0].parameters;
    p.options = options;
    if (status === 200) delete p.responseData; // n8n's First Entry JSON default
    example.nodes.reverse();
    const { canvas_nodes: nodes, canvas_edges: edges } = convertN8nExport(example).flow;
    assert.deepEqual(nodes.map((n) => n.data.type), ["webhook-trigger", "function", "http-out"]);
    assert.equal(nodes[0].data.config.path, "/migration-last-node");
    assert.deepEqual(nodes[1].data.config.outputValue, { service: "migration", count: 3, active: false });
    assert.equal(nodes[2].data.config.statusCode, status);
    assert.ok(nodes[2].position.x > nodes[1].position.x);
    assert.deepEqual(edges.map(({ source, target }) => [source, target]),
      [[nodes[0].id, nodes[1].id], [nodes[1].id, nodes[2].id]]);
  }
});

test("rejects last-node behavior that would change the source webhook's JSON or semantics", () => {
  const options = (w) => w.nodes[0].parameters.options;
  const selector = (w) => options(w).responseCode.values;
  const cases = [
    [(w) => { w.nodes[0].typeVersion = 2.2; }, /type\/version/],
    [(w) => { w.nodes[0].parameters.responseData = "allEntries"; }, /First Entry JSON/],
    [(w) => { w.nodes[0].parameters.responseData = "firstEntryBinary"; }, /First Entry JSON/],
    [(w) => { w.nodes[0].parameters.responseData = "noData"; }, /First Entry JSON/],
    [(w) => { w.nodes[0].parameters.responseData = null; }, /First Entry JSON/],
    [(w) => { w.nodes[0].parameters.authentication = "headerAuth"; }, /no auth/],
    [(w) => { w.nodes[0].parameters.multipleMethods = true; }, /single method/],
    [(w) => { options(w).responseHeaders = { entries: [{ name: "X-Test", value: "test" }] }; }, /no other options/],
    [(w) => { options(w).rawBody = true; }, /no other options/],
    [(w) => { options(w).noResponseBody = true; }, /no other options/],
    [(w) => { options(w).responseCode = 201; }, /literal response code/],
    [(w) => { selector(w).customCode = "={{ 201 }}"; }, /literal response code/],
    [(w) => { selector(w).customCode = 204; }, /permits a body/],
    [(w) => { selector(w).responseCode = 201; }, /literal response code/],
    [(w) => { w.nodes[1].parameters.includeOtherFields = true; }, /retained input/],
    [(w) => { w.nodes[1].parameters.assignments.assignments[0].value = "={{ $json.body.secret }}"; }, /expression/],
    [(w) => { w.nodes.push(editFieldsExample().nodes[2]); }, /type\/version/],
    [(w) => { w.connections.Webhook.main[0].push(w.connections.Webhook.main[0][0]); }, /single main connection/],
  ];
  for (const [mutate, error] of cases) {
    const workflow = lastNodeExample();
    mutate(workflow);
    assert.throws(() => convertN8nExport(workflow), error);
  }
});

test("maps last-node JSON body projection to a data-only response pipeline", () => {
  const source = lastProjectionExample();
  const { canvas_nodes: nodes, canvas_edges: edges } = convertN8nExport(source).flow;
  assert.deepEqual(nodes.map((node) => node.data.type), ["webhook-trigger", "mapper", "http-out"]);
  assert.equal(nodes[0].data.config.path, "/migration-last-json");
  assert.deepEqual(nodes[1].data.config, convertN8nExport(nestedProjectionExample()).flow.canvas_nodes[1].data.config);
  assert.equal(nodes[2].data.config.statusCode, 202);
  assert.deepEqual(edges.map(({ source, target }) => [source, target]),
    [[nodes[0].id, nodes[1].id], [nodes[1].id, nodes[2].id]]);
  assert.ok(!JSON.stringify(nodes).includes("$json"));

  delete source.nodes[0].parameters.options;
  delete source.nodes[0].parameters.responseData;
  assert.equal(convertN8nExport(source).flow.canvas_nodes[2].data.config.statusCode, 200);
});

test("last-node body projection does not loosen filter or response requirements", () => {
  for (const [mutate, error] of [
    [(w) => { w.nodes[0].parameters.httpMethod = "GET"; }, /requires a POST webhook/],
    [(w) => { w.nodes[0].parameters.responseData = "allEntries"; }, /First Entry JSON/],
    [(w) => { w.nodes[0].parameters.options.responseHeaders = {}; }, /no other options/],
    [(w) => { w.nodes[1].typeVersion = 3.4; }, /version 3.5/],
    [(w) => { w.nodes[1].parameters.includeOtherFields = true; }, /retained fields/],
    [(w) => { w.nodes[1].parameters.jsonOutput = '={{ ({ "value": $json.query?.value ?? null }) }}'; }, /fixed body fields/],
    [(w) => { w.nodes[1].parameters.jsonOutput = '={{ ({ "value": $json.body?.value ?? null, "literal": 7 }) }}'; }, /fixed body fields/],
  ]) {
    const source = lastProjectionExample();
    mutate(source);
    assert.throws(() => convertN8nExport(source), error);
  }
});

test("maps a direct JSON response without evaluating or preserving its source expression", () => {
  const flow = convertN8nExport(directProjectionExample()).flow;
  assert.deepEqual(flow.canvas_nodes.map((n) => n.data.type), ["webhook-trigger", "mapper", "http-out"]);
  assert.equal(flow.canvas_nodes[1].data.label, "Project response fields");
  assert.deepEqual(flow.canvas_nodes[1].data.config, convertN8nExport(nestedProjectionExample()).flow.canvas_nodes[1].data.config);
  assert.equal(flow.canvas_nodes[2].data.config.statusCode, 202);
  assert.ok(!JSON.stringify(flow).includes("$json"));
});

test("direct JSON response rejects expression evaluation, version changes, and side semantics", () => {
  for (const [mutate, message] of [
    [(w) => { w.nodes[0].typeVersion = 2.2; }, /requires Webhook 2.3/],
    [(w) => { w.nodes[0].parameters.httpMethod = "GET"; }, /requires Webhook 2.3/],
    [(w) => { w.nodes[1].typeVersion = 1.4; }, /Respond to Webhook 1.5/],
    [(w) => { w.nodes[1].parameters.options.responseKey = "payload"; }, /no extra options/],
    [(w) => { w.nodes[1].parameters.respondWith = "text"; }, /must use literal JSON/],
    [(w) => { w.nodes[1].parameters.responseBody = '={{ $json.body }}'; }, /Direct JSON response/],
    [(w) => { w.nodes[1].parameters.responseBody = '={{ ({ "name": $json.body?.profile?.[0] ?? null }) }}'; }, /Direct JSON response/],
    [(w) => { w.nodes[1].parameters.responseBody = '={{ ({ "name": $json.body?.profile.name ?? null }) }}'; }, /Direct JSON response/],
    [(w) => { w.nodes[1].parameters.responseBody = '={{ ({ "name": $json.body?.name ?? null, "fixed": 7 }) }}'; }, /Direct JSON response/],
    [(w) => { w.nodes[1].credentials = { foreign: { id: "test" } }; }, /no credentials/],
  ]) {
    const workflow = directProjectionExample();
    mutate(workflow);
    assert.throws(() => convertN8nExport(workflow), message);
  }
});

test("CLI emits exactly the import document for each supported slice", () => {
  const converter = fileURLToPath(new URL("./convert-n8n.mjs", import.meta.url));
  for (const [file, sample] of [[fixture, example], [editFieldsFixture, editFieldsExample], [rawLiteralFixture, rawLiteralExample], [projectionFixture, projectionExample], [multiProjectionFixture, multiProjectionExample], [nestedProjectionFixture, nestedProjectionExample], [directProjectionFixture, directProjectionExample], [lastNodeFixture, lastNodeExample], [lastProjectionFixture, lastProjectionExample]]) {
    const result = spawnSync(process.execPath, [converter, fileURLToPath(file)], { encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), convertN8nExport(sample()));
  }
});
