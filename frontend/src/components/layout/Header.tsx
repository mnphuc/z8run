import { flowsApi } from "@/api/flows";
import { canPinRevision } from "@/features/editor/panels/retryReadiness";
import { useEngineStore } from "@/hooks/useEngineSocket";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import { useReactFlow } from "@xyflow/react";
import {
  AlertTriangle,
  Check,
  ChevronLeft,
  Loader2,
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

export function Header({
  captureRetryRevision = false,
  editorFlowId,
  draftAction,
  runOptions,
  onConsumePin,
}: {
  captureRetryRevision?: boolean;
  editorFlowId?: string;
  draftAction?: ReactNode;
  runOptions?: ReactNode;
  onConsumePin?: () => void;
}) {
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
  // A deployed hook flow is idle between requests, so it must be stoppable
  // even when nothing is executing right now.
  const canStop = running || deployed;
  const currentCanvas = !!flowId && (!editorFlowId || editorFlowId === flowId);
  const wsConnected = useEngineStore((s) => s.connected);
  const reactFlow = useReactFlow();

  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState("");
  const [startNotice, setStartNotice] = useState("");
  const startLock = useRef(false);
  const [editing, setEditing] = useState(false);
  const [editValue, setEditValue] = useState(flowName);
  const inputRef = useRef<HTMLInputElement>(null);
  const renameRef = useRef<HTMLButtonElement>(null);
  const restoreRenameFocus = useRef(false);
  const cancelledRename = useRef(false);

  useEffect(() => {
    if (editing && inputRef.current) {
      inputRef.current.focus();
      inputRef.current.select();
    } else if (restoreRenameFocus.current) {
      renameRef.current?.focus();
      restoreRenameFocus.current = false;
    }
  }, [editing]);

  const handleSave = useCallback(() => {
    const viewport = reactFlow.getViewport();
    saveFlow(viewport);
  }, [reactFlow, saveFlow]);

  const commitRename = () => {
    const trimmed = editValue.trim();
    if (!cancelledRename.current && trimmed && trimmed !== flowName) {
      setFlowName(trimmed);
    }
    setEditing(false);
  };

  return (
    <header className="shrink-0 border-b border-slate-700 bg-slate-900">
      {/* Left: nav + flow name */}
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
        <Link
          to="/"
          aria-label="Back to workflows"
          className="p-1 hover:bg-slate-700 rounded transition-colors"
        >
          <ChevronLeft size={18} className="text-slate-400" />
        </Link>
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <div
            aria-hidden="true"
            className="h-5 w-5 shrink-0 rounded bg-z8-600 flex items-center justify-center"
          >
            <span className="text-[8px] font-bold text-white">z8</span>
          </div>
          {editing ? (
            <input
              ref={inputRef}
              aria-label="Workflow name"
              value={editValue}
              onChange={(e) => setEditValue(e.target.value)}
              onBlur={commitRename}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  restoreRenameFocus.current = true;
                  commitRename();
                }
                if (e.key === "Escape") {
                  cancelledRename.current = true;
                  restoreRenameFocus.current = true;
                  setEditValue(flowName);
                  setEditing(false);
                }
              }}
              className="text-sm font-medium text-slate-200 bg-slate-800 border border-slate-600
                rounded px-2 py-0.5 outline-none focus:border-z8-500 w-48 max-w-full min-w-0"
            />
          ) : (
            <button
              type="button"
              ref={renameRef}
              aria-label={`Rename workflow: ${flowName}`}
              className="min-w-0 truncate text-sm font-medium text-slate-200 cursor-pointer hover:text-white
                px-2 py-0.5 rounded hover:bg-slate-800 transition-colors"
              onClick={() => {
                cancelledRename.current = false;
                setEditValue(flowName);
                setEditing(true);
              }}
              title={flowName}
            >
              {flowName}
            </button>
          )}
          {dirty && (
            <span className="shrink-0 text-[10px] text-amber-400">
              (unsaved)
            </span>
          )}
        </div>

        {/* Connection status */}
        <div className="flex shrink-0 items-center gap-1.5">
          <div
            className={`w-1.5 h-1.5 rounded-full ${wsConnected ? "bg-green-500" : "bg-red-500"}`}
          />
          <span className="text-[10px] text-slate-500">
            {wsConnected ? "Connected" : "Disconnected"}
          </span>
        </div>

        {deployed && (
          <span
            className="ml-2 px-1.5 py-0.5 text-[10px] font-medium rounded bg-green-900/40 text-green-400 border border-green-800"
            title="Public hooks are live. Stop to take them offline."
          >
            Webhooks live
          </span>
        )}
      </div>

      <div className="flex flex-wrap items-start gap-x-4 gap-y-2 border-t border-slate-800 px-3 py-2">
        {loadError && (
          <div
            role="alert"
            className="flex items-center gap-1.5 max-w-xs px-2 py-1 text-xs text-red-300
              bg-red-900/20 border border-red-700 rounded-md"
            title={loadError}
          >
            <AlertTriangle
              size={14}
              className="text-red-400 flex-shrink-0"
              aria-hidden="true"
            />
            <span className="truncate">Load failed: {loadError}</span>
          </div>
        )}
        {saveError && (
          <div
            role="alert"
            className="flex items-center gap-1.5 max-w-xs px-2 py-1 text-xs text-red-300
              bg-red-900/20 border border-red-700 rounded-md"
            title={saveError}
          >
            <AlertTriangle
              size={14}
              className="text-red-400 flex-shrink-0"
              aria-hidden="true"
            />
            <span className="truncate">Save failed: {saveError}</span>
          </div>
        )}
        <section aria-label="Workflow draft" className="min-w-0">
          <h2 className="mb-1 text-xs font-medium text-slate-400">
            Edit draft
          </h2>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={handleSave}
              disabled={saving || !dirty}
              className={`flex items-center gap-1.5 px-3 py-1.5 text-xs rounded-md transition-colors ${
                dirty
                  ? "text-white bg-blue-600 hover:bg-blue-700"
                  : "text-slate-500 hover:bg-slate-700"
              } ${saving ? "opacity-60 cursor-wait" : ""}`}
            >
              {saving ? (
                <Loader2 size={14} className="animate-spin" />
              ) : !dirty ? (
                <Check size={14} />
              ) : (
                <Save size={14} />
              )}
              <span>
                {saving ? "Saving..." : dirty ? "Save draft" : "Draft saved"}
              </span>
            </button>
            {draftAction}
          </div>
          <p className="mt-1 text-xs text-slate-400">
            Save changes without starting the workflow.
          </p>
        </section>
        <section
          aria-label="Run or publish workflow"
          className="min-w-0 flex-1 basis-64"
        >
          <h2 className="mb-1 text-xs font-medium text-slate-400">
            Run or publish
          </h2>
          <div className="flex flex-wrap items-center gap-2">
            {startError && (
              <span
                role="alert"
                title={startError}
                className="max-w-xs truncate text-xs text-amber-300"
              >
                {startError}
              </span>
            )}
            {startNotice && (
              <output className="text-xs text-green-300">{startNotice}</output>
            )}
            <button
              type="button"
              disabled={running || starting || !currentCanvas}
              aria-describedby="workflow-start-help"
              onClick={async () => {
                if (!flowId || !currentCanvas || startLock.current) return;
                startLock.current = true;
                setStarting(true);
                setStartError("");
                setStartNotice("");
                try {
                  if (dirty) await saveFlow(reactFlow.getViewport());
                  const state = useFlowStore.getState();
                  if (state.flowId !== flowId) return;
                  if (captureRetryRevision) {
                    if (state.dirty || state.saving || state.saveError) {
                      throw new Error(
                        "Save this workflow before starting with revision capture.",
                      );
                    }
                    if (
                      !canPinRevision(
                        state.nodes.map((node) => node.data.type),
                        state.deployed,
                      )
                    ) {
                      throw new Error(
                        "This canvas cannot pin a retry revision. Turn off capture to start the workflow normally.",
                      );
                    }
                    onConsumePin?.();
                  }
                  // Clear old mapping so new events get queued until fresh map arrives
                  useEngineStore.getState().setNodeMap({});
                  const res = await flowsApi.start(
                    flowId,
                    captureRetryRevision,
                  );
                  if (useFlowStore.getState().flowId !== flowId) return;
                  if (captureRetryRevision) {
                    if (!res.retry_revision) {
                      setStartError(
                        "The start was returned without a captured revision. Check run history.",
                      );
                    } else {
                      setStartNotice("Revision captured. See run history.");
                    }
                  }
                  // Hook flows stay live after deploy; run-once flows don't.
                  setDeployed(res.status === "deployed");
                  if (res.node_map) {
                    useEngineStore.getState().setNodeMap(res.node_map);
                  }
                  // Log registered routes for visibility
                  if (res.routes && res.routes.length > 0) {
                    const port =
                      window.location.port === "5173"
                        ? "7700"
                        : window.location.port;
                    const base = `${window.location.protocol}//${window.location.hostname}:${port}`;
                    const routeList = res.routes
                      .map(
                        (r: { method: string; path: string }) =>
                          `  ${r.method} ${base}${r.path}`,
                      )
                      .join("\n");
                    useEngineStore.getState().addLog({
                      type: "routes_registered",
                      flow_id: flowId,
                      routes: routeList,
                    } as never);
                  }
                } catch (err) {
                  setStartError(
                    await extractErrorMessage(
                      err,
                      "Could not confirm the workflow start. Check run history.",
                    ),
                  );
                } finally {
                  startLock.current = false;
                  setStarting(false);
                }
              }}
              className={`flex items-center gap-1.5 px-3 py-1.5 text-xs rounded-md transition-colors ${
                running
                  ? "bg-green-800 text-green-300 cursor-wait"
                  : "bg-green-600 hover:bg-green-700 text-white"
              }`}
            >
              {running ? (
                <Loader2 size={14} className="animate-spin" />
              ) : (
                <Play size={14} />
              )}
              <span>
                {running || starting
                  ? "Running..."
                  : captureRetryRevision
                    ? "Start with pinned revision"
                    : "Start workflow"}
              </span>
            </button>
            <button
              type="button"
              disabled={!canStop || !flowId}
              title={
                deployed ? "Stop and take the public hooks offline" : undefined
              }
              onClick={async () => {
                if (!flowId) return;
                try {
                  await flowsApi.stop(flowId);
                  setDeployed(false);
                } catch (err) {
                  console.error("Stop failed:", err);
                }
              }}
              className={`flex items-center gap-1.5 px-3 py-1.5 text-xs rounded-md transition-colors ${
                canStop
                  ? "text-red-300 hover:bg-red-900/30"
                  : "text-slate-600 cursor-not-allowed"
              }`}
            >
              <Square size={14} />
              <span>{deployed ? "Stop webhooks" : "Stop"}</span>
            </button>
            {runOptions}
          </div>
          <p id="workflow-start-help" className="mt-1 text-xs text-slate-400">
            Start runs this workflow once or publishes live URLs if it has
            webhook triggers.
          </p>
        </section>
      </div>
    </header>
  );
}
