import { type HttpPreviewResult, flowsApi } from "@/api/flows";
import { useFlowStore } from "@/stores/flowStore";
import { useUIStore } from "@/stores/uiStore";
import { HTTPError } from "ky";
import { useEffect, useRef, useState } from "react";
import { useParams } from "react-router-dom";
import {
  type HttpPreviewConfiguration,
  httpPreviewError,
  selectHttpPreview,
} from "./httpPreview";

interface PanelProps {
  nodeId: string;
  config: Record<string, unknown>;
}

export function HttpPreviewPanel({ nodeId, config }: PanelProps) {
  const { id } = useParams<{ id: string }>();
  const flowId = useFlowStore((s) => s.flowId);
  const dirty = useFlowStore((s) => s.dirty);
  const saving = useFlowStore((s) => s.saving);
  const loadError = useFlowStore((s) => s.loadError);
  const saved = Boolean(
    flowId && flowId === id && !dirty && !saving && !loadError,
  );
  const candidate = saved ? selectHttpPreview(config) : null;

  // Remount when a request's context changes. This clears confirmations and
  // results and aborts UI waits; it does not promise to undo a request sent.
  const scope = JSON.stringify([id, flowId, nodeId, saved, candidate]);
  return (
    <HttpPreviewAttempt
      key={scope}
      flowId={flowId}
      nodeId={nodeId}
      candidate={candidate}
      saved={saved}
    />
  );
}

function HttpPreviewAttempt({
  flowId,
  nodeId,
  candidate,
  saved,
}: {
  flowId: string | null;
  nodeId: string;
  candidate: HttpPreviewConfiguration | null;
  saved: boolean;
}) {
  const inFlight = useRef<AbortController | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<HttpPreviewResult | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => () => inFlight.current?.abort(), []);

  async function send() {
    if (!candidate || !flowId || !confirming || inFlight.current) return;
    // Recheck the live store as an edit/save can occur before React rerenders.
    const current = useFlowStore.getState();
    const currentUi = useUIStore.getState();
    const node = current.nodes.find((entry) => entry.id === nodeId);
    const currentCandidate = node
      ? selectHttpPreview(node.data.config ?? {})
      : null;
    if (
      current.dirty ||
      current.saving ||
      current.loadError ||
      current.flowId !== flowId ||
      !currentUi.configPanelOpen ||
      currentUi.selectedNodeId !== nodeId ||
      candidate.method !== currentCandidate?.method ||
      candidate.url !== currentCandidate?.url
    ) {
      return;
    }
    const controller = new AbortController();
    inFlight.current = controller;
    setConfirming(false);
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const response = await flowsApi.previewHttpNode(
        flowId,
        {
          node_id: nodeId,
          expected_url: candidate.url,
          expected_method: candidate.method,
          confirm: true,
        },
        controller.signal,
      );
      if (!controller.signal.aborted) setResult(response);
    } catch (e) {
      if (!controller.signal.aborted) {
        setError(
          httpPreviewError(
            e instanceof HTTPError ? e.response.status : undefined,
          ),
        );
      }
    } finally {
      if (!controller.signal.aborted) setBusy(false);
      if (inFlight.current === controller) inFlight.current = null;
    }
  }

  return (
    <section className="border border-slate-700 rounded-lg p-3 space-y-2">
      <h3 className="text-[10px] font-semibold text-slate-300 uppercase tracking-wider">
        Real HTTP check
      </h3>
      <p className="text-xs text-slate-400">
        Unlike Test / Mock, this sends one real request to a server-approved
        URL. It does not run the workflow or display response data.
      </p>
      {!saved ? (
        <p className="text-xs text-amber-300">
          Save this workflow before testing.
        </p>
      ) : !candidate ? (
        <p className="text-xs text-amber-300">
          Use a fixed HTTPS URL and GET or HEAD, without a query, headers,
          credentials, or pagination.
        </p>
      ) : confirming ? (
        <div className="space-y-2">
          <p className="text-xs text-slate-200">
            Send one {candidate.method} request to{" "}
            <span className="break-all font-mono">{candidate.origin}</span>{" "}
            using the saved URL?
          </p>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => void send()}
              className="px-2 py-1 rounded bg-sky-700 hover:bg-sky-600 text-white text-xs"
            >
              Send {candidate.method} request
            </button>
            <button
              type="button"
              onClick={() => setConfirming(false)}
              className="px-2 py-1 rounded bg-slate-800 hover:bg-slate-700 text-slate-200 text-xs"
            >
              Cancel
            </button>
          </div>
        </div>
      ) : (
        <button
          type="button"
          disabled={busy}
          onClick={() => setConfirming(true)}
          className="px-2 py-1 rounded bg-slate-800 hover:bg-slate-700 disabled:opacity-60 text-slate-200 text-xs"
        >
          {busy ? "Checking…" : "Review real request"}
        </button>
      )}
      {result && (
        <output className="block text-xs text-slate-200">
          Destination returned HTTP {result.status} in {result.elapsed_ms} ms.
        </output>
      )}
      {error && (
        <p role="alert" className="text-xs text-red-300">
          {error}
        </p>
      )}
    </section>
  );
}
