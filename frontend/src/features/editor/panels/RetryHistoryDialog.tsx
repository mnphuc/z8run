import { type RunHistory, retriesApi } from "@/api/retries";
import { useEngineStore } from "@/hooks/useEngineSocket";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import * as Dialog from "@radix-ui/react-dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { canPinRevision, readyRevision, retryStatus } from "./retryReadiness";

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
      className="flex items-center gap-2 text-xs text-slate-300"
      title="Opt in for one manual run. Stores only an eligible local graph, not runtime data or credentials."
    >
      <input
        type="checkbox"
        aria-label="Keep revision for next run"
        checked={checked}
        disabled={!eligible && !checked}
        onChange={(event) => onChange(event.target.checked)}
      />
      Keep revision for next run
      {!eligible && checked && (
        <span className="text-amber-300">
          Turn off to deploy this canvas normally.
        </span>
      )}
    </label>
  );
}

export function RetryHistoryDialog({ flowId }: { flowId: string }) {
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
        "Could not load run history.",
      );
      if (id === requests.current) {
        setHistory(undefined);
        setError(message);
      }
      return undefined;
    }
  }, [flowId]);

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
            "This previous revision is no longer available to retry. Run history was refreshed.",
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
        "Previous revision started. The current canvas was not changed.",
      );
      setSelection(undefined);
      await fetchHistory();
    } catch (cause) {
      const response = (cause as { response?: Response })?.response;
      const message = await extractErrorMessage(
        cause,
        "Could not confirm that the previous revision started.",
      );
      setSelection(undefined);
      const refreshed = await fetchHistory();
      if (response?.status === 409 || response?.status === 404) {
        setError(
          refreshed
            ? `${message} Check the refreshed run history before trying again.`
            : `${message} History could not refresh; try Refresh history first.`,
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
          className="rounded border px-3 py-1 text-sm"
        >
          Run history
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
            Workflow run history
          </Dialog.Title>
          <Dialog.Description className="my-2 text-sm text-slate-300">
            Only retained revisions of opted-in, input-free failures can run
            again. A retry starts from the beginning without changing the saved
            canvas.
          </Dialog.Description>
          <div className="flex items-center gap-2 py-2">
            <button
              type="button"
              className="rounded border px-3 py-1 text-sm"
              disabled={busy}
              onClick={() => {
                setError("");
                void fetchHistory();
              }}
            >
              Refresh history
            </button>
            <Dialog.Close asChild>
              <button
                type="button"
                className="rounded border px-3 py-1 text-sm"
                disabled={busy}
              >
                Close history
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
              aria-label="Confirm revision retry"
              className="my-3 rounded border border-amber-600 bg-slate-900 p-3"
            >
              <h3 className="font-semibold">Run the previous revision?</h3>
              <p className="my-2 text-sm">
                Re-run the graph captured at <code>{selection.revision}</code>.
                This will not use or change today’s saved canvas.
              </p>
              {!canConfirm && !busy && (
                <p className="text-sm text-amber-300">
                  That run is no longer eligible. Refresh history and choose
                  again.
                </p>
              )}
              <div className="flex gap-2 pt-2">
                <button
                  type="button"
                  className="rounded border border-amber-600 px-3 py-1"
                  disabled={!canConfirm}
                  onClick={() => void start()}
                >
                  {busy ? "Checking…" : "Confirm previous revision retry"}
                </button>
                <button
                  type="button"
                  className="rounded border px-3 py-1"
                  disabled={busy}
                  onClick={() => setSelection(undefined)}
                >
                  Cancel retry
                </button>
              </div>
            </section>
          )}
          {!history && !error && (
            <output className="text-sm">Loading run history…</output>
          )}
          {history?.executions.length === 0 && (
            <p className="text-sm text-slate-400">No recent runs.</p>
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
                  <span className="font-medium capitalize">{run.status}</span>
                  <time
                    className="ml-2 text-slate-400"
                    dateTime={run.started_at}
                  >
                    {new Date(run.started_at).toLocaleString()}
                  </time>
                  <p className="mt-1 text-slate-300">
                    {retryStatus(availability)}
                  </p>
                  {availability?.revision && (
                    <p className="text-xs text-slate-400">
                      Captured revision: <code>{availability.revision}</code>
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
                      Retry previous revision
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
