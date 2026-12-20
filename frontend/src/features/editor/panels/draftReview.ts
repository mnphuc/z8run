import type { DraftPreview } from "@/api/drafts";

type Canvas = { canvas_nodes?: unknown; canvas_edges?: unknown };
type Edge = {
  source: string;
  sourceHandle: string;
  target: string;
  targetHandle: string;
};

function object(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object"
    ? (value as Record<string, unknown>)
    : {};
}

function rows(value: unknown): Record<string, unknown>[] {
  return Array.isArray(value) ? value.map(object) : [];
}

function labels(nodes: unknown, old: boolean): Map<string, string> {
  const result = new Map<string, string>();
  for (const row of rows(nodes)) {
    const fields = old ? object(row.data) : row;
    if (typeof row.id === "string" && typeof fields.label === "string") {
      const label = fields.label.trim();
      if (label) result.set(row.id, label);
    }
  }
  return result;
}

function edges(value: unknown, old: boolean): Map<string, Edge> {
  const result = new Map<string, Edge>();
  for (const row of rows(value)) {
    if (typeof row.source !== "string" || typeof row.target !== "string")
      continue;
    const edge: Edge = {
      source: row.source,
      sourceHandle:
        old && typeof row.sourceHandle === "string"
          ? row.sourceHandle
          : "output",
      target: row.target,
      targetHandle:
        old && typeof row.targetHandle === "string"
          ? row.targetHandle
          : "input",
    };
    result.set(JSON.stringify(edge), edge);
  }
  return result;
}

function nodeName(id: string, names: Map<string, string>): string {
  const label = names.get(id);
  return label && label !== id ? `${label} (${id})` : id;
}

function portName(handle: string, standard: string) {
  return handle === standard ? "" : ` [${handle}]`;
}

function describe(edge: Edge, names: Map<string, string>): string {
  return `${nodeName(edge.source, names)}${portName(edge.sourceHandle, "output")} → ${nodeName(edge.target, names)}${portName(edge.targetHandle, "input")}`;
}

/** Present names and routes, not former node configs or credentials. */
export function buildDraftReview(saved: Canvas, preview: DraftPreview) {
  const before = labels(saved.canvas_nodes, true);
  const after = labels(preview.proposal.nodes, false);
  const removed = edges(saved.canvas_edges, true);
  const added = edges(preview.proposal.edges, false);
  const limit = 64;

  const difference = (
    left: Map<string, Edge>,
    right: Map<string, Edge>,
    names: Map<string, string>,
  ) =>
    Array.from(left)
      .filter(([key]) => !right.has(key))
      .slice(0, limit)
      .map(([, edge]) => describe(edge, names));

  return {
    addedNodes: preview.changes.added_nodes.map((id) => nodeName(id, after)),
    updatedNodes: preview.changes.updated_nodes.map((id) => {
      const previous = nodeName(id, before);
      const next = nodeName(id, after);
      return previous === next ? next : `${previous} → ${next}`;
    }),
    removedNodes: preview.changes.removed_nodes.map((id) =>
      nodeName(id, before),
    ),
    addedEdges: difference(added, removed, after),
    removedEdges: difference(removed, added, before),
  };
}
