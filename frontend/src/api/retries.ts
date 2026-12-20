import { z } from "zod";
import { api } from "./client";

const readinessSchema = z.enum([
  "ready",
  "not_retained",
  "not_retryable",
  "active_run",
  "deployed",
]);
const retryRevisionSchema = z.object({
  status: readinessSchema,
  revision: z.iso.datetime({ offset: true }).nullable(),
});
const runSchema = z.object({
  id: z.uuid(),
  trace_id: z.uuid(),
  started_at: z.iso.datetime({ offset: true }),
  status: z.string(),
});
const historySchema = z.object({
  flow_id: z.uuid(),
  executions: z.array(runSchema).max(50),
  previous_revision_retries: z
    .record(z.uuid(), retryRevisionSchema)
    .default({}),
});
const startedSchema = z.object({
  flow_id: z.uuid(),
  retry_of: z.uuid(),
  trace_id: z.uuid(),
  mode: z.literal("previous_revision"),
  retry_revision: z.iso.datetime({ offset: true }),
  status: z.literal("running"),
});

export type RunHistory = z.infer<typeof historySchema>;
export type RetryAvailability = z.infer<typeof retryRevisionSchema>;

export function parseRunHistory(payload: unknown, flowId: string): RunHistory {
  const history = historySchema.parse(payload);
  if (history.flow_id !== flowId)
    throw new Error("Workflow history does not match this canvas.");
  return history;
}

export const retriesApi = {
  history: async (flowId: string) =>
    parseRunHistory(
      await api.get(`flows/${flowId}/executions`).json<unknown>(),
      flowId,
    ),

  startPrevious: async (
    flowId: string,
    executionId: string,
    revision: string,
  ) => {
    const started = startedSchema.parse(
      await api
        .post(`flows/${flowId}/executions/${executionId}/retry`, {
          json: { mode: "previous_revision" },
          retry: 0,
        })
        .json<unknown>(),
    );
    if (
      started.flow_id !== flowId ||
      started.retry_of !== executionId ||
      started.retry_revision !== revision
    ) {
      throw new Error(
        "The requested start could not be confirmed. Check run history before retrying.",
      );
    }
    return started;
  },
};
