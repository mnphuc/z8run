import { z } from "zod";
import { api } from "./client";

const previewSchema = z.object({
  mode: z.literal("preview"),
  requires_review: z.literal(true),
  base_updated_at: z.string(),
  review_id: z.string().regex(/^[a-f0-9]{64}$/),
  proposal: z.record(z.string(), z.unknown()),
  changes: z.object({
    added_nodes: z.array(z.string()),
    updated_nodes: z.array(z.string()),
    removed_nodes: z.array(z.string()),
    added_edges: z.number().int().nonnegative(),
    removed_edges: z.number().int().nonnegative(),
  }),
});

export type DraftPreview = z.infer<typeof previewSchema>;
export const parseDraftPreview = (value: unknown) => previewSchema.parse(value);

export function reviewedRequest(preview: DraftPreview, confirmed: boolean) {
  if (!confirmed) throw new Error("Review confirmation is required.");
  return {
    confirmed: true,
    review_id: preview.review_id,
    proposal: preview.proposal,
  };
}

export const draftApi = {
  generate: (
    id: string,
    input: {
      base_updated_at: string;
      instruction: string;
      intent: "create" | "repair";
      allow_model_request: true;
    },
  ) =>
    api
      .post(`flows/${id}/drafts/generate`, {
        json: input,
        retry: 0,
        // The server caps an operator-configured model request at 90 s.
        // Give it time to return its own deadline response; do not retry.
        timeout: 97_000,
      })
      .json<unknown>()
      .then(parseDraftPreview),

  apply: (id: string, preview: DraftPreview, confirmed: boolean) =>
    api.post(`flows/${id}/drafts/apply`, {
      json: reviewedRequest(preview, confirmed),
      retry: 0,
    }),
};
