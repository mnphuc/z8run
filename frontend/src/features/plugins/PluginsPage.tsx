import { type PluginInventory, pluginsApi } from "@/api/plugins";
import { ArrowLeft, Layers, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";

type InventoryState =
  | { status: "loading" }
  | { status: "error" }
  | { status: "loaded"; inventory: PluginInventory };

export function PluginsPage() {
  const [state, setState] = useState<InventoryState>({ status: "loading" });
  const pending = useRef<AbortController | null>(null);
  const [search, setSearch] = useState("");

  const load = useCallback(() => {
    pending.current?.abort();
    const controller = new AbortController();
    pending.current = controller;
    setState({ status: "loading" });
    void pluginsApi.inventory(controller.signal).then(
      (inventory) => {
        if (!controller.signal.aborted) {
          setState({ status: "loaded", inventory });
        }
      },
      () => {
        if (!controller.signal.aborted) setState({ status: "error" });
      },
    );
  }, []);

  useEffect(() => {
    load();
    return () => pending.current?.abort();
  }, [load]);

  const query = search.trim().toLowerCase();
  const matches =
    state.status === "loaded"
      ? state.inventory.entries.filter((entry) =>
          [
            entry.label,
            entry.type,
            entry.description,
            entry.version,
            entry.author,
          ].some((value) => value?.toLowerCase().includes(query)),
        )
      : [];

  return (
    <main className="min-h-screen bg-slate-950 text-slate-100">
      <div className="mx-auto max-w-5xl space-y-6 px-4 py-6 sm:px-6">
        <Link
          to="/"
          className="inline-flex items-center gap-2 text-sm text-slate-300 hover:text-white"
        >
          <ArrowLeft size={16} aria-hidden="true" />
          Workflows
        </Link>
        <header className="flex flex-wrap items-start justify-between gap-4">
          <div>
            <h1 className="flex items-center gap-2 text-xl font-semibold">
              <Layers size={20} aria-hidden="true" />
              Plugins
            </h1>
            <p className="mt-1 text-sm text-slate-400">
              WASM plugins loaded on this server and available in the node
              palette.
            </p>
          </div>
          <button
            type="button"
            disabled={state.status === "loading"}
            onClick={load}
            className="inline-flex items-center gap-2 rounded-md border border-slate-700 px-3 py-2 text-sm hover:bg-slate-800 disabled:opacity-50"
          >
            <RefreshCw size={15} aria-hidden="true" />
            Refresh
          </button>
        </header>
        <section
          aria-label="Server operator instructions"
          className="rounded-lg border border-slate-800 bg-slate-900 p-4 text-sm text-slate-300"
        >
          <h2 className="mb-2 font-semibold text-slate-100">
            Install or remove on the server
          </h2>
          <p>
            These actions are CLI-only. A server operator can install a trusted
            local plugin with <code>z8run plugin install ./plugin.wasm</code> or
            remove one with <code>z8run plugin remove &lt;name&gt;</code>.
            Restart z8run, then refresh this list. The dashboard does not
            install, update, or run plugins.
          </p>
        </section>
        <section
          aria-label="Loaded plugins"
          aria-busy={state.status === "loading"}
        >
          <label
            className="mb-2 block text-sm font-medium"
            htmlFor="plugin-search"
          >
            Search plugins
          </label>
          <input
            id="plugin-search"
            type="search"
            value={search}
            placeholder="Name, version, or author"
            onChange={(event) => setSearch(event.target.value)}
            className="mb-4 w-full rounded-md border border-slate-700 bg-slate-900 px-3 py-2 text-sm text-slate-100 focus:border-z8-500 focus:outline-none sm:max-w-sm"
          />
          {state.status === "loading" && (
            <output className="text-sm text-slate-400">
              Loading plugins...
            </output>
          )}
          {state.status === "error" && (
            <p role="alert" className="text-sm text-red-300">
              Could not load plugins. Use Refresh to try again.
            </p>
          )}
          {state.status === "loaded" && (
            <>
              {state.inventory.skipped > 0 && (
                <output className="mb-3 text-sm text-amber-300">
                  Some plugin entries could not be displayed.
                </output>
              )}
              {state.inventory.entries.length === 0 ? (
                <p className="text-sm text-slate-400">
                  {state.inventory.skipped === 0
                    ? "No plugins are loaded on this server."
                    : "No valid plugin entries were returned."}
                </p>
              ) : matches.length === 0 ? (
                <output className="text-sm text-slate-400">
                  No plugins match your search.
                </output>
              ) : (
                <ul className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  {matches.map((entry) => (
                    <li
                      key={entry.type}
                      className="min-w-0 break-words rounded-lg border border-slate-800 bg-slate-900 p-4"
                    >
                      <h2 className="font-semibold">{entry.label}</h2>
                      {entry.label !== entry.type && (
                        <p className="text-xs text-slate-400">{entry.type}</p>
                      )}
                      <p className="mt-1 text-sm text-slate-400">
                        {entry.version
                          ? `Version ${entry.version}`
                          : "Version not reported"}
                        {entry.author && ` · ${entry.author}`}
                      </p>
                      {entry.description && (
                        <p className="mt-2 text-sm text-slate-300">
                          {entry.description}
                        </p>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </>
          )}
        </section>
      </div>
    </main>
  );
}
