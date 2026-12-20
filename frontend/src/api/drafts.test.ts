import { describe, expect, it, vi } from "vitest";
import { api } from "./client";
import { draftApi, parseDraftPreview, reviewedRequest } from "./drafts";

vi.mock("./client", () => ({ api: { post: vi.fn() } }));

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
  it("allows the longest model deadline only on Generate, with no retries", async () => {
    const post = vi.mocked(api.post);
    post.mockReturnValue({
      json: async () => fixture,
    } as unknown as ReturnType<typeof api.post>);
    const instruction = {
      base_updated_at: fixture.base_updated_at,
      intent: "create" as const,
      instruction: "Synthetic",
      allow_model_request: true as const,
    };
    await draftApi.generate("example", instruction);
    expect(post).toHaveBeenLastCalledWith("flows/example/drafts/generate", {
      json: instruction,
      retry: 0,
      timeout: 97_000,
    });
    const preview = parseDraftPreview(fixture);
    draftApi.apply("example", preview, true);
    expect(post).toHaveBeenLastCalledWith("flows/example/drafts/apply", {
      json: reviewedRequest(preview, true),
      retry: 0,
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
