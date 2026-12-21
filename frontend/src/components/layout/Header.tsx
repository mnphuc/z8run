import { flowsApi } from "@/api/flows";
import { canPinRevision } from "@/features/editor/panels/retryReadiness";
import { editorStartAction } from "@/features/editor/toolbar/editorActions";
import { useEngineStore } from "@/hooks/useEngineSocket";
import { useLocale } from "@/i18n";
import { LocaleSwitch } from "@/i18n/LocaleSwitch";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import { useReactFlow } from "@xyflow/react";
import {
  Check,
  ChevronLeft,
  Globe,
  Loader2,
  Pencil,
  Play,
  Save,
  Square,
} from "lucide-react";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";
import { Link } from "react-router-dom";

type Notice =
  | "saveRequired"
  | "invalidCapture"
  | "actionChanged"
  | "missingRevision"
  | "captureSuccess"
  | "startError"
  | "stopError";

export function Header({
  captureRetryRevision = false,
  editorFlowId,
  onConsumePin,
  tools,
}: {
  captureRetryRevision?: boolean;
  editorFlowId?: string;
  onConsumePin?: () => void;
  tools?: ReactNode;
}) {
  const locale = useLocale();
  const l = (en: string, vi: string) => (locale === "vi" ? vi : en);
  const flowName = useFlowStore((s) => s.flowName);
  const flowId = useFlowStore((s) => s.flowId);
  const saving = useFlowStore((s) => s.saving);
  const dirty = useFlowStore((s) => s.dirty);
  const saveError = useFlowStore((s) => s.saveError);
  const loadError = useFlowStore((s) => s.loadError);
  const saveFlow = useFlowStore((s) => s.saveFlow);
  const setFlowName = useFlowStore((s) => s.setFlowName);
  const running = useEngineStore((s) => s.running);
  const deployed = useFlowStore((s) => s.deployed);
  const setDeployed = useFlowStore((s) => s.setDeployed);
  const canStop = running || deployed;
  const currentCanvas = !!flowId && (!editorFlowId || editorFlowId === flowId);
  const startAction = useFlowStore((s) =>
    editorStartAction(s.nodes, s.deployed, captureRetryRevision),
  );
  const wsConnected = useEngineStore((s) => s.connected);
  const reactFlow = useReactFlow();

  const [pending, setPending] = useState<"start" | "stop">();
  const [notice, setNotice] = useState<{ kind: Notice; detail?: string }>();
  const actionLock = useRef(false);
  const [editing, setEditing] = useState(false);
  const [editValue, setEditValue] = useState(flowName);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (editing) {
      inputRef.current?.focus();
      inputRef.current?.select();
    }
  }, [editing]);

  const handleSave = useCallback(() => {
    void saveFlow(reactFlow.getViewport());
  }, [reactFlow, saveFlow]);

  const commitRename = () => {
    const trimmed = editValue.trim();
    if (trimmed && trimmed !== flowName) setFlowName(trimmed);
    setEditing(false);
  };

  const start = async () => {
    if (!flowId || !currentCanvas || actionLock.current) return;
    actionLock.current = true;
    setPending("start");
    setNotice(undefined);
    try {
      const before = useFlowStore.getState();
      if (before.dirty) await saveFlow(reactFlow.getViewport());
      const state = useFlowStore.getState();
      if (state.flowId !== flowId) return;
      // Starting a stale saved graph after failure could publish or execute a
      // different graph than indicated by the action the user just chose.
      if (state.dirty || state.saving || state.saveError) {
        setNotice({ kind: "saveRequired" });
        return;
      }
      if (
        editorStartAction(state.nodes, state.deployed, captureRetryRevision) !==
        startAction
      ) {
        setNotice({ kind: "actionChanged" });
        return;
      }
      if (captureRetryRevision) {
        if (
          !canPinRevision(
            state.nodes.map((node) => node.data.type),
            state.deployed,
          )
        ) {
          setNotice({ kind: "invalidCapture" });
          return;
        }
        onConsumePin?.();
      }
      // Queue engine events until the response provides a fresh node map.
      useEngineStore.getState().setNodeMap({});
      const res = await flowsApi.start(flowId, captureRetryRevision);
      if (useFlowStore.getState().flowId !== flowId) return;
      if (captureRetryRevision) {
        setNotice({
          kind: res.retry_revision ? "captureSuccess" : "missingRevision",
        });
      }
      setDeployed(res.status === "deployed");
      if (res.node_map) useEngineStore.getState().setNodeMap(res.node_map);
      if (res.routes && res.routes.length > 0) {
        const port =
          window.location.port === "5173" ? "7700" : window.location.port;
        const base = `${window.location.protocol}//${window.location.hostname}${port ? `:${port}` : ""}`;
        const routeList = res.routes
          .map((r) => `  ${r.method} ${base}${r.path}`)
          .join("\n");
        useEngineStore.getState().addLog({
          type: "routes_registered",
          flow_id: flowId,
          routes: routeList,
        } as never);
      }
    } catch (err) {
      setNotice({
        kind: "startError",
        detail: (await extractErrorMessage(err, "")) || undefined,
      });
    } finally {
      actionLock.current = false;
      setPending(undefined);
    }
  };

  const stop = async () => {
    if (!flowId || !currentCanvas || actionLock.current) return;
    actionLock.current = true;
    setPending("stop");
    setNotice(undefined);
    try {
      await flowsApi.stop(flowId);
      if (useFlowStore.getState().flowId === flowId) setDeployed(false);
    } catch (err) {
      setNotice({
        kind: "stopError",
        detail: (await extractErrorMessage(err, "")) || undefined,
      });
    } finally {
      actionLock.current = false;
      setPending(undefined);
    }
  };

  const startLabel = {
    run: l("Run now", "Chạy ngay"),
    runPinned: l("Run with saved revision", "Chạy và giữ phiên bản"),
    publish: l("Publish webhook", "Xuất bản webhook"),
    republish: l("Republish webhook", "Cập nhật webhook"),
    unpublishAndRun: l("Unpublish and run", "Ngừng xuất bản rồi chạy"),
  }[startAction];
  const publishing = startAction === "publish" || startAction === "republish";
  const actionHint = publishing
    ? l(
        "Saves changes and publishes the current version. It will wait for a webhook request, not run now.",
        "Lưu thay đổi và xuất bản phiên bản hiện tại. Workflow sẽ chờ yêu cầu webhook, không chạy ngay.",
      )
    : startAction === "unpublishAndRun"
      ? l(
          "Saves the draft, takes the published webhook offline, then runs the workflow once.",
          "Lưu bản nháp, ngừng webhook đã xuất bản rồi chạy workflow một lần.",
        )
      : l(
          "Saves changes and runs the workflow once.",
          "Lưu thay đổi và chạy workflow một lần.",
        );
  const noticeText: Record<Notice, string> = {
    saveRequired: l(
      "The draft could not be saved. Nothing was started.",
      "Chưa lưu được bản nháp. Workflow chưa chạy hay xuất bản.",
    ),
    invalidCapture: l(
      "This workflow cannot keep a retry revision. Turn off that option to continue.",
      "Workflow này không thể giữ phiên bản để chạy lại. Hãy tắt tùy chọn đó để tiếp tục.",
    ),
    actionChanged: l(
      "The available action changed while saving. Check the button before trying again.",
      "Thao tác đã thay đổi trong lúc lưu. Hãy kiểm tra nút trước khi thử lại.",
    ),
    missingRevision: l(
      "The workflow started but no revision was returned. Check run history.",
      "Workflow đã bắt đầu nhưng không nhận được phiên bản. Hãy xem lịch sử chạy.",
    ),
    captureSuccess: l(
      "Revision stored. See run history.",
      "Đã giữ phiên bản. Xem lịch sử chạy.",
    ),
    startError: l(
      "Could not confirm the action. Check run history and webhook status before trying again.",
      "Chưa xác nhận được thao tác. Hãy xem lịch sử chạy và trạng thái webhook trước khi thử lại.",
    ),
    stopError: l(
      "Could not confirm that the workflow stopped.",
      "Chưa xác nhận được là workflow đã dừng.",
    ),
  };
  const button =
    "inline-flex min-h-9 items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium transition focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-sky-400 disabled:opacity-50";
  const status =
    "inline-flex items-center gap-1.5 rounded-full border border-slate-700 bg-slate-800/80 px-2 py-0.5 text-xs text-slate-200";

  return (
    <header className="shrink-0 space-y-2 border-b border-slate-700 bg-slate-900 px-3 py-2.5 sm:px-5">
      <div className="flex min-w-0 items-center gap-2">
        <Link
          to="/"
          aria-label={l("Back to workflows", "Về danh sách workflow")}
          title={l("Back to workflows", "Về danh sách workflow")}
          className="grid size-9 shrink-0 place-items-center rounded-lg border border-slate-700 text-slate-300 hover:bg-slate-700 focus-visible:outline focus-visible:outline-sky-400"
        >
          <ChevronLeft size={18} aria-hidden="true" />
        </Link>
        <div className="min-w-0 flex-1">
          {editing ? (
            <input
              ref={inputRef}
              aria-label={l("Workflow name", "Tên workflow")}
              value={editValue}
              onChange={(e) => setEditValue(e.target.value)}
              onBlur={commitRename}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitRename();
                if (e.key === "Escape") setEditing(false);
              }}
              className="w-full max-w-md rounded border border-sky-400 bg-slate-800 px-2 text-sm font-semibold text-white outline-none"
            />
          ) : (
            <h1 className="min-w-0">
              <button
                type="button"
                disabled={!currentCanvas}
                aria-label={
                  currentCanvas
                    ? `${l("Rename workflow", "Đổi tên workflow")}: ${flowName}`
                    : undefined
                }
                title={l("Rename workflow", "Đổi tên workflow")}
                className="inline-flex max-w-full items-center gap-2 rounded text-left text-sm font-semibold text-slate-100 hover:text-white focus-visible:outline focus-visible:outline-sky-400"
                onClick={() => {
                  setEditValue(flowName);
                  setEditing(true);
                }}
              >
                <span className="truncate">
                  {currentCanvas
                    ? flowName
                    : l("Loading workflow…", "Đang tải workflow…")}
                </span>
                {currentCanvas && (
                  <Pencil
                    size={12}
                    className="shrink-0 text-slate-400"
                    aria-hidden="true"
                  />
                )}
              </button>
            </h1>
          )}
        </div>
        <LocaleSwitch />
      </div>

      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className={status}>
          <span
            aria-hidden="true"
            className={`size-1.5 rounded-full ${wsConnected ? "bg-emerald-400" : "bg-rose-400"}`}
          />
          {wsConnected
            ? l("Live events connected", "Đã kết nối sự kiện")
            : l("Live events disconnected", "Mất kết nối sự kiện")}
        </span>
        {dirty && currentCanvas && (
          <span className={`${status} text-amber-200`}>
            {l("Unsaved changes", "Thay đổi chưa lưu")}
          </span>
        )}
        {deployed && currentCanvas && (
          <span
            className={`${status} border-emerald-900 text-emerald-200`}
            title={l(
              "The published version stays live when you edit or save a draft. Republish to update it.",
              "Bản đã xuất bản vẫn hoạt động khi bạn sửa hoặc lưu bản nháp. Hãy cập nhật webhook để áp dụng thay đổi.",
            )}
          >
            <Globe size={12} aria-hidden="true" />
            {l("Published webhook live", "Webhook đã xuất bản đang hoạt động")}
          </span>
        )}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-800 pt-2">
        <fieldset className="flex min-w-0 flex-wrap items-center gap-1.5">
          <legend className="sr-only">
            {l("Save and run", "Lưu và chạy")}
          </legend>
          <button
            type="button"
            onClick={handleSave}
            disabled={saving || !dirty || !currentCanvas || !!pending}
            title={l(
              "Saves the canvas without running it or updating a published webhook.",
              "Lưu workflow mà không chạy hay cập nhật webhook đã xuất bản.",
            )}
            className={`${button} border border-slate-600 bg-slate-800 text-slate-100 hover:bg-slate-700`}
          >
            {saving ? (
              <Loader2 size={14} className="animate-spin" aria-hidden="true" />
            ) : dirty ? (
              <Save size={14} aria-hidden="true" />
            ) : (
              <Check size={14} aria-hidden="true" />
            )}
            <span>
              {saving
                ? l("Saving…", "Đang lưu…")
                : dirty
                  ? l("Save draft", "Lưu bản nháp")
                  : l("Draft saved", "Đã lưu bản nháp")}
            </span>
          </button>
          <button
            type="button"
            disabled={running || saving || !!pending || !currentCanvas}
            title={actionHint}
            onClick={() => void start()}
            className={`${button} ${publishing ? "bg-sky-300 hover:bg-sky-200" : "bg-emerald-300 hover:bg-emerald-200"} text-slate-950`}
          >
            {running || pending === "start" ? (
              <Loader2 size={14} className="animate-spin" aria-hidden="true" />
            ) : publishing ? (
              <Globe size={14} aria-hidden="true" />
            ) : (
              <Play size={14} aria-hidden="true" />
            )}
            <span>
              {pending === "start"
                ? publishing
                  ? l("Publishing…", "Đang xuất bản…")
                  : l("Starting…", "Đang bắt đầu…")
                : running
                  ? l("Running…", "Đang chạy…")
                  : startLabel}
            </span>
          </button>
          {canStop && currentCanvas && (
            <button
              type="button"
              disabled={!!pending}
              title={
                deployed
                  ? l(
                      "Take published webhook routes offline",
                      "Ngừng các địa chỉ webhook đã xuất bản",
                    )
                  : undefined
              }
              onClick={() => void stop()}
              className={`${button} border border-rose-900 bg-rose-950/60 text-rose-200 hover:bg-rose-900/70`}
            >
              {pending === "stop" ? (
                <Loader2
                  size={14}
                  className="animate-spin"
                  aria-hidden="true"
                />
              ) : (
                <Square size={12} aria-hidden="true" />
              )}
              {pending === "stop"
                ? l("Stopping…", "Đang dừng…")
                : deployed
                  ? l("Unpublish", "Ngừng xuất bản")
                  : l("Stop run", "Dừng lượt chạy")}
            </button>
          )}
        </fieldset>
        {tools}
      </div>

      {(loadError || saveError || notice) && (
        <div className="space-y-1 break-words rounded-lg border border-slate-700 bg-slate-950/70 px-2.5 py-1.5 text-xs">
          {loadError && (
            <p role="alert" className="text-rose-300">
              {l("Could not load workflow:", "Không tải được workflow:")}{" "}
              {loadError}
            </p>
          )}
          {saveError && (
            <p role="alert" className="text-rose-300">
              {l("Could not save draft:", "Không lưu được bản nháp:")}{" "}
              {saveError}
            </p>
          )}
          {notice &&
            (notice.kind === "captureSuccess" ? (
              <output className="block text-emerald-300">
                {noticeText[notice.kind]}
              </output>
            ) : (
              <p role="alert" className="text-amber-200">
                {noticeText[notice.kind]} {notice.detail}
              </p>
            ))}
        </div>
      )}
    </header>
  );
}
