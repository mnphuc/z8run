import type { FlowSummary } from "@/types/flow";

export const RUN_STATES = [
  "idle",
  "running",
  "paused",
  "completed",
  "error",
  "stopped",
  "unknown",
] as const;

export type RunState = (typeof RUN_STATES)[number];
export type RunFilter = RunState | "all";

export function runState(status: string): RunState {
  return RUN_STATES.find((value) => value === status) ?? "unknown";
}

function fold(text: string): string {
  return text
    .normalize("NFD")
    .toLowerCase()
    .replace(/\p{M}/gu, "")
    .replace(/đ/g, "d");
}

export function filterFlows(
  flows: readonly FlowSummary[],
  query: string,
  status: RunFilter,
): FlowSummary[] {
  const search = fold(query.trim());
  return flows.filter(
    (flow) =>
      (status === "all" || runState(flow.status) === status) &&
      (!search ||
        fold(flow.name).includes(search) ||
        fold(flow.description).includes(search)),
  );
}

export function readFlowExport(text: string): unknown {
  const candidate: unknown = JSON.parse(text);
  // The server still validates versions, node types, and canvas structure.
  if (
    candidate === null ||
    typeof candidate !== "object" ||
    !("flow" in candidate) ||
    candidate.flow === null ||
    typeof candidate.flow !== "object" ||
    !("name" in candidate.flow) ||
    typeof candidate.flow.name !== "string"
  ) {
    throw new Error("Invalid z8run export");
  }
  return candidate;
}
