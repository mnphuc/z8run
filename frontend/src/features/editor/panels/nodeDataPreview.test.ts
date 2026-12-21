import type { EngineEvent } from "@/lib/schemas";
import { expect, test } from "vitest";
import { nodeDataPreview } from "./nodeDataPreview";

const log = (events: EngineEvent[]) =>
  events.map((event, id) => ({ id, event }));

test("finds current node's previews without mixing workflows, runs or other nodes", () => {
  expect(
    nodeDataPreview(
      log([
        {
          type: "message_sent",
          flow_id: "flow",
          to_node: "node",
          payload: "old",
        },
        { type: "flow_started", flow_id: "flow", trace_id: "new" },
        {
          type: "message_sent",
          flow_id: "other",
          from_node: "node",
          payload: "foreign",
        },
        {
          type: "message_sent",
          flow_id: "flow",
          from_node: "upstream",
          to_node: "node",
          payload: null,
        },
        {
          type: "message_sent",
          flow_id: "flow",
          from_node: "elsewhere",
          payload: false,
        },
        {
          type: "node_completed",
          flow_id: "flow",
          node_id: "node",
          output: "fallback",
        },
        {
          type: "message_sent",
          flow_id: "flow",
          from_node: "node",
          payload: { n: 2 },
        },
      ]),
      "flow",
      "node",
    ),
  ).toEqual({
    input: [{ id: 3, value: null }],
    output: [{ id: 6, value: { n: 2 } }],
  });
});

test("handles terminal outputs, unmapped nodes and a bounded sample", () => {
  const events: EngineEvent[] = Array.from({ length: 18 }, (_, i) => ({
    type: "message_sent",
    flow_id: "flow",
    to_node: "node",
    payload: i,
  }));
  events.push({
    type: "node_completed",
    flow_id: "flow",
    node_id: "node",
    output: false,
  });
  expect(nodeDataPreview(log(events), "flow", undefined)).toEqual({
    input: [],
    output: [],
  });
  const { input, output } = nodeDataPreview(log(events), "flow", "node");
  expect(input.map(({ value }) => value)).toEqual(
    Array.from({ length: 12 }, (_, i) => i),
  );
  expect(output).toEqual([{ id: 18, value: false }]);
});
