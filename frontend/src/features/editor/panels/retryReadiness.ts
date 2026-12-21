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

export function retryStatus(
  candidate: RetryAvailability | undefined,
  locale: "en" | "vi" = "en",
): string {
  const vi = locale === "vi";
  switch (candidate?.status) {
    case "ready":
      return candidate.revision
        ? vi
          ? "Có phiên bản trước để chạy lại"
          : "Previous revision available"
        : vi
          ? "Không có phiên bản đã lưu"
          : "No retained revision";
    case "not_retryable":
      return vi
        ? "Chỉ chạy lại được lượt đã lỗi và không cần dữ liệu đầu vào"
        : "Only failed, input-free runs can be retried";
    case "active_run":
      return vi
        ? "Không thể chạy lại khi một lượt đang chạy"
        : "Unavailable while a run is active";
    case "deployed":
      return vi
        ? "Không thể chạy lại khi webhook đang hoạt động"
        : "Unavailable while webhooks are published";
    default:
      return vi ? "Không có phiên bản đã lưu" : "No retained revision";
  }
}

const statusLabels: Record<string, [string, string]> = {
  running: ["Running", "Đang chạy"],
  success: ["Succeeded", "Thành công"],
  completed: ["Completed", "Đã hoàn tất"],
  error: ["Failed", "Thất bại"],
  stopped: ["Stopped", "Đã dừng"],
  cancelled: ["Cancelled", "Đã hủy"],
  pending: ["Pending", "Đang chờ"],
  queued: ["Queued", "Trong hàng đợi"],
};

export function runStatus(status: string, locale: "en" | "vi"): string {
  return (
    (Object.hasOwn(statusLabels, status)
      ? statusLabels[status]?.[locale === "vi" ? 1 : 0]
      : undefined) ?? status
  );
}
