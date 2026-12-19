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

function validateStatic(value) {
  const pending = [value];
  while (pending.length) {
    const item = pending.pop();
    if (typeof item === "string" && (item.startsWith("vault:") || item.startsWith("=") || item.includes("{{"))) {
      fail("Response contains an expression or vault reference.");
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

// An intentionally narrow slice: one unauthenticated webhook feeding one
// Respond to Webhook node with a literal JSON object. No partial imports.
export function convertN8nExport(workflow) {
  if (!isObject(workflow) || typeof workflow.name !== "string" || !workflow.name.trim()
      || !Array.isArray(workflow.nodes) || workflow.nodes.length !== 2
      || !isObject(workflow.connections)
      || !only(workflow.settings ?? {}, ["executionOrder"])
      || (workflow.settings?.executionOrder !== undefined && workflow.settings.executionOrder !== "v1")) {
    fail("Expected one workflow with exactly two nodes and no custom workflow settings.");
  }
  if (!workflow.nodes.every((n) => isObject(n) && typeof n.name === "string" && n.name.trim()
      && isObject(n.parameters) && empty(n.credentials) && !n.disabled && !n.retryOnFail
      && !n.executeOnce && !n.continueOnFail && !n.alwaysOutputData
      && (n.onError === undefined || n.onError === "stopWorkflow"))) {
    fail("Nodes must be enabled and use no credentials or custom execution settings.");
  }
  const hook = workflow.nodes.find((n) => n.type === type("webhook"));
  const reply = workflow.nodes.find((n) => n.type === type("respondToWebhook"));
  if (!hook || !reply || hook.name === reply.name || ![2, 2.1].includes(hook.typeVersion)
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
  if (!only(rp, ["respondWith", "responseBody", "options"]) || rp.respondWith !== "json"
      || !only(rp.options ?? {}, ["responseCode"]) || !Number.isInteger(statusCode)
      || statusCode < 200 || statusCode > 599 || [204, 205, 304].includes(statusCode)
      || typeof rp.responseBody !== "string") {
    fail("Response must use literal JSON and a final HTTP status that permits a body.");
  }
  let body;
  try { body = JSON.parse(rp.responseBody); } catch { fail("Invalid literal JSON response."); }
  if (!isObject(body)) fail("Response must be a JSON object.");
  validateStatic(body);

  if (!only(workflow.connections, [hook.name]) || !Object.hasOwn(workflow.connections, hook.name)) {
    fail("Expected a single connection from the webhook to the response.");
  }
  const source = workflow.connections[hook.name];
  const main = source?.main;
  const edge = main?.[0]?.[0];
  if (!only(source, ["main"]) || !Array.isArray(main) || main.length !== 1
      || !Array.isArray(main[0]) || main[0].length !== 1 || !only(edge, ["node", "type", "index"])
      || edge.node !== reply.name || edge.type !== "main" || edge.index !== 0) {
    fail("Expected a single main connection to response input 0.");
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
        makeNode("n8n-body", "Set response JSON", "function", "process", "Code", middle, [input], [output], { outputValue: body }),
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
