import { useEngineStore } from "@/hooks/useEngineSocket";
import type { EngineEvent, NodeInfo } from "@/hooks/useEngineSocket";
import { type Locale, languageTag, useLocale } from "@/i18n";
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Globe,
  MessageSquare,
  Play,
  SkipForward,
  Trash2,
  XCircle,
  Zap,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

type ResolveFn = (id: string) => NodeInfo | undefined;

interface EventDisplay {
  icon: React.ComponentType<{ size?: number; className?: string }>;
  color: string;
  label: string;
  detail: (event: EngineEvent, resolve: ResolveFn) => string;
}

/** Extract payload data from an event (if any). */
function getEventPayload(event: EngineEvent): unknown | undefined {
  if (event.type === "node_completed" && event.output != null)
    return event.output;
  if (event.type === "message_sent" && event.payload != null)
    return event.payload;
  return undefined;
}

/** Format a JSON value as a compact preview string (single line, max ~120 chars). */
function formatPreview(value: unknown): string {
  if (value == null) return "";
  try {
    const s = JSON.stringify(value);
    return s.length > 120 ? `${s.substring(0, 117)}...` : s;
  } catch {
    return String(value);
  }
}

const EVENT_CONFIG: Record<string, EventDisplay> = {
  routes_registered: {
    icon: Globe,
    color: "text-purple-400",
    label: "ROUTES",
    detail: (e, _r) => {
      const routes = (e as unknown as Record<string, unknown>).routes as
        | string
        | undefined;
      return routes
        ? `Registered endpoints:\n${routes}`
        : "No routes registered";
    },
  },
  flow_started: {
    icon: Play,
    color: "text-blue-400",
    label: "FLOW START",
    detail: (_e, _r) => "Flow execution started",
  },
  flow_completed: {
    icon: CheckCircle2,
    color: "text-green-400",
    label: "FLOW DONE",
    detail: (e, _r) =>
      `Flow completed successfully${e.duration_ms != null ? ` in ${e.duration_ms}ms` : ""}`,
  },
  flow_error: {
    icon: XCircle,
    color: "text-red-400",
    label: "FLOW ERROR",
    detail: (e, _r) => `Flow failed: ${e.error ?? "Unknown error"}`,
  },
  flow_stopped: {
    icon: XCircle,
    color: "text-amber-400",
    label: "FLOW STOPPED",
    detail: (e, _r) =>
      `Flow stopped${e.duration_ms != null ? ` after ${e.duration_ms}ms` : ""}`,
  },
  node_started: {
    icon: Zap,
    color: "text-cyan-400",
    label: "NODE START",
    detail: (e, resolve) => {
      const info = e.node_id ? resolve(e.node_id) : undefined;
      return info
        ? `Executing "${info.label}" (${info.nodeType})`
        : `Executing node ${e.node_id?.substring(0, 8) ?? "?"}`;
    },
  },
  node_completed: {
    icon: CheckCircle2,
    color: "text-emerald-400",
    label: "NODE DONE",
    detail: (e, resolve) => {
      const info = e.node_id ? resolve(e.node_id) : undefined;
      const dur =
        e.duration_us != null
          ? ` - ${(e.duration_us / 1000).toFixed(1)}ms`
          : "";
      return info
        ? `"${info.label}" completed${dur}`
        : `Node ${e.node_id?.substring(0, 8) ?? "?"} completed${dur}`;
    },
  },
  node_skipped: {
    icon: SkipForward,
    color: "text-slate-500",
    label: "SKIPPED",
    detail: (e, resolve) => {
      const info = e.node_id ? resolve(e.node_id) : undefined;
      return info
        ? `"${info.label}" skipped (inactive branch)`
        : `Node ${e.node_id?.substring(0, 8) ?? "?"} skipped`;
    },
  },
  node_error: {
    icon: XCircle,
    color: "text-red-400",
    label: "NODE ERROR",
    detail: (e, resolve) => {
      const info = e.node_id ? resolve(e.node_id) : undefined;
      const name = info
        ? `"${info.label}"`
        : `Node ${e.node_id?.substring(0, 8) ?? "?"}`;
      return `${name} failed: ${e.error ?? "Unknown error"}`;
    },
  },
  message_sent: {
    icon: ArrowRight,
    color: "text-slate-400",
    label: "MSG SENT",
    detail: (e, resolve) => {
      const from = e.from_node ? resolve(e.from_node) : undefined;
      const to = e.to_node ? resolve(e.to_node) : undefined;
      const fromName = from?.label ?? e.from_node?.substring(0, 8) ?? "?";
      const toName = to?.label ?? e.to_node?.substring(0, 8) ?? "?";
      return `${fromName} → ${toName}`;
    },
  },
  stream_chunk: {
    icon: MessageSquare,
    color: "text-purple-400",
    label: "STREAM",
    detail: (e, resolve) => {
      const info = e.node_id ? resolve(e.node_id) : undefined;
      if (e.done) {
        return info
          ? `"${info.label}" finished streaming`
          : "Streaming finished";
      }
      return info ? `"${info.label}" streaming...` : "Streaming...";
    },
  },
};

const DEFAULT_EVENT: EventDisplay = {
  icon: AlertTriangle,
  color: "text-slate-500",
  label: "EVENT",
  detail: (e) => e.type,
};

const eventLabelsVi: Record<string, string> = {
  routes_registered: "Địa chỉ",
  flow_started: "Bắt đầu",
  flow_completed: "Hoàn tất",
  flow_error: "Lỗi quy trình",
  flow_stopped: "Đã dừng",
  node_started: "Chạy node",
  node_completed: "Xong node",
  node_skipped: "Bỏ qua",
  node_error: "Lỗi node",
  message_sent: "Chuyển dữ liệu",
  stream_chunk: "Nhận phản hồi",
};

function detailVi(e: EngineEvent, resolve: ResolveFn): string {
  const info = e.node_id ? resolve(e.node_id) : undefined;
  const node = info?.label ?? e.node_id?.substring(0, 8) ?? "?";
  const duration = e.duration_ms == null ? "" : ` (${e.duration_ms} ms)`;
  switch (e.type) {
    case "routes_registered": {
      const routes = (e as unknown as Record<string, unknown>).routes;
      return typeof routes === "string" && routes
        ? `Địa chỉ đã đăng ký:
${routes}`
        : "Chưa đăng ký địa chỉ nào";
    }
    case "flow_started":
      return "Đã bắt đầu chạy quy trình";
    case "flow_completed":
      return `Quy trình chạy xong${duration}`;
    case "flow_stopped":
      return `Quy trình đã dừng${duration}`;
    case "flow_error":
      return `Quy trình gặp lỗi: ${e.error ?? "Không rõ nguyên nhân"}`;
    case "node_started":
      return `Đang chạy “${node}”`;
    case "node_completed":
      return `“${node}” chạy xong${e.duration_us == null ? "" : ` (${(e.duration_us / 1000).toLocaleString("vi-VN", { maximumFractionDigits: 1 })} ms)`}`;
    case "node_skipped":
      return `Bỏ qua “${node}”`;
    case "node_error":
      return `“${node}” gặp lỗi: ${e.error ?? "Không rõ nguyên nhân"}`;
    case "stream_chunk":
      return e.done ? "Đã nhận xong phản hồi" : "Đang nhận phản hồi…";
    default:
      return (EVENT_CONFIG[e.type] ?? DEFAULT_EVENT).detail(e, resolve);
  }
}

/** A single log row - expandable if it has payload data. */
function LogEntry({
  entry,
  resolve,
  locale,
}: {
  entry: { id: number; timestamp: Date; event: EngineEvent };
  resolve: ResolveFn;
  locale: Locale;
}) {
  const [open, setOpen] = useState(false);
  const cfg = EVENT_CONFIG[entry.event.type] ?? DEFAULT_EVENT;
  const Icon = cfg.icon;
  const detail =
    locale === "vi"
      ? detailVi(entry.event, resolve)
      : cfg.detail(entry.event, resolve);
  const payload = getEventPayload(entry.event);
  const hasPayload = payload != null;
  const time = entry.timestamp.toLocaleTimeString(languageTag(locale), {
    hour12: false,
    fractionalSecondDigits: 3,
  });

  return (
    <div className="border-b border-slate-900/30">
      <div
        className={`flex items-start gap-2 px-3 py-1 hover:bg-slate-900/50 ${
          hasPayload ? "cursor-pointer" : ""
        }`}
        onClick={hasPayload ? () => setOpen(!open) : undefined}
        onKeyDown={
          hasPayload
            ? (e) => {
                if (e.key === "Enter" || e.key === " ") setOpen(!open);
              }
            : undefined
        }
        role={hasPayload ? "button" : undefined}
        tabIndex={hasPayload ? 0 : undefined}
      >
        <span className="text-slate-600 shrink-0 w-[72px]">{time}</span>
        {hasPayload ? (
          <span className="shrink-0 mt-0.5 text-slate-600">
            {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
          </span>
        ) : (
          <Icon size={12} className={`${cfg.color} shrink-0 mt-0.5`} />
        )}
        <span className={`${cfg.color} shrink-0 w-[88px] font-semibold`}>
          {locale === "vi"
            ? (eventLabelsVi[entry.event.type] ?? "Sự kiện")
            : cfg.label}
        </span>
        <span className="text-slate-300 truncate flex-1">{detail}</span>
        {hasPayload && !open && (
          <span className="text-slate-600 truncate max-w-[300px] text-[10px]">
            {formatPreview(payload)}
          </span>
        )}
      </div>
      {hasPayload && open && (
        <pre className="mx-3 mb-1 ml-[172px] px-2 py-1.5 bg-slate-900 rounded text-[10px] text-amber-300/80 overflow-x-auto max-h-32 whitespace-pre-wrap break-all">
          {JSON.stringify(payload, null, 2)}
        </pre>
      )}
    </div>
  );
}

const MIN_HEIGHT = 80;
const DEFAULT_HEIGHT = 224; // ~14rem
const MAX_HEIGHT = 600;

export function ExecutionLog() {
  const locale = useLocale();
  const logs = useEngineStore((s) => s.logs);
  const clearLogs = useEngineStore((s) => s.clearLogs);
  const nodeInfoMap = useEngineStore((s) => s.nodeInfoMap);
  const [expanded, setExpanded] = useState(
    () => !globalThis.matchMedia?.("(max-width: 767px)").matches,
  );
  const [height, setHeight] = useState(DEFAULT_HEIGHT);
  const scrollRef = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  const startY = useRef(0);
  const startHeight = useRef(0);

  const resolve = useCallback(
    (uuid: string): NodeInfo | undefined => nodeInfoMap[uuid],
    [nodeInfoMap],
  );

  // Auto-scroll to bottom when new logs arrive
  const logCount = logs.length;
  // biome-ignore lint/correctness/useExhaustiveDependencies: logCount triggers scroll on new logs
  useEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [logCount]);

  // Drag-to-resize handler
  const onDragStart = useCallback(
    (e: React.MouseEvent) => {
      e.preventDefault();
      dragging.current = true;
      startY.current = e.clientY;
      startHeight.current = height;

      const onMove = (ev: MouseEvent) => {
        if (!dragging.current) return;
        // Dragging up = increasing height (Y decreases)
        const delta = startY.current - ev.clientY;
        setHeight(
          Math.min(
            MAX_HEIGHT,
            Math.max(MIN_HEIGHT, startHeight.current + delta),
          ),
        );
      };
      const onUp = () => {
        dragging.current = false;
        document.removeEventListener("mousemove", onMove);
        document.removeEventListener("mouseup", onUp);
      };
      document.addEventListener("mousemove", onMove);
      document.addEventListener("mouseup", onUp);
    },
    [height],
  );

  if (logs.length === 0) return null;

  return (
    <div className="border-t border-slate-700 bg-slate-950 flex flex-col">
      {/* Drag handle to resize */}
      {expanded && (
        <div
          onMouseDown={onDragStart}
          className="h-1 cursor-ns-resize hover:bg-z8-500/40 transition-colors bg-transparent shrink-0"
          title={locale === "vi" ? "Kéo để đổi kích thước" : "Drag to resize"}
        />
      )}

      {/* Header */}
      <div className="flex items-center justify-between px-3 py-1.5 bg-slate-900 border-b border-slate-800 shrink-0">
        <button
          type="button"
          onClick={() => setExpanded(!expanded)}
          className="flex items-center gap-2 text-xs text-slate-400 hover:text-slate-200 transition-colors"
        >
          {expanded ? <ChevronDown size={12} /> : <ChevronUp size={12} />}
          <span className="font-medium">
            {locale === "vi" ? "Nhật ký chạy" : "Execution Log"}
          </span>
          <span className="text-slate-600">({logs.length})</span>
        </button>
        <button
          type="button"
          onClick={clearLogs}
          className="p-1 hover:bg-slate-800 rounded transition-colors"
          title={locale === "vi" ? "Xóa nhật ký trên màn hình" : "Clear logs"}
          aria-label={
            locale === "vi" ? "Xóa nhật ký trên màn hình" : "Clear logs"
          }
        >
          <Trash2 size={12} className="text-slate-500" />
        </button>
      </div>

      {/* Log entries */}
      {expanded && (
        <div
          ref={scrollRef}
          className="overflow-y-auto font-mono text-[11px]"
          style={{ height }}
        >
          {logs.map((entry) => (
            <LogEntry
              key={entry.id}
              entry={entry}
              resolve={resolve}
              locale={locale}
            />
          ))}
        </div>
      )}
    </div>
  );
}
