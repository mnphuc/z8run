import { agentPortLabel } from "@/features/editor/nodes/agentPorts";
import { type Locale, useLocale } from "@/i18n";
import {
  NODE_CATEGORIES,
  NODE_DEFINITIONS,
  NODE_ICON_MAP,
  type NodeDefinition,
  createNodeData,
} from "@/lib/nodeDefinitions";
import { canConnectPorts, useFlowStore } from "@/stores/flowStore";
import { usePluginStore } from "@/stores/pluginStore";
import { useUIStore } from "@/stores/uiStore";
import { CATEGORY_COLORS } from "@/types/flow";
import { useReactFlow, useStore } from "@xyflow/react";
import { Plus, Search, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  matchesPalette,
  paletteCategory,
  paletteText,
} from "./nodePaletteLocale";

const copy = {
  en: {
    palette: "Node library",
    add: "Add",
    close: "Close node library",
    search: "Search nodes",
    hint: "Click to add, or drag to the canvas.",
    empty: "No matching nodes.",
    pluginError: "Plugins unavailable",
    retry: "Retry",
  },
  vi: {
    palette: "Kho node",
    add: "Thêm",
    close: "Đóng kho node",
    search: "Tìm node",
    hint: "Bấm để thêm hoặc kéo vào vùng vẽ.",
    empty: "Không tìm thấy node phù hợp.",
    pluginError: "Không tải được tiện ích",
    retry: "Thử lại",
  },
} as const;

function PaletteNode({
  def,
  locale,
  onAdd,
  ready,
  connect,
}: {
  def: NodeDefinition;
  locale: Locale;
  onAdd: (def: NodeDefinition) => void;
  ready: boolean;
  connect: boolean;
}) {
  const Icon = NODE_ICON_MAP[def.icon];
  const color = CATEGORY_COLORS[def.category];
  const { label, description } = paletteText(def, locale);

  const onDragStart = useCallback(
    (e: React.DragEvent) => {
      e.dataTransfer.setData("application/z8run-node", def.type);
      e.dataTransfer.effectAllowed = "move";
    },
    [def.type],
  );

  return (
    <button
      type="button"
      draggable={ready && !connect}
      onDragStart={onDragStart}
      onClick={() => onAdd(def)}
      aria-label={`${copy[locale].add} ${label}`}
      disabled={!ready}
      className="group flex w-full items-center gap-2.5 rounded-lg border border-transparent px-2.5 py-2 text-left transition-colors hover:border-slate-700 hover:bg-slate-800 focus-visible:outline focus-visible:outline-2 focus-visible:outline-z8-400 disabled:opacity-50"
    >
      <span
        className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md"
        style={{ backgroundColor: `${color}24` }}
      >
        {Icon && (
          <Icon size={15} className="text-slate-200" aria-hidden="true" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block text-xs font-semibold text-slate-100">
          {label}
        </span>
        <span className="mt-0.5 block text-[10px] leading-4 text-slate-400">
          {description}
        </span>
      </span>
      <Plus
        size={14}
        className="shrink-0 text-z8-300/80 group-hover:text-z8-200"
        aria-hidden="true"
      />
    </button>
  );
}

export function NodePalette() {
  const locale = useLocale();
  const t = copy[locale];
  const [search, setSearch] = useState("");
  const pluginDefinitions = usePluginStore((s) => s.definitions);
  const pluginStatus = usePluginStore((s) => s.status);
  const retryPlugins = usePluginStore((s) => s.load);
  const toggleSidebar = useUIStore((s) => s.toggleSidebar);
  const addNode = useFlowStore((s) => s.addNode);
  const addFollowingNode = useFlowStore((s) => s.addFollowingNode);
  const nextOrigin = useUIStore((s) => s.nextNodeOrigin);
  const clearNextNode = useUIStore((s) => s.clearNextNode);
  const canvasFlow = useFlowStore((s) => s.flowId);
  const source = useFlowStore((s) =>
    s.nodes.find((node) => node.id === nextOrigin?.nodeId),
  );
  const output = source?.data.outputs?.find(
    (port) => port.id === nextOrigin?.portId,
  );
  const nextPort = nextOrigin?.flowId === canvasFlow ? output : undefined;
  const searchRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (nextOrigin) searchRef.current?.focus();
  }, [nextOrigin]);

  const realCanvas = useStore((s) => s.domNode);
  const ready = useFlowStore((s) => Boolean(s.flowId) && !s.loadError);
  const reactFlow = useReactFlow();

  const onAdd = (def: NodeDefinition) => {
    if (!ready || !realCanvas) return;
    if (nextOrigin) {
      if (!nextPort) return;
      const added = addFollowingNode(nextOrigin, createNodeData(def));
      if (!added) return;
      requestAnimationFrame(
        () =>
          void reactFlow.fitView({
            nodes: [{ id: nextOrigin.nodeId }, { id: added }],
            maxZoom: 1.1,
            duration: 200,
          }),
      );
      setSearch("");
      clearNextNode();
      if (window.matchMedia("(max-width: 767px)").matches) toggleSidebar();
      return;
    }
    const rect = realCanvas.getBoundingClientRect();
    const offset = (useFlowStore.getState().nodes.length % 5) * 28;
    const pos = reactFlow.screenToFlowPosition({
      x: rect.left + Math.max(50, rect.width / 2 - 80) + offset,
      y: rect.top + Math.max(55, rect.height / 2 - 40) + offset,
    });
    addNode(def.type, createNodeData(def), pos);
    if (window.matchMedia("(max-width: 767px)").matches) toggleSidebar();
  };

  const filtered = [...NODE_DEFINITIONS, ...pluginDefinitions].filter((d) => {
    if (!matchesPalette(d, search, locale)) return false;
    if (!nextOrigin) return true;
    const input = d.inputs[0];
    return Boolean(
      nextPort &&
        d.inputs.length === 1 &&
        input &&
        canConnectPorts(nextPort, input),
    );
  });
  const grouped = NODE_CATEGORIES.map((cat) => ({
    ...cat,
    nodes: filtered.filter((d) => d.category === cat.id),
  })).filter((g) => g.nodes.length > 0);

  return (
    <aside
      id="node-library"
      aria-label={t.palette}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          toggleSidebar();
        }
      }}
      className="absolute inset-y-0 left-0 z-20 flex h-full w-[min(19rem,90%)] shrink-0 flex-col border-r border-slate-700 bg-slate-900 shadow-2xl shadow-black/40 md:static md:w-[260px] md:shadow-none"
    >
      <div className="space-y-2 border-b border-slate-700 p-3">
        <div className="flex items-center justify-between gap-2">
          <h2 className="text-sm font-semibold text-slate-100">{t.palette}</h2>
          <button
            type="button"
            onClick={toggleSidebar}
            aria-label={t.close}
            className="grid h-8 w-8 place-items-center rounded-md text-slate-300 hover:bg-slate-800 focus-visible:outline focus-visible:outline-z8-400"
          >
            <X size={15} aria-hidden="true" />
          </button>
        </div>
        {nextPort && source && (
          <div
            role="note"
            className="flex items-start justify-between gap-2 rounded-md border border-z8-400/30 bg-z8-400/10 p-2 text-xs text-slate-200"
          >
            <p>
              {locale === "vi" ? "Nối từ" : "Connect from"}{" "}
              <strong>
                {source.data.label} ·{" "}
                {agentPortLabel(source.data.type, nextPort, locale)}
              </strong>
            </p>
            <button
              type="button"
              onClick={() => {
                clearNextNode();
                setSearch("");
              }}
              className="text-z8-200 underline"
            >
              {locale === "vi" ? "Huỷ" : "Cancel"}
            </button>
          </div>
        )}
        <div className="relative">
          <Search
            size={14}
            aria-hidden="true"
            className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-slate-400"
          />
          <input
            ref={searchRef}
            id="node-search"
            name="node-search"
            type="search"
            aria-label={t.search}
            placeholder={t.search}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            className="w-full rounded-lg border border-slate-700 bg-slate-950 py-2 pl-8 pr-3 text-xs text-slate-100 placeholder:text-slate-400 focus-visible:outline focus-visible:outline-z8-400"
          />
        </div>
        <p className="text-[10px] text-slate-400">
          {nextPort
            ? locale === "vi"
              ? "Chọn node để thêm và nối dây tự động."
              : "Choose a node to add and connect it."
            : t.hint}
        </p>
      </div>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-2">
        {grouped.map((group) => (
          <section key={group.id}>
            <h3 className="flex items-center gap-2 px-2 py-1 text-[10px] font-semibold uppercase tracking-wider text-slate-400">
              <span
                className="h-2 w-2 rounded-full"
                style={{ backgroundColor: CATEGORY_COLORS[group.id] }}
              />
              {paletteCategory(group.id, group.label, locale)}
            </h3>
            {group.nodes.map((def) => (
              <PaletteNode
                key={def.type}
                def={def}
                locale={locale}
                onAdd={onAdd}
                ready={ready && Boolean(realCanvas)}
                connect={Boolean(nextOrigin)}
              />
            ))}
          </section>
        ))}
        {grouped.length === 0 && (
          <output className="block py-8 text-center text-xs text-slate-400">
            {t.empty}
          </output>
        )}
        {pluginStatus === "error" && (
          <div className="flex items-center justify-between gap-2 px-2 py-1.5 text-xs text-slate-400">
            <span>{t.pluginError}</span>
            <button
              type="button"
              onClick={() => void retryPlugins()}
              className="text-z8-300 underline"
            >
              {t.retry}
            </button>
          </div>
        )}
      </div>
    </aside>
  );
}
