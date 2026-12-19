import { describe, expect, it } from "vitest";
import { parseDraftPreview, reviewedRequest } from "./drafts";

const fixture = {
  mode: "preview",
  requires_review: true,
  base_updated_at: "revision",
  review_id: "a".repeat(64),
  proposal: { base_updated_at: "revision", nodes: [], edges: [] },
  changes: {
    added_nodes: [],
    updated_nodes: [],
    removed_nodes: [],
    added_edges: 0,
    removed_edges: 0,
  },
};

describe("workflow draft API boundary", () => {
  it("carries the exact proposal and review ID only after confirmation", () => {
    const preview = parseDraftPreview(fixture);
    expect(() => reviewedRequest(preview, false)).toThrow(/confirmation/i);
    expect(reviewedRequest(preview, true)).toEqual({
      confirmed: true,
      review_id: fixture.review_id,
      proposal: fixture.proposal,
    });
  });
  it("rejects an incomplete or malformed review response", () => {
    expect(() => parseDraftPreview({ ...fixture, proposal: null })).toThrow();
    expect(() =>
      parseDraftPreview({ ...fixture, requires_review: false }),
    ).toThrow();
    expect(() => parseDraftPreview({ ...fixture, review_id: "" })).toThrow();
  });
});
