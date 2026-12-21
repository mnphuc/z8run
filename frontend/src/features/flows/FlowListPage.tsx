import { flowsApi } from "@/api/flows";
import { useLocale } from "@/i18n";
import { LocaleSwitch } from "@/i18n/LocaleSwitch";
import { useAuthStore } from "@/stores/authStore";
import { useFlowListStore } from "@/stores/flowListStore";
import * as Dialog from "@radix-ui/react-dialog";
import {
  AlertTriangle,
  ArrowUpRight,
  Download,
  Loader2,
  LogOut,
  Plus,
  Search,
  Shield,
  Sparkles,
  Trash2,
  Upload,
  Workflow,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { dashboardMessages } from "./dashboardMessages";
import {
  RUN_STATES,
  type RunFilter,
  type RunState,
  filterFlows,
  readFlowExport,
  runState,
} from "./dashboardModel";

const STATUS_STYLE: Record<RunState, string> = {
  idle: "bg-slate-800 text-slate-300",
  running: "bg-sky-900/50 text-sky-300",
  paused: "bg-amber-900/50 text-amber-300",
  completed: "bg-emerald-900/50 text-emerald-300",
  error: "bg-red-950 text-red-300",
  stopped: "bg-orange-950 text-orange-300",
  unknown: "bg-slate-800 text-slate-300",
};

const FOCUS =
  "focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-z8-300";
const BUTTON = `inline-flex min-h-11 items-center justify-center gap-2 rounded-lg px-3 py-2 text-sm font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50 ${FOCUS}`;
const PRIMARY = `${BUTTON} bg-z8-600 text-white hover:bg-z8-700`;
const SECONDARY = `${BUTTON} border border-slate-700 bg-slate-900 text-slate-200 hover:bg-slate-800`;
const ICON = `inline-flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-slate-300 hover:bg-slate-800 hover:text-white ${FOCUS}`;
const INPUT =
  "min-h-11 min-w-0 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 text-sm text-slate-100 placeholder:text-slate-400 focus:outline-none focus:ring-2 focus:ring-z8-400";
const DIALOG = `fixed left-1/2 top-1/2 z-50 max-h-[calc(100dvh-2rem)] w-[calc(100%-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-2xl border border-slate-700 bg-slate-900 p-5 shadow-2xl sm:p-6 ${FOCUS}`;

export function FlowListPage() {
  const locale = useLocale();
  const t = dashboardMessages[locale];
  const { flows, loading, error, fetchFlows, createFlow, deleteFlow } =
    useFlowListStore();
  const { logout, user } = useAuthStore();
  const navigate = useNavigate();
  const [fetched, setFetched] = useState(false);
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<RunFilter>("all");
  const [showCreate, setShowCreate] = useState(false);
  const [newName, setNewName] = useState("");
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<
    "nameRequired" | "createError" | null
  >(null);
  const [deleteTarget, setDeleteTarget] = useState<{
    id: string;
    name: string;
  } | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState(false);
  const [importing, setImporting] = useState(false);
  const [exportingId, setExportingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<
    "invalidFile" | "importError" | "exportError" | null
  >(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const deleteTrigger = useRef<HTMLButtonElement>(null);
  const sectionTitle = useRef<HTMLHeadingElement>(null);

  useEffect(() => {
    let current = true;
    void fetchFlows().then(() => {
      if (current) setFetched(true);
    });
    return () => {
      current = false;
    };
  }, [fetchFlows]);

  const dateTime = new Intl.DateTimeFormat(locale === "vi" ? "vi-VN" : "en", {
    dateStyle: "medium",
    timeStyle: "short",
  });
  const formatDate = (value: string) => {
    const date = new Date(value);
    return Number.isNaN(date.valueOf()) ? t.unknown : dateTime.format(date);
  };
  const visible = filterFlows(flows, query, filter);
  const hasFilters = !!query.trim() || filter !== "all";
  const clearFilters = () => {
    setQuery("");
    setFilter("all");
    searchInput.current?.focus();
  };
  const busy = loading || !fetched;

  const handleCreate = async (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (creating) return;
    if (!newName.trim()) {
      setCreateError("nameRequired");
      return;
    }
    setCreateError(null);
    setCreating(true);
    try {
      const id = await createFlow(newName.trim());
      setShowCreate(false);
      setNewName("");
      navigate(`/flow/${id}`);
    } catch {
      setCreateError("createError");
    } finally {
      setCreating(false);
    }
  };

  const handleExport = async (flowId: string, flowName: string) => {
    if (exportingId) return;
    setActionError(null);
    setExportingId(flowId);
    try {
      const data = await flowsApi.export(flowId);
      const blob = new Blob([JSON.stringify(data, null, 2)], {
        type: "application/json",
      });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `${flowName.replace(/[^a-zA-Z0-9_-]/g, "_")}.z8flow.json`;
      anchor.click();
      setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch {
      setActionError("exportError");
    } finally {
      setExportingId(null);
    }
  };

  const handleImport = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (!file || importing) return;
    setImporting(true);
    setActionError(null);
    try {
      let data: unknown;
      try {
        data = readFlowExport(await file.text());
      } catch {
        setActionError("invalidFile");
        return;
      }
      const result = await flowsApi.import(data);
      await fetchFlows();
      navigate(`/flow/${result.id}`);
    } catch {
      setActionError("importError");
    } finally {
      setImporting(false);
    }
  };

  const handleDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    setDeleteError(false);
    try {
      await deleteFlow(deleteTarget.id);
      setDeleteTarget(null);
    } catch {
      setDeleteError(true);
    } finally {
      setDeleting(false);
    }
  };

  return (
    <div className="min-h-screen bg-slate-950">
      <header className="border-b border-slate-800 bg-slate-900/50">
        <div className="mx-auto flex max-w-6xl flex-wrap items-center justify-between gap-2 px-4 py-3 sm:px-8">
          <div className="flex items-center gap-3">
            <span
              className="grid h-9 w-9 place-items-center rounded-xl bg-z8-600 text-sm font-bold text-white"
              aria-hidden="true"
            >
              z8
            </span>
            <span className="text-lg font-semibold tracking-tight text-white">
              z8run
            </span>
          </div>
          <nav aria-label={t.nav} className="flex items-center gap-1 sm:gap-2">
            {user && (
              <span
                className="hidden max-w-52 truncate pr-1 text-sm text-slate-400 md:inline"
                title={user.email}
              >
                {user.email}
              </span>
            )}
            <LocaleSwitch compact />
            <Link
              to="/settings/ai"
              className="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-lg border border-slate-700 px-2 text-xs font-semibold text-z8-200 hover:bg-slate-800 focus-visible:outline focus-visible:outline-z8-400 sm:px-3"
              title={locale === "vi" ? "Cài đặt AI" : "AI settings"}
              aria-label={locale === "vi" ? "Cài đặt AI" : "AI settings"}
            >
              <Sparkles size={14} aria-hidden="true" />
              <span>{locale === "vi" ? "Cài AI" : "AI setup"}</span>
            </Link>
            <Link
              to="/vault"
              className={ICON}
              title={t.vault}
              aria-label={t.vault}
            >
              <Shield size={18} aria-hidden="true" />
            </Link>
            <button
              type="button"
              onClick={logout}
              className={ICON}
              title={t.signOut}
              aria-label={t.signOut}
            >
              <LogOut size={18} aria-hidden="true" />
            </button>
          </nav>
        </div>
      </header>

      <main className="mx-auto max-w-6xl space-y-5 px-4 pb-10 pt-5 sm:space-y-6 sm:px-8 sm:pt-8">
        <section
          aria-labelledby="workflows-page-title"
          className="border-b border-slate-800 pb-5"
        >
          <div className="flex flex-col justify-between gap-4 md:flex-row md:items-center">
            <div>
              <h1
                id="workflows-page-title"
                className="text-3xl font-semibold tracking-tight text-white"
              >
                {t.title}
              </h1>
              <p className="mt-1.5 max-w-lg text-sm text-slate-300">
                {t.intro}
              </p>
            </div>
            <div className="grid min-w-0 grid-cols-2 gap-2 self-stretch sm:flex sm:self-start md:self-center">
              <Dialog.Root
                open={showCreate}
                onOpenChange={(open) => {
                  if (creating) return;
                  setShowCreate(open);
                  if (!open) {
                    setCreateError(null);
                    setNewName("");
                  }
                }}
              >
                <Dialog.Trigger className={PRIMARY}>
                  <Plus size={18} className="shrink-0" aria-hidden="true" />
                  {t.create}
                </Dialog.Trigger>
                <Dialog.Portal>
                  <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-950/80" />
                  <Dialog.Content className={DIALOG}>
                    <Dialog.Title className="text-lg font-semibold text-white">
                      {t.createTitle}
                    </Dialog.Title>
                    <Dialog.Description className="mt-1 text-sm text-slate-300">
                      {t.createHint}
                    </Dialog.Description>
                    <form className="mt-5 space-y-3" onSubmit={handleCreate}>
                      <label
                        className="block text-sm text-slate-200"
                        htmlFor="new-flow-name"
                      >
                        {t.name}
                      </label>
                      <input
                        id="new-flow-name"
                        type="text"
                        className={INPUT}
                        value={newName}
                        placeholder={t.nameHint}
                        readOnly={creating}
                        aria-invalid={createError === "nameRequired"}
                        aria-describedby={
                          createError ? "create-flow-error" : undefined
                        }
                        onChange={(event) => {
                          setNewName(event.target.value);
                          setCreateError(null);
                        }}
                      />
                      {createError && (
                        <p
                          id="create-flow-error"
                          className="text-sm text-red-300"
                          role="alert"
                        >
                          {t[createError]}
                        </p>
                      )}
                      <div className="flex flex-wrap justify-end gap-2 pt-2">
                        <Dialog.Close className={SECONDARY} disabled={creating}>
                          {t.cancel}
                        </Dialog.Close>
                        <button
                          type="submit"
                          className={PRIMARY}
                          disabled={creating}
                        >
                          {creating ? t.creating : t.createSubmit}
                        </button>
                      </div>
                    </form>
                  </Dialog.Content>
                </Dialog.Portal>
              </Dialog.Root>
              <input
                ref={fileInputRef}
                type="file"
                accept=".json,.z8flow.json"
                hidden
                onChange={handleImport}
              />
              <button
                type="button"
                className={SECONDARY}
                disabled={importing}
                onClick={() => fileInputRef.current?.click()}
              >
                {importing ? (
                  <Loader2
                    size={17}
                    className="shrink-0 animate-spin"
                    aria-hidden="true"
                  />
                ) : (
                  <Upload size={17} className="shrink-0" aria-hidden="true" />
                )}
                {importing ? t.importing : t.import}
              </button>
            </div>
          </div>
        </section>

        <section
          aria-labelledby="workflow-list-title"
          aria-busy={busy}
          className="space-y-3"
        >
          <h2
            id="workflow-list-title"
            ref={sectionTitle}
            tabIndex={-1}
            className="text-lg font-semibold tracking-tight text-slate-100"
          >
            {t.browse}
          </h2>
          {actionError && (
            <p
              role="alert"
              className="rounded-lg border border-red-900 bg-red-950/40 p-3 text-sm text-red-200"
            >
              {t[actionError]}
            </p>
          )}
          {!busy && !error && flows.length > 0 && (
            <div className="space-y-3 rounded-xl border border-slate-800 bg-slate-900/70 p-3 sm:p-4">
              <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(10rem,auto)]">
                <label className="min-w-0 space-y-1.5 text-sm text-slate-300">
                  <span>{t.search}</span>
                  <span className="relative block">
                    <Search
                      size={17}
                      className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-slate-400"
                      aria-hidden="true"
                    />
                    <input
                      ref={searchInput}
                      type="search"
                      value={query}
                      placeholder={t.searchHint}
                      className={`${INPUT} pl-10`}
                      onChange={(event) => setQuery(event.target.value)}
                    />
                  </span>
                </label>
                <label className="min-w-0 space-y-1.5 text-sm text-slate-300">
                  <span>{t.filter}</span>
                  <select
                    value={filter}
                    className={INPUT}
                    onChange={(event) =>
                      setFilter(event.target.value as RunFilter)
                    }
                  >
                    <option value="all">{t.all}</option>
                    {RUN_STATES.map((status) => (
                      <option key={status} value={status}>
                        {t[status]}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              <div className="flex flex-wrap items-center justify-between gap-1">
                <output className="text-xs text-slate-400">
                  {t.results
                    .replace("{shown}", visible.length.toLocaleString(locale))
                    .replace("{total}", flows.length.toLocaleString(locale))}
                </output>
                {hasFilters && (
                  <button
                    type="button"
                    className={`${BUTTON} min-h-8 px-2 py-1 text-xs text-z8-200 hover:bg-slate-800`}
                    onClick={clearFilters}
                  >
                    {t.clear}
                  </button>
                )}
              </div>
            </div>
          )}

          {busy ? (
            <output className="flex items-center justify-center gap-2 rounded-xl border border-slate-800 bg-slate-900/50 p-10 text-sm text-slate-300">
              <Loader2 size={18} className="animate-spin" aria-hidden="true" />
              {t.loading}
            </output>
          ) : error ? (
            <div className="space-y-3 rounded-xl border border-red-900 bg-red-950/30 p-5">
              <p
                role="alert"
                className="flex items-center gap-2 text-sm text-red-100"
              >
                <AlertTriangle
                  size={18}
                  className="shrink-0"
                  aria-hidden="true"
                />
                {t.fetchError}
              </p>
              <button
                type="button"
                className={SECONDARY}
                onClick={() => void fetchFlows()}
              >
                {t.retry}
              </button>
            </div>
          ) : visible.length === 0 ? (
            <div className="grid justify-items-center gap-2 rounded-xl border border-dashed border-slate-700 bg-slate-900/40 px-4 py-10 text-center sm:py-14">
              <span className="mb-1 grid h-12 w-12 place-items-center rounded-xl bg-z8-950 text-z8-200">
                {flows.length === 0 ? (
                  <Workflow size={22} aria-hidden="true" />
                ) : (
                  <Search size={22} aria-hidden="true" />
                )}
              </span>
              <h3 className="font-semibold text-slate-100">
                {flows.length === 0 ? t.empty : t.noResults}
              </h3>
              <p className="text-sm text-slate-400">
                {flows.length === 0 ? t.emptyHint : t.noResultsHint}
              </p>
            </div>
          ) : (
            <ul className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
              {visible.map((flow) => {
                const status = runState(flow.status);
                return (
                  <li
                    key={flow.id}
                    className="flex min-w-0 flex-col rounded-xl border border-slate-800 bg-slate-900/80 transition-colors hover:border-z8-400/40"
                  >
                    <div className="flex-1 space-y-3 px-4 pt-4">
                      <div className="flex flex-wrap items-center justify-between gap-1">
                        <span
                          className={`inline-flex items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium ${STATUS_STYLE[status]}`}
                        >
                          <span
                            className="h-1.5 w-1.5 rounded-full bg-current"
                            aria-hidden="true"
                          />
                          {t[status]}
                        </span>
                        <span className="text-xs text-slate-400">
                          {flow.nodes === 1
                            ? t.node
                            : t.nodes.replace(
                                "{count}",
                                flow.nodes.toLocaleString(locale),
                              )}
                          {" · "}
                          {flow.edges === 1
                            ? t.connection
                            : t.connections.replace(
                                "{count}",
                                flow.edges.toLocaleString(locale),
                              )}
                        </span>
                      </div>
                      <h3 className="min-w-0">
                        <Link
                          to={`/flow/${flow.id}`}
                          title={flow.name}
                          className={`group inline-flex max-w-full items-start gap-1.5 rounded text-base font-semibold text-slate-100 hover:text-z8-200 ${FOCUS}`}
                        >
                          <span className="line-clamp-2 [overflow-wrap:anywhere]">
                            {flow.name}
                          </span>
                          <ArrowUpRight
                            size={15}
                            className="mt-1 shrink-0 text-slate-400 group-hover:text-z8-200"
                            aria-hidden="true"
                          />
                        </Link>
                      </h3>
                      {flow.description && (
                        <p className="line-clamp-2 text-sm text-slate-400 [overflow-wrap:anywhere]">
                          {flow.description}
                        </p>
                      )}
                    </div>
                    <div className="mt-3 flex items-end justify-between gap-1 border-t border-slate-800 px-3 py-2 pl-4">
                      <dl className="min-w-0 space-y-0.5 self-center py-1 text-xs text-slate-400">
                        <div className="flex flex-wrap gap-x-1">
                          <dt>{t.updated}:</dt>
                          <dd>
                            <time dateTime={flow.updated_at}>
                              {formatDate(flow.updated_at)}
                            </time>
                          </dd>
                        </div>
                        {flow.last_run_at && (
                          <div className="flex flex-wrap gap-x-1">
                            <dt>{t.lastRun}:</dt>
                            <dd>
                              <time dateTime={flow.last_run_at}>
                                {formatDate(flow.last_run_at)}
                              </time>
                            </dd>
                          </div>
                        )}
                      </dl>
                      <div className="flex shrink-0">
                        <button
                          type="button"
                          className={`${ICON} disabled:cursor-not-allowed disabled:opacity-50`}
                          disabled={!!exportingId}
                          onClick={() => void handleExport(flow.id, flow.name)}
                          title={`${t.export}. ${t.exportHint}`}
                          aria-label={`${t.export}: ${flow.name}`}
                        >
                          {exportingId === flow.id ? (
                            <Loader2
                              size={17}
                              className="animate-spin"
                              aria-hidden="true"
                            />
                          ) : (
                            <Download size={17} aria-hidden="true" />
                          )}
                        </button>
                        <button
                          type="button"
                          className={`${ICON} hover:bg-red-950 hover:text-red-200`}
                          title={t.delete}
                          aria-label={`${t.delete}: ${flow.name}`}
                          onClick={(event) => {
                            deleteTrigger.current = event.currentTarget;
                            setDeleteError(false);
                            setDeleteTarget({ id: flow.id, name: flow.name });
                          }}
                        >
                          <Trash2 size={17} aria-hidden="true" />
                        </button>
                      </div>
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      </main>
      <Dialog.Root
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open && !deleting) setDeleteTarget(null);
        }}
      >
        <Dialog.Portal>
          <Dialog.Overlay className="fixed inset-0 z-50 bg-slate-950/80" />
          <Dialog.Content
            className={DIALOG}
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              if (deleteTrigger.current?.isConnected)
                deleteTrigger.current.focus();
              else sectionTitle.current?.focus();
            }}
          >
            <Dialog.Title className="text-lg font-semibold text-white">
              {t.deleteTitle}
            </Dialog.Title>
            <Dialog.Description className="mt-2 text-sm text-slate-300">
              <strong className="mb-1 block font-medium text-white [overflow-wrap:anywhere]">
                {deleteTarget?.name}
              </strong>
              {t.deleteHint}
            </Dialog.Description>
            {deleteError && (
              <p className="mt-3 text-sm text-red-200" role="alert">
                {t.deleteError}
              </p>
            )}
            <div className="mt-5 flex justify-end gap-2">
              <Dialog.Close className={SECONDARY} disabled={deleting}>
                {t.cancel}
              </Dialog.Close>
              <button
                type="button"
                className={`${BUTTON} bg-red-700 text-white hover:bg-red-600`}
                disabled={deleting}
                onClick={() => void handleDelete()}
              >
                {deleting ? t.deleting : t.delete}
              </button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  );
}
