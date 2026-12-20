import type { DraftPreview } from "@/api/drafts";
import { describe, expect, it } from "vitest";
import { buildDraftReview } from "./draftReview";

const preview: DraftPreview = {
  mode: "preview",
  requires_review: true,
  base_updated_at: "rev",
  review_id: "c".repeat(64),
  proposal: {
    nodes: [
      { id: "source", label: "New title" },
      { id: "next", label: "Keep only the name" },
    ],
    edges: [{ source: "source", target: "next" }],
  },
  changes: {
    added_nodes: ["next"],
    updated_nodes: ["source"],
    removed_nodes: ["old"],
    added_edges: 1,
    removed_edges: 1,
  },
};

describe("AI draft review", () => {
  it("shows added, renamed and removed nodes and real route changes without old configs", () => {
    const saved = {
      canvas_nodes: [
        {
          id: "source",
          data: {
            label: "Original title",
            config: { token: "not-in-summary" },
          },
        },
        { id: "old", data: { label: "Old output" } },
      ],
      canvas_edges: [
        { source: "source", sourceHandle: "error", target: "old" },
      ],
    };
    const review = buildDraftReview(saved, preview);
    expect(review).toEqual({
      addedNodes: ["Keep only the name (next)"],
      updatedNodes: ["Original title (source) → New title (source)"],
      removedNodes: ["Old output (old)"],
      addedEdges: ["New title (source) → Keep only the name (next)"],
      removedEdges: ["Original title (source) [error] → Old output (old)"],
    });
    expect(JSON.stringify(review)).not.toContain("not-in-summary");
  });

  it("ignores edge IDs and treats omitted handles as default", () => {
    const review = buildDraftReview(
      {
        canvas_nodes: [null, { id: "source", data: {} }],
        canvas_edges: [
          { id: "previous", source: "source", target: "next" },
          {
            id: "duplicate",
            source: "source",
            sourceHandle: "output",
            target: "next",
            targetHandle: "input",
          },
        ],
      },
      preview,
    );
    expect(review.addedEdges).toEqual([]);
    expect(review.removedEdges).toEqual([]);
    expect(review.removedNodes).toEqual(["old"]);
  });
});
