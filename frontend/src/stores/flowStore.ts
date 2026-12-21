import { type SaveFlowRequest, flowsApi } from "@/api/flows";
import type { NodeStatus, PortDefinition, Z8NodeData } from "@/types/flow";
import {
  type Connection,
  type Edge,
  type EdgeChange,
  type Node,
  type NodeChange,
  type XYPosition,
  addEdge,
  applyEdgeChanges,
  applyNodeChanges,
} from "@xyflow/react";
import { create } from "zustand";

export interface NextNodeOrigin {
  flowId: string;
  nodeId: string;
  portId: string;
}

export function canConnectPorts(
  source: PortDefinition,
  target: PortDefinition,
) {
  return (
    source.type === "any" ||
    target.type === "any" ||
    source.type === target.type
  );
}

interface FlowState {
  // Current flow metadata
  flowId: string | null;
  flowName: string;
  saving: boolean;
  dirty: boolean;
  saveError: string | null;
  loadError: string | null;
  /** True while the flow's public hooks are live on the server. */
  deployed: boolean;

  // React Flow state
  nodes: Node<Z8NodeData>[];
  edges: Edge[];

  // Actions
  setFlow: (
    id: string,
    name: string,
    nodes: Node<Z8NodeData>[],
    edges: Edge[],
  ) => void;
  onNodesChange: (changes: NodeChange<Node<Z8NodeData>>[]) => void;
  onEdgesChange: (changes: EdgeChange[]) => void;
  onConnect: (connection: Connection) => void;
  addNode: (type: string, data: Z8NodeData, position: XYPosition) => void;
  addFollowingNode: (origin: NextNodeOrigin, data: Z8NodeData) => string | null;
  updateNodeData: (id: string, data: Partial<Z8NodeData>) => void;
  setNodeStatus: (id: string, status: NodeStatus) => void;
  resetAllNodeStatus: () => void;
  setFlowName: (name: string) => void;
  setLoadError: (message: string | null) => void;
  setDeployed: (deployed: boolean) => void;
  removeSelected: () => void;
  clear: () => void;
  saveFlow: (viewport: { x: number; y: number; zoom: number }) => Promise<void>;
}

let nodeIdCounter = 0;

export const useFlowStore = create<FlowState>((set, get) => ({
  flowId: null,
  flowName: "Untitled Flow",
  saving: false,
  dirty: false,
  saveError: null,
  loadError: null,
  deployed: false,
  nodes: [],
  edges: [],

  setFlow: (id, name, nodes, edges) =>
    set({
      flowId: id,
      flowName: name,
      nodes,
      edges,
      dirty: false,
      saveError: null,
      loadError: null,
    }),

  // React Flow reports measurements and selection as changes too (e.g. on
  // mount); only real edits should mark the flow as unsaved.
  onNodesChange: (changes) =>
    set({
      nodes: applyNodeChanges(changes, get().nodes),
      dirty:
        get().dirty ||
        changes.some((c) => c.type !== "dimensions" && c.type !== "select"),
    }),

  onEdgesChange: (changes) =>
    set({
      edges: applyEdgeChanges(changes, get().edges),
      dirty: get().dirty || changes.some((c) => c.type !== "select"),
    }),

  onConnect: (connection) =>
    set({
      edges: addEdge({ ...connection, animated: true }, get().edges),
      dirty: true,
    }),

  addNode: (_type, data, position) => {
    nodeIdCounter++;
    const id = `node_${Date.now()}_${nodeIdCounter}`;
    const newNode: Node<Z8NodeData> = {
      id,
      type: "z8node",
      position,
      data,
    };
    set({ nodes: [...get().nodes, newNode], dirty: true });
  },

  addFollowingNode: (origin, data) => {
    const state = get();
    if (state.flowId !== origin.flowId || state.loadError) return null;
    const source = state.nodes.find((n) => n.id === origin.nodeId);
    const output = source?.data.outputs?.find((p) => p.id === origin.portId);
    const target = data.inputs[0];
    if (
      !source ||
      !output ||
      data.inputs.length !== 1 ||
      !target ||
      !canConnectPorts(output, target)
    )
      return null;
    const id = `node_${Date.now()}_${++nodeIdCounter}`;
    const x =
      source.position.x + Math.max(240, (source.measured?.width ?? 180) + 80);
    let y = source.position.y;
    // Avoid placing an automatically connected node on top of another.
    while (
      state.nodes.some(
        (n) =>
          Math.abs(n.position.x - x) < 210 && Math.abs(n.position.y - y) < 135,
      )
    ) {
      y += 160;
    }
    set({
      nodes: [...state.nodes, { id, type: "z8node", position: { x, y }, data }],
      edges: addEdge(
        {
          source: source.id,
          sourceHandle: output.id,
          target: id,
          targetHandle: target.id,
          animated: true,
        },
        state.edges,
      ),
      dirty: true,
    });
    return id;
  },

  setFlowName: (name) => set({ flowName: name, dirty: true }),

  setLoadError: (message) => set({ loadError: message }),

  setDeployed: (deployed) => set({ deployed }),

  updateNodeData: (id, data) =>
    set({
      nodes: get().nodes.map((node) =>
        node.id === id ? { ...node, data: { ...node.data, ...data } } : node,
      ),
      dirty: true,
    }),

  setNodeStatus: (id, status: NodeStatus) =>
    set({
      nodes: get().nodes.map((node) =>
        node.id === id ? { ...node, data: { ...node.data, status } } : node,
      ),
    }),

  resetAllNodeStatus: () =>
    set({
      nodes: get().nodes.map((node) => ({
        ...node,
        data: { ...node.data, status: "idle" as NodeStatus },
      })),
    }),

  removeSelected: () =>
    set({
      nodes: get().nodes.filter((n) => !n.selected),
      edges: get().edges.filter((e) => !e.selected),
      dirty: true,
    }),

  clear: () =>
    set({
      flowId: null,
      flowName: "Untitled Flow",
      nodes: [],
      edges: [],
      dirty: false,
      deployed: false,
      saveError: null,
      loadError: null,
    }),

  saveFlow: async (viewport) => {
    const { flowId, flowName, nodes, edges } = get();
    if (!flowId) return;

    set({ saving: true, saveError: null });
    try {
      const payload: SaveFlowRequest = {
        name: flowName,
        canvas_nodes: nodes,
        canvas_edges: edges,
        viewport,
      };
      await flowsApi.update(flowId, payload);
      set({ dirty: false });
    } catch (err) {
      // Keep the flow marked dirty so the user knows it is not saved,
      // and surface the failure via saveError for the UI to display.
      console.error("Save failed:", err);
      const message =
        err instanceof Error ? err.message : "Failed to save flow";
      set({ dirty: true, saveError: message });
    } finally {
      set({ saving: false });
    }
  },
}));
