import { flowsApi } from "@/api/flows";
import { Header } from "@/components/layout/Header";
import { useEngineSocket } from "@/hooks/useEngineSocket";
import { useLocale } from "@/i18n";
import { useFlowStore } from "@/stores/flowStore";
import { findNodeDefinition, usePluginStore } from "@/stores/pluginStore";
import { useUIStore } from "@/stores/uiStore";
import type { Z8NodeData } from "@/types/flow";
import {
  type Edge,
  type Node,
  ReactFlowProvider,
  useReactFlow,
} from "@xyflow/react";
import { PanelLeft } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useParams } from "react-router-dom";
import { FlowCanvas } from "./canvas/FlowCanvas";
import { ConfigPanel } from "./panels/ConfigPanel";
import { DraftDialog } from "./panels/DraftDialog";
import { ExecutionLog } from "./panels/ExecutionLog";
import { PinNextRun, RetryHistoryDialog } from "./panels/RetryHistoryDialog";
import { NodePalette } from "./toolbar/NodePalette";

/** Inner component that has access to ReactFlow context for Ctrl+S */
function EditorInner() {
  const { id } = useParams<{ id: string }>();
  const locale = useLocale();
  const [pinFor, setPinFor] = useState<string>();
  const captureRetryRevision = id !== undefined && pinFor === id;
  const setFlow = useFlowStore((s) => s.setFlow);
  const setLoadError = useFlowStore((s) => s.setLoadError);
  const saveFlow = useFlowStore((s) => s.saveFlow);
  const toggleSidebar = useUIStore((s) => s.toggleSidebar);
  const sidebarOpen = useUIStore((s) => s.sidebarOpen);
  const nextNodeOrigin = useUIStore((s) => s.nextNodeOrigin);
  const clearNextNode = useUIStore((s) => s.clearNextNode);
  useEffect(() => {
    if (nextNodeOrigin && nextNodeOrigin.flowId !== id) clearNextNode();
  }, [id, nextNodeOrigin, clearNextNode]);
  const reactFlow = useReactFlow();

  // Load flow from backend (including saved canvas state). Plugin nodes are
  // loaded first so saved plugin nodes can be enriched like built-ins.
  // Enrich nodes with inputs/outputs from the node definitions if missing
  useEffect(() => {
    if (!id) return;
    usePluginStore
      .getState()
      .load()
      .then(() => flowsApi.get(id))
      .then((flow) => {
        const rawNodes = (flow.canvas_nodes ?? []) as Node<Z8NodeData>[];
        const nodes = rawNodes.map((node) => {
          const data = node.data;
          const nodeType =
            data.type ?? ((data as Record<string, unknown>).nodeType as string);
          if (nodeType === "ai-agent") {
            const def = findNodeDefinition(nodeType);
            if (def) {
              const previous = Array.isArray(data.outputs) ? data.outputs : [];
              const outputs = [
                ...def.outputs,
                ...previous.filter(
                  (port) =>
                    !def.outputs.some((expected) => expected.id === port.id),
                ),
              ];
              return {
                ...node,
                data: {
                  ...data,
                  inputs: data.inputs?.length ? data.inputs : def.inputs,
                  outputs,
                  category: data.category ?? def.category,
                  icon: data.icon ?? def.icon,
                },
              };
            }
          }
          // If inputs/outputs are missing, look them up from the definitions
          if (nodeType && (!data.inputs?.length || !data.outputs?.length)) {
            const def = findNodeDefinition(nodeType);
            if (def) {
              return {
                ...node,
                data: {
                  ...data,
                  inputs: data.inputs?.length ? data.inputs : def.inputs,
                  outputs: data.outputs?.length ? data.outputs : def.outputs,
                  category: data.category ?? def.category,
                  icon: data.icon ?? def.icon,
                },
              };
            }
          }
          return node;
        });
        const edges = (flow.canvas_edges ?? []) as Edge[];
        setFlow(flow.id, flow.name, nodes, edges);
        useFlowStore.getState().setDeployed(flow.deployed === true);
      })
      .catch((err: unknown) => {
        // A malformed flow response (e.g. failed runtime validation) or a
        // network failure lands here. Log it and surface via loadError instead
        // of leaving the editor silently stuck on an empty canvas.
        console.error("Failed to load flow:", err);
        const message =
          err instanceof Error ? err.message : "Failed to load flow";
        setLoadError(message);
      });
  }, [id, setFlow, setLoadError]);

  // Ctrl+S / Cmd+S keyboard shortcut
  const handleKeyDown = useCallback(
    (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "s") {
        e.preventDefault();
        const { dirty } = useFlowStore.getState();
        if (dirty) {
          saveFlow(reactFlow.getViewport());
        }
      }
    },
    [saveFlow, reactFlow],
  );

  useEffect(() => {
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleKeyDown]);

  // Connect to WebSocket for engine events
  useEngineSocket();

  return (
    <div className="flex h-dvh flex-col">
      <Header
        key={id}
        editorFlowId={id}
        captureRetryRevision={captureRetryRevision}
        onConsumePin={() => setPinFor(undefined)}
        tools={
          id && (
            <fieldset className="flex min-w-0 flex-wrap items-center gap-1.5">
              <legend className="sr-only">
                {locale === "vi" ? "Công cụ workflow" : "Workflow tools"}
              </legend>
              <button
                type="button"
                aria-expanded={sidebarOpen}
                aria-controls={sidebarOpen ? "node-library" : undefined}
                onClick={toggleSidebar}
                className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border border-slate-700 px-2.5 text-xs font-medium text-slate-200 hover:bg-slate-800 focus-visible:outline focus-visible:outline-z8-400"
              >
                <PanelLeft size={15} aria-hidden="true" />
                {locale === "vi" ? "Kho node" : "Node library"}
              </button>
              <RetryHistoryDialog key={`history-${id}`} flowId={id} />
              <DraftDialog key={id} flowId={id} />
              <PinNextRun
                flowId={id}
                checked={captureRetryRevision}
                onChange={(checked) => setPinFor(checked ? id : undefined)}
              />
            </fieldset>
          )
        }
      />
      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        {sidebarOpen && (
          <NodePalette
            key={nextNodeOrigin ? JSON.stringify(nextNodeOrigin) : "library"}
          />
        )}
        <div className="flex min-w-0 flex-1 flex-col">
          <FlowCanvas />
          <ExecutionLog />
        </div>
        <ConfigPanel />
      </div>
    </div>
  );
}

export function EditorPage() {
  return (
    <ReactFlowProvider>
      <EditorInner />
    </ReactFlowProvider>
  );
}
