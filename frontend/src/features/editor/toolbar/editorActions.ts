// Keep the HTTP entrance types aligned with HOOK_NODE_TYPES in z8run-api.
const httpEntrances = new Set(["http-in", "webhook", "webhook-trigger"]);

export function editorStartAction(
  nodes: readonly { id: string; data: { type: string } }[],
  published: boolean,
  capture: boolean,
) {
  if (nodes.some((node) => node.id && httpEntrances.has(node.data.type)))
    return published ? "republish" : "publish";
  if (capture) return "runPinned";
  // The API withdraws any already-published HTTP routes when it starts a
  // graph that has no HTTP entrance. That side effect must not be hidden.
  return published ? "unpublishAndRun" : "run";
}
