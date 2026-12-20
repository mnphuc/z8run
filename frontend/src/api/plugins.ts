import type { NodeDefinition } from "@/lib/nodeDefinitions";
import { NODE_ICON_MAP } from "@/lib/nodeDefinitions";
import {
  type PluginEntry,
  PluginEntrySchema,
  PluginListSchema,
} from "@/lib/schemas";
import { api } from "./client";

/** Converts a validated GET /plugins entry into a palette node definition. */
function toDefinition(entry: PluginEntry): NodeDefinition {
  const icon = entry.icon ?? "";
  return {
    type: entry.type,
    label: entry.label ?? entry.type,
    category: "plugin",
    icon: icon in NODE_ICON_MAP ? icon : "Layers",
    description: entry.description ?? "Plugin",
    inputs: entry.inputs,
    outputs: entry.outputs,
    defaultConfig: entry.defaultConfig,
  };
}

export interface LoadedPlugin {
  type: string;
  label: string;
  description: string;
  version?: string;
  author?: string;
}

export interface PluginInventory {
  entries: LoadedPlugin[];
  skipped: number;
}

async function readEntries(signal?: AbortSignal) {
  const body = PluginListSchema.parse(
    await api.get("plugins", { signal }).json<unknown>(),
  );
  const entries = body.plugins.flatMap((raw) => {
    const entry = PluginEntrySchema.safeParse(raw);
    return entry.success ? [entry.data] : [];
  });
  return { entries, skipped: body.plugins.length - entries.length };
}

export const pluginsApi = {
  /**
   * WASM plugins registered on the server, as palette node definitions.
   * Each entry is validated on its own: a malformed one is skipped rather
   * than hiding every plugin.
   */
  list: async (): Promise<NodeDefinition[]> => {
    const { entries } = await readEntries();
    return entries.map(toDefinition);
  },

  /** Loaded server inventory; never return node config to the dashboard. */
  inventory: async (signal?: AbortSignal): Promise<PluginInventory> => {
    const { entries, skipped } = await readEntries(signal);
    return {
      entries: entries.map(({ type, label, description, version, author }) => ({
        type,
        label: label?.trim() || type,
        description: description?.trim() || "",
        version: typeof version === "string" ? version.trim() : undefined,
        author: typeof author === "string" ? author.trim() : undefined,
      })),
      skipped,
    };
  },
};
