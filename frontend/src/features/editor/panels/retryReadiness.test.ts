import { parseRunHistory } from "@/api/retries";
import { describe, expect, it } from "vitest";
import { canPinRevision, readyRevision, retryStatus } from "./retryReadiness";

const flow = "d43b9c5f-365c-43b3-abb6-d6905d22c74a";
const id = "53af1a2c-7d7d-4ba4-ac6f-d31f37c4bc7e";
const trace = "44b85328-bf9f-41fa-b82b-669a5a26335e";
const revision = "2026-12-20T01:05:00+00:00";
const execution = {
  id,
  trace_id: trace,
  started_at: revision,
  status: "error",
};

describe("pinned retry readiness", () => {
  it("allows pinning only supported non-deployed canvases", () => {
    expect(canPinRevision(["function", "batch"], false)).toBe(true);
    expect(canPinRevision([], false)).toBe(false);
    expect(canPinRevision(["delay"], true)).toBe(false);
    expect(canPinRevision(["delay", "http-request"], false)).toBe(false);
  });

  it("requires a present failed record and a retained, ready revision", () => {
    const visible = parseRunHistory(
      {
        flow_id: flow,
        executions: [execution],
        previous_revision_retries: { [id]: { status: "ready", revision } },
      },
      flow,
    );
    expect(readyRevision(visible, id)).toBe(revision);
    expect(readyRevision({ ...visible, executions: [] }, id)).toBe(null);
    expect(
      readyRevision(
        {
          ...visible,
          executions: [{ ...execution, status: "completed" }],
        },
        id,
      ),
    ).toBe(null);
    for (const status of [
      "active_run",
      "deployed",
      "not_retained",
      "not_retryable",
    ] as const) {
      expect(
        readyRevision(
          {
            ...visible,
            previous_revision_retries: { [id]: { status, revision } },
          },
          id,
        ),
      ).toBe(null);
    }
    expect(retryStatus({ status: "active_run", revision })).toContain("active");
    expect(retryStatus(undefined)).toBe("No retained revision");
  });

  it("drops old raw log fields and falls back safely when metadata is absent", () => {
    const history = parseRunHistory(
      {
        flow_id: flow,
        executions: [
          { ...execution, node_logs: "not needed", graph: "not needed" },
        ],
      },
      flow,
    );
    expect(history.executions).toEqual([execution]);
    expect(readyRevision(history, id)).toBe(null);
    expect(() => parseRunHistory(history, trace)).toThrow("does not match");
  });
});
