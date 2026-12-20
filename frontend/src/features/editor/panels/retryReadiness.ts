import type { RetryAvailability, RunHistory } from "@/api/retries";

const supported = new Set(["function", "json", "batch", "delay", "debug"]);

export function canPinRevision(
  nodeTypes: readonly string[],
  deployed: boolean,
): boolean {
  return (
    !deployed &&
    nodeTypes.length > 0 &&
    nodeTypes.every((type) => supported.has(type))
  );
}

export function readyRevision(
  history: RunHistory | undefined,
  executionId: string,
): string | null {
  const record = history?.executions.find((run) => run.id === executionId);
  const candidate = history?.previous_revision_retries[executionId];
  return record?.status === "error" && candidate?.status === "ready"
    ? candidate.revision
    : null;
}

export function retryStatus(candidate: RetryAvailability | undefined): string {
  switch (candidate?.status) {
    case "ready":
      return candidate.revision
        ? "Previous revision available"
        : "No retained revision";
    case "not_retryable":
      return "Only failed, input-free runs can be retried";
    case "active_run":
      return "Unavailable while a run is active";
    case "deployed":
      return "Unavailable while webhooks are published";
    default:
      return "No retained revision";
  }
}
