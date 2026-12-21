import { type RunHistory, retriesApi } from "@/api/retries";
import { useEngineStore } from "@/hooks/useEngineSocket";
import { useLocale } from "@/i18n";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import * as Dialog from "@radix-ui/react-dialog";
import { History } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  canPinRevision,
  readyRevision,
  retryStatus,
  runStatus,
} from "./retryReadiness";

interface SelectedRevision {
  executionId: string;
  revision: string;
}

export function PinNextRun({
  flowId,
  checked,
  onChange,
}: {
  flowId: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
}) {
  const locale = useLocale();
  const l = (en: string, vi: string) => (locale === "vi" ? vi : en);
  const eligible = useFlowStore(
    (state) =>
      state.flowId === flowId &&
      canPinRevision(
        state.nodes.map((node) => node.data.type),
        state.deployed,
      ),
  );
  return (
    <label
      className="flex min-h-9 flex-wrap items-center gap-1.5 px-1.5 text-xs text-slate-300"
      title={l(
        "Opt in for one manual run. Keeps only the eligible graph, not its run data or credentials.",
        "Chỉ áp dụng cho một lượt chạy tay. Chỉ giữ sơ đồ workflow đủ điều kiện, không giữ dữ liệu chạy hay thông tin xác thực.",
      )}
    >
      <input
        type="checkbox"
        aria-label={l(
          "Keep revision for next run",
          "Giữ phiên bản cho lượt chạy sau",
        )}
        checked={checked}
        disabled={!eligible && !checked}
        onChange={(event) => onChange(event.target.checked)}
      />
      {l("Keep revision for next run", "Giữ phiên bản cho lượt chạy sau")}
      {!eligible && checked && (
        <span className="text-amber-300">
          {l(
            "Turn off to continue without keeping a revision.",
            "Tắt tùy chọn để tiếp tục mà không giữ phiên bản.",
          )}
        </span>
      )}
    </label>
  );
}

export function RetryHistoryDialog({ flowId }: { flowId: string }) {
  const locale = useLocale();
  const l = (en: string, vi: string) => (locale === "vi" ? vi : en);
  const [open, setOpen] = useState(false);
  const [history, setHistory] = useState<RunHistory>();
  const [selection, setSelection] = useState<SelectedRevision>();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [pendingTrace, setPendingTrace] = useState<string>();
  const revisionLock = useRef(false);
  const requests = useRef(0);
  const running = useEngineStore((state) => state.running);
  const deployed = useFlowStore((state) => state.deployed);
  const loaded = useFlowStore((state) => state.flowId === flowId);

  const fetchHistory = useCallback(async () => {
    const id = ++requests.current;
    try {
      const latest = await retriesApi.history(flowId);
      if (id === requests.current) {
        setHistory(latest);
        setPendingTrace((trace) =>
          latest.executions.some(
            (run) => run.trace_id === trace && run.status !== "running",
          )
            ? undefined
            : trace,
        );
      }
      return latest;
    } catch (cause) {
      const message = await extractErrorMessage(
        cause,
        locale === "vi"
          ? "Không tải được lịch sử chạy."
          : "Could not load run history.",
      );
      if (id === requests.current) {
        setHistory(undefined);
        setError(message);
      }
      return undefined;
    }
  }, [flowId, locale]);

  useEffect(() => {
    if (!open) return;
    void fetchHistory();
    const poll = window.setInterval(() => {
      if (!revisionLock.current) void fetchHistory();
    }, 4000);
    return () => {
      window.clearInterval(poll);
      requests.current += 1;
    };
  }, [open, fetchHistory]);

  const blocked = busy || !!pendingTrace || running || deployed || !loaded;
  const canConfirm =
    !!selection &&
    !blocked &&
    readyRevision(history, selection.executionId) === selection.revision;

  const start = async () => {
    if (!canConfirm || !selection || revisionLock.current) return;
    const chosen = selection;
    revisionLock.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      // A history row may have aged out or lost eligibility since the
      // confirmation was opened. Recheck without ever falling back to Start.
      const latest = await fetchHistory();
      if (
        readyRevision(latest, chosen.executionId) !== chosen.revision ||
        useEngineStore.getState().running ||
        useFlowStore.getState().deployed ||
        useFlowStore.getState().flowId !== flowId
      ) {
        setSelection(undefined);
        if (latest)
          setError(
            l(
              "This previous revision is no longer available to retry. Run history was refreshed.",
              "Không thể chạy lại phiên bản này. Lịch sử chạy đã được cập nhật.",
            ),
          );
        return;
      }
      const started = await retriesApi.startPrevious(
        flowId,
        chosen.executionId,
        chosen.revision,
      );
      setPendingTrace(started.trace_id);
      setNotice(
        l(
          "Previous revision started. The current canvas was not changed.",
          "Đã bắt đầu chạy phiên bản trước. Workflow hiện tại không thay đổi.",
        ),
      );
      setSelection(undefined);
      await fetchHistory();
    } catch (cause) {
      const response = (cause as { response?: Response })?.response;
      const message = await extractErrorMessage(
        cause,
        l(
          "Could not confirm that the previous revision started.",
          "Chưa xác nhận được là phiên bản trước đã chạy.",
        ),
      );
      setSelection(undefined);
      const refreshed = await fetchHistory();
      if (response?.status === 409 || response?.status === 404) {
        setError(
          refreshed
            ? `${message} ${l("Check the refreshed run history before trying again.", "Xem lại lịch sử đã cập nhật trước khi thử lại.")}`
            : `${message} ${l("History could not refresh; try Refresh history first.", "Chưa cập nhật được lịch sử. Hãy bấm Làm mới lịch sử trước.")}`,
        );
      } else {
        setError(message);
      }
    } finally {
      revisionLock.current = false;
      setBusy(false);
    }
  };

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(next) => {
        if (revisionLock.current) return;
        setOpen(next);
        if (!next) {
          setHistory(undefined);
          setSelection(undefined);
          setError("");
          setNotice("");
        }
      }}
    >
      <Dialog.Trigger asChild>
        <button
          type="button"
          disabled={!loaded}
          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-800 px-2.5 py-1.5 text-xs font-medium text-slate-100 hover:bg-slate-700 focus-visible:outline focus-visible:outline-2 focus-visible:outline-sky-400 disabled:opacity-50"
        >
          <History size={14} aria-hidden="true" />
          {l("Run history", "Lịch sử chạy")}
        </button>
      </Dialog.Trigger>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-40 bg-black/60" />
        <Dialog.Content
          className="fixed left-1/2 top-1/2 z-50 max-h-[85vh] w-[min(92vw,44rem)] -translate-x-1/2 -translate-y-1/2 overflow-auto rounded-lg bg-slate-950 p-5 text-slate-100 shadow-xl"
          onEscapeKeyDown={(event) => {
            if (revisionLock.current) event.preventDefault();
          }}
          onPointerDownOutside={(event) => event.preventDefault()}
        >
          <Dialog.Title className="text-lg font-semibold">
            {l("Workflow run history", "Lịch sử chạy workflow")}
          </Dialog.Title>
          <Dialog.Description className="my-2 text-sm text-slate-300">
            {l(
              "Only retained revisions of opted-in, input-free failures can run again. A retry starts from the beginning without changing the saved canvas.",
              "Chỉ chạy lại được lượt đã lỗi, không cần dữ liệu đầu vào và có lưu phiên bản. Workflow sẽ chạy lại từ đầu mà không thay đổi bản đã lưu.",
            )}
          </Dialog.Description>
          <div className="flex flex-wrap items-center gap-2 py-2">
            <button
              type="button"
              className="rounded border px-3 py-1 text-sm"
              disabled={busy}
              onClick={() => {
                setError("");
                void fetchHistory();
              }}
            >
              {l("Refresh history", "Làm mới lịch sử")}
            </button>
            <Dialog.Close asChild>
              <button
                type="button"
                className="rounded border px-3 py-1 text-sm"
                disabled={busy}
              >
                {l("Close history", "Đóng lịch sử")}
              </button>
            </Dialog.Close>
          </div>
          {error && (
            <p role="alert" className="my-2 text-sm text-amber-300">
              {error}
            </p>
          )}
          {notice && (
            <output className="my-2 block text-sm text-green-300">
              {notice}
            </output>
          )}
          {selection && (
            <section
              aria-label={l(
                "Confirm revision retry",
                "Xác nhận chạy lại phiên bản",
              )}
              className="my-3 rounded border border-amber-600 bg-slate-900 p-3"
            >
              <h3 className="font-semibold">
                {l("Run the previous revision?", "Chạy phiên bản trước?")}
              </h3>
              <p className="my-2 text-sm">
                {l(
                  "Re-run the graph captured at",
                  "Chạy lại phiên bản đã lưu vào",
                )}{" "}
                <code>{selection.revision}</code>.{" "}
                {l(
                  "This will not use or change the current saved canvas.",
                  "Không sử dụng hoặc thay đổi workflow đang lưu.",
                )}
              </p>
              {!canConfirm && !busy && (
                <p className="text-sm text-amber-300">
                  {l(
                    "That run is no longer eligible. Refresh history and choose again.",
                    "Lượt này không còn đủ điều kiện chạy lại. Hãy làm mới lịch sử và chọn lại.",
                  )}
                </p>
              )}
              <div className="flex flex-wrap gap-2 pt-2">
                <button
                  type="button"
                  className="rounded border border-amber-600 px-3 py-1"
                  disabled={!canConfirm}
                  onClick={() => void start()}
                >
                  {busy
                    ? l("Checking…", "Đang kiểm tra…")
                    : l(
                        "Confirm previous revision retry",
                        "Xác nhận chạy lại phiên bản trước",
                      )}
                </button>
                <button
                  type="button"
                  className="rounded border px-3 py-1"
                  disabled={busy}
                  onClick={() => setSelection(undefined)}
                >
                  {l("Cancel retry", "Hủy chạy lại")}
                </button>
              </div>
            </section>
          )}
          {!history && !error && (
            <output className="text-sm">
              {l("Loading run history…", "Đang tải lịch sử chạy…")}
            </output>
          )}
          {history?.executions.length === 0 && (
            <p className="text-sm text-slate-400">
              {l("No recent runs.", "Chưa có lượt chạy gần đây.")}
            </p>
          )}
          <ul className="mt-2 space-y-2">
            {history?.executions.map((run) => {
              const availability = history.previous_revision_retries[run.id];
              const revision = readyRevision(history, run.id);
              return (
                <li
                  key={run.id}
                  className="rounded border border-slate-700 p-2 text-sm"
                >
                  <span className="font-medium capitalize">
                    {runStatus(run.status, locale)}
                  </span>
                  <time
                    className="ml-2 text-slate-400"
                    dateTime={run.started_at}
                  >
                    {new Date(run.started_at).toLocaleString(
                      locale === "vi" ? "vi-VN" : "en",
                    )}
                  </time>
                  <p className="mt-1 text-slate-300">
                    {retryStatus(availability, locale)}
                  </p>
                  {availability?.revision && (
                    <p className="text-xs text-slate-400">
                      {l("Captured revision:", "Phiên bản đã lưu:")}{" "}
                      <code>{availability.revision}</code>
                    </p>
                  )}
                  {revision && (
                    <button
                      type="button"
                      className="mt-2 rounded border px-2 py-1"
                      disabled={blocked || !!selection}
                      onClick={() => {
                        setError("");
                        setSelection({ executionId: run.id, revision });
                      }}
                    >
                      {l("Retry previous revision", "Chạy lại phiên bản trước")}
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
