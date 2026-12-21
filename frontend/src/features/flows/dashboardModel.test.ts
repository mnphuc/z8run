import type { FlowSummary } from "@/types/flow";
import { describe, expect, it } from "vitest";
import { filterFlows, readFlowExport, runState } from "./dashboardModel";

function flow(name: string, description: string, status: string): FlowSummary {
  return {
    id: name,
    name,
    description,
    status,
    nodes: 1,
    edges: 0,
    created_at: "2026-12-21T01:00:00Z",
    updated_at: "2026-12-21T01:00:00Z",
    last_run_at: null,
  };
}

const invoice = flow("Đối soát hóa đơn", "Mỗi ngày", "completed");
const notifications = flow("Gửi tin", "Nhắc khách hàng", "error");
const future = flow("Other workflow", "", "future-server-status");
const flows = [invoice, notifications, future];

describe("workflow dashboard", () => {
  it("matches Vietnamese text without accents or capitalization", () => {
    expect(filterFlows(flows, "  DOI soat ", "all")).toEqual([invoice]);
    expect(filterFlows(flows, "nhac khach hang", "all")).toEqual([
      notifications,
    ]);
    expect(invoice.name).toBe("Đối soát hóa đơn");
  });

  it("combines search with the persisted run status", () => {
    expect(filterFlows(flows, "tin", "error")).toEqual([notifications]);
    expect(filterFlows(flows, "tin", "completed")).toEqual([]);
    expect(filterFlows(flows, " ", "all")).toEqual(flows);
  });

  it("keeps unsupported states distinct from workflows that have not run", () => {
    expect(runState("idle")).toBe("idle");
    expect(runState("paused")).toBe("paused");
    expect(runState(future.status)).toBe("unknown");
    expect(filterFlows(flows, "", "idle")).toEqual([]);
    expect(filterFlows(flows, "", "unknown")).toEqual([future]);
  });

  it("rejects malformed export envelopes without exposing their content", () => {
    for (const invalid of [
      "{broken",
      "null",
      "{}",
      '{"flow":[]}',
      '{"flow":{"name":42}}',
    ]) {
      expect(() => readFlowExport(invalid)).toThrow();
    }
  });

  it("does not change the valid export before server validation", () => {
    const data = {
      flow: { name: "Đối soát hóa đơn", nodes: [{ type: "json" }] },
    };
    expect(readFlowExport(JSON.stringify(data))).toEqual(data);
  });
});
