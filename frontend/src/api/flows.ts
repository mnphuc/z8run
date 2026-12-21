import {
  assertCreatedFlow,
  assertFlowDetail,
  assertFlowList,
  assertStartResponse,
} from "@/lib/validation";
import type { CreateFlowRequest } from "@/types/flow";
import { api } from "./client";

export interface SaveFlowRequest {
  name?: string;
  description?: string;
  canvas_nodes: unknown[];
  canvas_edges: unknown[];
  viewport: { x: number; y: number; zoom: number };
}

export interface HttpPreviewResult {
  status: number;
  elapsed_ms: number;
}

function assertHttpPreview(value: unknown): HttpPreviewResult {
  if (typeof value !== "object" || value === null) {
    throw new Error("Invalid HTTP check result");
  }
  const { status, elapsed_ms } = value as Record<string, unknown>;
  if (
    typeof status !== "number" ||
    !Number.isInteger(status) ||
    status < 100 ||
    status > 599 ||
    typeof elapsed_ms !== "number" ||
    !Number.isSafeInteger(elapsed_ms) ||
    elapsed_ms < 0
  ) {
    throw new Error("Invalid HTTP check result");
  }
  return { status, elapsed_ms };
}

export const flowsApi = {
  list: () => api.get("flows").json<unknown>().then(assertFlowList),

  // Validate at the boundary: the editor casts canvas_nodes/canvas_edges to
  // arrays and maps over them, so a malformed shape must fail fast here.
  get: (id: string) =>
    api.get(`flows/${id}`).json<unknown>().then(assertFlowDetail),

  create: (data: CreateFlowRequest) =>
    api.post("flows", { json: data }).json<unknown>().then(assertCreatedFlow),

  update: (id: string, data: SaveFlowRequest) =>
    api
      .put(`flows/${id}`, { json: data })
      .json<{ id: string; updated_at: string }>(),

  delete: (id: string) => api.delete(`flows/${id}`).json<{ deleted: string }>(),

  start: (id: string, captureRetryRevision = false) =>
    api
      .post(`flows/${id}/start`, {
        ...(captureRetryRevision
          ? { searchParams: { capture_retry_revision: "true" } }
          : {}),
        retry: 0,
      })
      .json<unknown>()
      .then(assertStartResponse),

  previewHttpNode: (
    id: string,
    payload: {
      node_id: string;
      expected_url: string;
      expected_method: "GET" | "HEAD";
      confirm: true;
    },
    signal: AbortSignal,
  ) =>
    api
      .post(`flows/${encodeURIComponent(id)}/http-preview`, {
        json: payload,
        signal,
        retry: 0,
      })
      .json<unknown>()
      .then(assertHttpPreview),

  stop: (id: string) =>
    api.post(`flows/${id}/stop`).json<{ flow_id: string; status: string }>(),

  export: (id: string) =>
    api
      .get(`flows/${id}/export`)
      .json<{ z8run_version: string; export_format: number; flow: unknown }>(),

  import: (data: unknown) =>
    api
      .post("flows/import", { json: data })
      .json<unknown>()
      .then(assertCreatedFlow),
};
