import { create } from "zustand";
import type { NextNodeOrigin } from "./flowStore";

interface UIState {
  sidebarOpen: boolean;
  nextNodeOrigin: NextNodeOrigin | null;
  configPanelOpen: boolean;
  selectedNodeId: string | null;
  theme: "dark" | "light";

  openNextNode: (origin: NextNodeOrigin) => void;
  clearNextNode: () => void;
  toggleSidebar: () => void;
  openConfigPanel: (nodeId: string) => void;
  closeConfigPanel: () => void;
  setTheme: (theme: "dark" | "light") => void;
}

export const useUIStore = create<UIState>((set) => ({
  sidebarOpen: !globalThis.matchMedia?.("(max-width: 767px)").matches,
  nextNodeOrigin: null,
  configPanelOpen: false,
  selectedNodeId: null,
  theme: "dark",

  toggleSidebar: () =>
    set((s) => ({ sidebarOpen: !s.sidebarOpen, nextNodeOrigin: null })),

  openNextNode: (origin) =>
    set({
      sidebarOpen: true,
      nextNodeOrigin: origin,
      configPanelOpen: false,
      selectedNodeId: null,
    }),

  clearNextNode: () => set({ nextNodeOrigin: null }),

  openConfigPanel: (nodeId) =>
    set({ configPanelOpen: true, selectedNodeId: nodeId }),

  closeConfigPanel: () => set({ configPanelOpen: false, selectedNodeId: null }),

  setTheme: (theme) => set({ theme }),
}));
