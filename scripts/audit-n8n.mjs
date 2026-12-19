import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

// These are implementation candidates, not importers or semantic equivalents.
const candidates = new Map(Object.entries({
  scheduleTrigger: "cron-trigger",
  webhook: "webhook-trigger",
  httpRequest: "http-request",
  if: "if-else",
  switch: "switch",
  filter: "filter",
  set: "mapper",
  aggregate: "aggregator",
}));

const isObject = (value) =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const nonEmpty = (value) => isObject(value) && Object.keys(value).length > 0;

function hasExpression(value) {
  const pending = [value];
  while (pending.length) {
    const item = pending.pop();
    if (typeof item === "string" && (item.startsWith("=") || item.includes("{{"))) return true;
    if (Array.isArray(item) || isObject(item)) {
      for (const child of Object.values(item)) pending.push(child);
    }
  }
  return false;
}

export function auditN8nExport(input) {
  const workflows = Array.isArray(input) ? input : [input];
  if (!workflows.length) throw new Error("Expected at least one n8n workflow.");
  return workflows.map((workflow, i) => {
    if (!isObject(workflow) || !Array.isArray(workflow.nodes) || !isObject(workflow.connections)) {
      throw new Error(`Workflow #${i + 1}: expected nodes and connections.`);
    }
    const nodes = workflow.nodes.map((node, j) => {
      if (!isObject(node) || typeof node.type !== "string" || !node.type.trim()) {
        throw new Error(`Workflow #${i + 1}, node #${j + 1}: missing node type.`);
      }
      const prefix = "n8n-nodes-base.";
      const candidate = node.type.startsWith(prefix) ? candidates.get(node.type.slice(prefix.length)) : undefined;
      return {
        node: j + 1,
        type: node.type,
        typeVersion: typeof node.typeVersion === "number" ? node.typeVersion : null,
        candidate: candidate ?? null,
        requiresCredentials: nonEmpty(node.credentials),
        hasExpressions: hasExpression(node.parameters),
        disabled: node.disabled === true,
      };
    });
    const connectionTypes = new Set();
    for (const edgeTypes of Object.values(workflow.connections)) {
      if (!isObject(edgeTypes)) throw new Error(`Workflow #${i + 1}: invalid connections.`);
      for (const type of Object.keys(edgeTypes)) connectionTypes.add(type);
    }
    const blockers = [];
    if (nodes.some((node) => !node.candidate)) blockers.push("unmapped-node-types");
    if (nodes.some((node) => node.requiresCredentials)) blockers.push("credentials-to-reconfigure");
    if (nodes.some((node) => node.hasExpressions)) blockers.push("expressions-to-review");
    if ([...connectionTypes].some((type) => type !== "main")) blockers.push("non-main-connections");
    if (nonEmpty(workflow.settings)) blockers.push("workflow-settings-to-review");
    return {
      workflow: i + 1,
      candidates: nodes.filter((node) => node.candidate !== null).length,
      unmapped: nodes.filter((node) => node.candidate === null).length,
      connectionTypes: [...connectionTypes].sort(),
      blockers,
      nodes,
    };
  });
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  if (process.argv.length !== 3) {
    console.error("Usage: node scripts/audit-n8n.mjs workflow.json");
    process.exitCode = 2;
  } else {
    try {
      let input;
      try {
        input = JSON.parse(readFileSync(process.argv[2], "utf8").replace(/^\uFEFF/, ""));
      } catch {
        throw new Error("Cannot read a valid JSON export.");
      }
      console.log(JSON.stringify(auditN8nExport(input), null, 2));
    } catch (error) {
      console.error(error.message);
      process.exitCode = 2;
    }
  }
}
