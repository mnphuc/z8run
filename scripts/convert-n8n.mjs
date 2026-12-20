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

// A grammar, not an expression evaluator. Each entry projects one fixed JSON
// body path to a flat output key with an explicit null fallback.
const inheritedKeys = new Set([Object, Array, String, Number, Boolean]
  .flatMap((type) => Object.getOwnPropertyNames(type.prototype)));
const fixedProjection = /^=\{\{\s*\(\s*\{([^{}]*)\}\s*\)\s*\}\}$/;
const fixedField = /^\s*"([a-zA-Z_][a-zA-Z0-9_-]{0,63})"\s*:\s*\$json\.body\?\.([a-zA-Z_][a-zA-Z0-9_]{0,63}(?:\?\.[a-zA-Z_][a-zA-Z0-9_]{0,63}){0,2})\s*\?\?\s*null\s*$/;
const jsReservedKeys = ["__proto__", "constructor", "prototype"];
const maxProjectionFields = 8;

function compileFixedProjection(expression, description) {
  const parsed = typeof expression === "string" && expression.length <= 2048
    ? fixedProjection.exec(expression) : null;
  const unsupported = () => fail(
    description + " supports only 1–8 fixed body fields (up to three levels) with null fallbacks and unique output names.",
  );
  if (!parsed || parsed[0].length !== expression.length) unsupported();

  const entries = parsed[1].split(",");
  if (entries.length > maxProjectionFields) unsupported();
  const names = new Set();
  const mappings = entries.map((entry) => {
    const field = fixedField.exec(entry);
    if (!field) unsupported();
    const [, to, from] = field;
    const segments = from.split("?.");
    if (jsReservedKeys.includes(to) || names.has(to)
        || segments.some((segment) => jsReservedKeys.includes(segment) || inheritedKeys.has(segment))) unsupported();
    names.add(to);
    return { from: "body." + segments.join("."), to, default: null };
  });
  return { mappings, passThrough: false };
}

function convertRawEditFields(node, method) {
  const p = node.parameters;
  if (node.typeVersion !== 3.5 || !only(p, ["mode", "jsonOutput", "includeOtherFields", "options"])
      || !(p.includeOtherFields === undefined || p.includeOtherFields === false) || !empty(p.options)) {
    fail("Edit Fields JSON mode requires version 3.5, a literal object or 1–8 fixed body fields, and no extra options or retained fields.");
  }
  if (typeof p.jsonOutput !== "string" || p.jsonOutput.length > 16384) {
    fail("Edit Fields JSON output must be JSON text of at most 16384 characters.");
  }
  if (p.jsonOutput.startsWith("=")) {
    if (method !== "POST") fail("The fixed body field projection requires a POST webhook.");
    return projectionNode(compileFixedProjection(p.jsonOutput, "Edit Fields JSON mode"));
  }

  if (p.jsonOutput.includes("{{")) fail("Edit Fields JSON contains an expression.");
  let body;
  try { body = JSON.parse(p.jsonOutput); } catch {
    fail("Edit Fields requires a valid literal JSON object.");
  }
  if (!isObject(body) || !Object.keys(body).every((key) => /^[a-zA-Z_][a-zA-Z0-9_-]{0,63}$/.test(key))) {
    fail("Edit Fields requires a literal JSON object with simple top-level field names.");
  }
  const pending = [[body, 0]];
  while (pending.length) {
    const [value, depth] = pending.pop();
    if (depth > 32) fail("Edit Fields JSON supports at most 32 nesting levels.");
    if (typeof value === "string" && !value.isWellFormed()) fail("Edit Fields JSON requires valid Unicode.");
    if (typeof value === "number" && !Number.isFinite(value)) fail("Edit Fields JSON requires finite numbers.");
    if (isObject(value) || Array.isArray(value)) {
      for (const [key, child] of Object.entries(value)) {
        if (jsReservedKeys.includes(key)) fail("Edit Fields JSON contains a reserved key.");
        if (!key.isWellFormed()) fail("Edit Fields JSON requires valid Unicode keys.");
        if (key.includes("{{")) fail("Edit Fields JSON contains an expression in a key.");
        pending.push([child, depth + 1]);
      }
    }
  }
  validateStatic(body, "Edit Fields JSON");
  return { type: "function", icon: "Code", config: { outputValue: body }, outputs: [output] };
}

function projectionNode(config) {
  return { type: "mapper", icon: "ArrowRightLeft", config, outputs: [port("output", "Output", "object")] };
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

const permitsResponseBody = (code) => Number.isInteger(code)
  && code >= 200 && code <= 599 && ![204, 205, 304].includes(code);

// Webhook's fixed status selector is a collection, unlike Respond to Webhook.
function lastNodeStatus(options) {
  if (empty(options)) return 200;
  const selector = options?.responseCode;
  const values = selector?.values;
  if (only(options, ["responseCode"]) && only(selector, ["values"])) {
    if (only(values, ["responseCode"])
        && [200, 201, 301, 302, 400, 401, 403, 404].includes(values.responseCode)) return values.responseCode;
    if (only(values, ["responseCode", "customCode"])
        && values.responseCode === "customCode" && permitsResponseBody(values.customCode)) return values.customCode;
  }
  fail("Last-node Webhook requires a literal response code that permits a body and no other options.");
}

// Narrow linear slices: literal JSON, fixed Edit Fields, or fixed body
// field projections. No partial imports or arbitrary expression evaluation.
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
  const lastNode = hook?.parameters.responseMode === "lastNode";
  const validShape = lastNode
    ? hook.typeVersion === 2.3 && !reply && set && workflow.nodes.length === 2
    : reply && Boolean(set) === (workflow.nodes.length === 3)
        && [1, 1.1, 1.2, 1.3, 1.4, 1.5].includes(reply.typeVersion);
  if (!hook || !validShape
      || new Set(workflow.nodes.map((node) => node.name)).size !== workflow.nodes.length
      // Versions 2.2/2.3 changed authenticated behavior, excluded below.
      || ![2, 2.1, 2.2, 2.3].includes(hook.typeVersion)) {
    fail("Unsupported webhook or response node type/version.");
  }
  const wp = hook.parameters;
  const wpKeys = ["path", "httpMethod", "responseMode", "authentication", "options"];
  if (lastNode) wpKeys.push("responseData");
  if (!only(wp, wpKeys) || (!lastNode && !empty(wp.options)) || (wp.authentication ?? "none") !== "none"
      || typeof wp.path !== "string" || !/^[a-zA-Z0-9_-]+(?:\/[a-zA-Z0-9_-]+)*$/.test(wp.path)
      || !["GET", "POST", "PUT", "PATCH", "DELETE"].includes(wp.httpMethod ?? "GET")
      || (!lastNode && wp.responseMode !== "responseNode")) {
    if (lastNode) fail("Last-node Webhook must use a literal path, a single method, and no auth or extra fields.");
    fail("Webhook must use a literal path, no auth or extra options, and Respond to Webhook mode.");
  }
  if (lastNode && wp.responseData !== undefined && wp.responseData !== "firstEntryJson") {
    fail("Last-node Webhook supports only First Entry JSON.");
  }
  const rp = reply?.parameters;
  const statusCode = lastNode ? lastNodeStatus(wp.options) : (rp.options?.responseCode ?? 200);
  if (!lastNode && (!only(rp.options ?? {}, ["responseCode"]) || !permitsResponseBody(statusCode))) {
    fail("Response must use a final HTTP status that permits a body and no extra options.");
  }
  let transform;
  if (set) {
    if (!lastNode && (!only(rp, ["respondWith", "options"]) || rp.respondWith !== "firstIncomingItem")) {
      fail("Edit Fields must feed a response using First Incoming Item.");
    }
    if (set.parameters.mode === "raw") {
      transform = convertRawEditFields(set, wp.httpMethod);
    } else {
      transform = { type: "function", icon: "Code",
        config: { outputValue: convertEditFields(set) }, outputs: [output] };
    }
    validateLine(workflow.connections, lastNode ? [hook, set] : [hook, set, reply]);
  } else {
    if (!only(rp, ["respondWith", "responseBody", "options"]) || rp.respondWith !== "json"
        || typeof rp.responseBody !== "string") {
      fail("Response must use literal JSON or a supported fixed body projection in JSON mode.");
    }
    if (rp.responseBody.startsWith("={{")) {
      if (hook.typeVersion !== 2.3 || wp.httpMethod !== "POST" || reply.typeVersion !== 1.5) {
        fail("Direct body projection requires Webhook 2.3 POST and Respond to Webhook 1.5.");
      }
      transform = projectionNode(compileFixedProjection(rp.responseBody, "Direct JSON response"));
    } else {
      let body;
      try { body = JSON.parse(rp.responseBody); } catch { fail("Invalid literal JSON response."); }
      if (!isObject(body)) fail("Response must be a JSON object.");
      validateStatic(body);
      transform = { type: "function", icon: "Code", config: { outputValue: body }, outputs: [output] };
    }
    validateLine(workflow.connections, [hook, reply]);
  }

  const start = position(hook, { x: 0, y: 0 });
  const lastNodePosition = lastNode && position(set, { x: 230, y: 0 });
  const end = lastNode
    ? { x: Math.max(start.x, lastNodePosition.x) + 230, y: lastNodePosition.y }
    : position(reply, { x: 460, y: 0 });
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
        makeNode("n8n-body", set?.name ?? (transform.type === "mapper" ? "Project response fields" : "Set response JSON"), transform.type, "process", transform.icon,
          set ? position(set, middle) : middle, [input], transform.outputs, transform.config),
        makeNode("n8n-response", reply?.name ?? "Webhook response", "http-out", "output", "Send", end, [input], [], { statusCode }),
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
