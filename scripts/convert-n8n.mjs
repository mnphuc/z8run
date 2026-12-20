import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const isObject = (x) => x !== null && typeof x === "object" && !Array.isArray(x);
const only = (object, keys) => isObject(object) && Object.keys(object).every((key) => keys.includes(key));
const empty = (object) => object === undefined || only(object, []);
const fail = (message) => { throw new Error(message); };

const type = (name) => `n8n-nodes-base.${name}`;
const port = (id, name, type) => ({ id, name, type });
const input = port("input", "Input", "any");
const output = port("output", "Output", "any");

function makeNode(id, label, type, category, icon, position, inputs, outputs, config) {
  return { id, type: "z8node", position, data: {
    label, type, category, icon, config, status: "idle", inputs, outputs,
  } };
}

function makeEdge(source, target) {
  return { id: `${source}-${target}`, source, target, sourceHandle: "output", targetHandle: "input" };
}

function validateStatic(value, field = "Response") {
  const pending = [value];
  while (pending.length) {
    const item = pending.pop();
    if (typeof item === "string" && (item.startsWith("vault:") || item.startsWith("=") || item.includes("{{"))) {
      fail(`${field} contains an expression or vault reference.`);
    }
    if (Array.isArray(item) || isObject(item)) {
      for (const child of Object.values(item)) pending.push(child);
    }
  }
}

const position = (node, fallback) => {
  if (Array.isArray(node.position) && node.position.length === 2 && node.position.every(Number.isFinite)) {
    return { x: node.position[0], y: node.position[1] };
  }
  return fallback;
};

// A grammar, not an expression evaluator. Accept one own JSON body key,
// projected to one flat output key, with explicit null fallback.
// Exclude inherited JavaScript names: z8run's Mapper only reads JSON data.
const inheritedKeys = new Set([Object, Array, String, Number, Boolean]
  .flatMap((type) => Object.getOwnPropertyNames(type.prototype)));
const fixedProjection = /^=\{\{\s*\(\s*\{\s*"([a-zA-Z_][a-zA-Z0-9_-]{0,63})"\s*:\s*\$json\.body\?\.([a-zA-Z_][a-zA-Z0-9_]{0,63})\s*\?\?\s*null\s*\}\s*\)\s*\}\}$/;
const jsReservedKeys = ["__proto__", "constructor", "prototype"];

function convertFieldProjection(node) {
  const p = node.parameters;
  const parsed = typeof p.jsonOutput === "string" && p.jsonOutput.length <= 512
    ? fixedProjection.exec(p.jsonOutput) : null;
  if (node.typeVersion !== 3.5 || !only(p, ["mode", "jsonOutput", "includeOtherFields", "options"])
      || !(p.includeOtherFields === undefined || p.includeOtherFields === false)
      || !empty(p.options) || !parsed || parsed[0].length !== p.jsonOutput.length
      || jsReservedKeys.includes(parsed[1]) || jsReservedKeys.includes(parsed[2]) || inheritedKeys.has(parsed[2])) {
    fail("Edit Fields JSON mode supports only one fixed body field with a null fallback and no extra options.");
  }
  return { mappings: [{ from: "body." + parsed[2], to: parsed[1], default: null }], passThrough: false };
}

function convertEditFields(node) {
  const p = node.parameters;
  if (![3.3, 3.4, 3.5].includes(node.typeVersion)
      || !only(p, ["mode", "assignments", "includeOtherFields", "options"])
      || (p.mode ?? "manual") !== "manual"
      || (p.includeOtherFields ?? false) !== false || !empty(p.options)
      || !only(p.assignments, ["assignments"]) || !Array.isArray(p.assignments.assignments)
      || p.assignments.assignments.length === 0 || p.assignments.assignments.length > 32) {
    fail("Edit Fields must use versions 3.3–3.5, manual assignments, no retained input, and no custom options.");
  }

  const names = new Set();
  const body = {};
  for (const entry of p.assignments.assignments) {
    if (!only(entry, ["id", "name", "type", "value"])
        || typeof entry.name !== "string" || !/^[a-zA-Z_][a-zA-Z0-9_-]{0,63}$/.test(entry.name)
        || jsReservedKeys.includes(entry.name) || names.has(entry.name)) {
      fail("Edit Fields needs unique, simple top-level field names.");
    }
    if (!["string", "number", "boolean"].includes(entry.type) || typeof entry.value !== entry.type
        || (entry.type === "number" && !Number.isFinite(entry.value))
        || (entry.type === "string" && !entry.value.trim())) {
      fail("Edit Fields supports only fixed, typed text, number, and boolean values without coercion.");
    }
    validateStatic(entry.value, "Edit Fields");
    names.add(entry.name);
    body[entry.name] = entry.value;
  }
  return body;
}

function validateLine(connections, chain) {
  const sources = chain.slice(0, -1);
  if (!only(connections, sources.map((node) => node.name))
      || !sources.every((node) => Object.hasOwn(connections, node.name))) {
    fail("Expected exactly the connections of a linear webhook flow.");
  }
  for (const [i, node] of sources.entries()) {
    const source = connections[node.name];
    const main = source?.main;
    const edge = main?.[0]?.[0];
    if (!only(source, ["main"]) || !Array.isArray(main) || main.length !== 1
        || !Array.isArray(main[0]) || main[0].length !== 1 || !only(edge, ["node", "type", "index"])
        || edge.node !== chain[i + 1].name || edge.type !== "main" || edge.index !== 0) {
      fail("Expected a single main connection to each next node at input 0.");
    }
  }
}

// Narrow linear slices: literal JSON, fixed Edit Fields, or a single body
// field projection. No partial imports or arbitrary expression evaluation.
export function convertN8nExport(workflow) {
  if (!isObject(workflow) || typeof workflow.name !== "string" || !workflow.name.trim()
      || !Array.isArray(workflow.nodes) || ![2, 3].includes(workflow.nodes.length)
      || !isObject(workflow.connections)
      || !only(workflow.settings ?? {}, ["executionOrder"])
      || (workflow.settings?.executionOrder !== undefined && workflow.settings.executionOrder !== "v1")) {
    fail("Expected a two- or three-node workflow and no custom workflow settings.");
  }
  if (!workflow.nodes.every((n) => isObject(n) && typeof n.name === "string" && n.name.trim()
      && isObject(n.parameters) && empty(n.credentials) && !n.disabled && !n.retryOnFail
      && !n.executeOnce && !n.continueOnFail && !n.alwaysOutputData
      && (n.onError === undefined || n.onError === "stopWorkflow"))) {
    fail("Nodes must be enabled and use no credentials or custom execution settings.");
  }
  const hook = workflow.nodes.find((n) => n.type === type("webhook"));
  const reply = workflow.nodes.find((n) => n.type === type("respondToWebhook"));
  const set = workflow.nodes.find((n) => n.type === type("set"));
  if (!hook || !reply || Boolean(set) !== (workflow.nodes.length === 3)
      || new Set(workflow.nodes.map((node) => node.name)).size !== workflow.nodes.length
      // Versions 2.2/2.3 changed authenticated behavior, excluded below.
      || ![2, 2.1, 2.2, 2.3].includes(hook.typeVersion)
      || ![1, 1.1, 1.2, 1.3, 1.4, 1.5].includes(reply.typeVersion)) {
    fail("Unsupported webhook or response node type/version.");
  }
  const wp = hook.parameters;
  if (!only(wp, ["path", "httpMethod", "responseMode", "authentication", "options"])
      || !empty(wp.options) || (wp.authentication ?? "none") !== "none"
      || typeof wp.path !== "string" || !/^[a-zA-Z0-9_-]+(?:\/[a-zA-Z0-9_-]+)*$/.test(wp.path)
      || !["GET", "POST", "PUT", "PATCH", "DELETE"].includes(wp.httpMethod ?? "GET")
      || wp.responseMode !== "responseNode") {
    fail("Webhook must use a literal path, no auth or extra options, and Respond to Webhook mode.");
  }
  const rp = reply.parameters;
  const statusCode = rp.options?.responseCode ?? 200;
  if (!only(rp.options ?? {}, ["responseCode"]) || !Number.isInteger(statusCode)
      || statusCode < 200 || statusCode > 599 || [204, 205, 304].includes(statusCode)) {
    fail("Response must use a final HTTP status that permits a body and no extra options.");
  }
  let transform;
  if (set) {
    if (!only(rp, ["respondWith", "options"]) || rp.respondWith !== "firstIncomingItem") {
      fail("Edit Fields must feed a response using First Incoming Item.");
    }
    if (set.parameters.mode === "raw") {
      if (wp.httpMethod !== "POST") fail("The fixed body field projection requires a POST webhook.");
      transform = { type: "mapper", icon: "ArrowRightLeft",
        config: convertFieldProjection(set), outputs: [port("output", "Output", "object")] };
    } else {
      transform = { type: "function", icon: "Code",
        config: { outputValue: convertEditFields(set) }, outputs: [output] };
    }
    validateLine(workflow.connections, [hook, set, reply]);
  } else {
    if (!only(rp, ["respondWith", "responseBody", "options"]) || rp.respondWith !== "json"
        || typeof rp.responseBody !== "string") {
      fail("Response must use literal JSON.");
    }
    let body;
    try { body = JSON.parse(rp.responseBody); } catch { fail("Invalid literal JSON response."); }
    if (!isObject(body)) fail("Response must be a JSON object.");
    validateStatic(body);
    transform = { type: "function", icon: "Code", config: { outputValue: body }, outputs: [output] };
    validateLine(workflow.connections, [hook, reply]);
  }

  const start = position(hook, { x: 0, y: 0 });
  const end = position(reply, { x: 460, y: 0 });
  const middle = { x: start.x / 2 + end.x / 2, y: start.y / 2 + end.y / 2 };

  return {
    export_format: 1,
    flow: {
      name: workflow.name,
      description: "Converted from n8n. Review before starting; webhook URL changes.",
      version: "0.1.0",
      canvas_nodes: [
        makeNode("n8n-hook", hook.name, "webhook-trigger", "input", "Webhook", start, [], [port("output", "Output", "object")],
          { method: wp.httpMethod ?? "GET", path: `/${wp.path}`, authType: "none", responseMode: "last_node" }),
        makeNode("n8n-body", set?.name ?? "Set response JSON", transform.type, "process", transform.icon,
          set ? position(set, middle) : middle, [input], transform.outputs, transform.config),
        makeNode("n8n-response", reply.name, "http-out", "output", "Send", end, [input], [], { statusCode }),
      ],
      canvas_edges: [makeEdge("n8n-hook", "n8n-body"), makeEdge("n8n-body", "n8n-response")],
      viewport: { x: 0, y: 0, zoom: 1 },
    },
  };
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  try {
    if (process.argv.length !== 3) fail("Usage: node scripts/convert-n8n.mjs workflow.json");
    let workflow;
    try { workflow = JSON.parse(readFileSync(process.argv[2], "utf8").replace(/^\uFEFF/, "")); }
    catch { fail("Cannot read a valid JSON export."); }
    console.log(JSON.stringify(convertN8nExport(workflow), null, 2));
  } catch (error) {
    console.error(error.message);
    process.exitCode = 2;
  }
}
