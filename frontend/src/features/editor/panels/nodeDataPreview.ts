import type { EngineEvent } from "@/lib/schemas";

export interface NodeDataSample {
  id: number;
  value: unknown;
}

export function nodeDataPreview(
  logs: readonly { id: number; event: EngineEvent }[],
  flowId: string | null,
  runtimeId: string | undefined,
) {
  const input: NodeDataSample[] = [];
  const output: NodeDataSample[] = [];
  const messageIds = new Set<string>();
  let terminal: NodeDataSample | undefined;
  if (!flowId || !runtimeId) return { input, output };

  // Resolve only the active workflow/node and never show data retained from
  // an earlier execution when the latest one has not reached this node.
  let start = logs.length - 1;
  while (start >= 0) {
    const event = logs[start]?.event;
    if (event?.flow_id === flowId && event.type === "flow_started") break;
    start--;
  }
  for (const { id, event } of logs.slice(start + 1)) {
    if (event.flow_id !== flowId) continue;
    if (event.type === "message_sent" && event.payload !== undefined) {
      const item = { id, value: event.payload };
      if (event.to_node === runtimeId) input.push(item);
      if (
        event.from_node === runtimeId &&
        (!event.message_id || !messageIds.has(event.message_id))
      ) {
        output.push(item);
        if (event.message_id) messageIds.add(event.message_id);
      }
    } else if (
      event.type === "node_completed" &&
      event.node_id === runtimeId &&
      event.output !== undefined
    ) {
      terminal = { id, value: event.output };
    }
  }
  return {
    input: input.slice(0, 12),
    output: output.length ? output.slice(0, 12) : terminal ? [terminal] : [],
  };
}
