import {
  type GoogleCapability,
  type GoogleConnection,
  type GoogleConnectionStorage,
  googleConnectApi,
  googleConsentUrl,
} from "@/api/googleConnect";
import { useEffect, useState } from "react";

const labels: Record<GoogleCapability, string> = {
  sheets_read: "Google Sheets (read only)",
  calendar_owned_events_read: "Owned Google Calendar events (read only)",
};

const statuses: Record<string, string> = {
  connected: "Read-only Google connection created.",
  denied: "Google consent was not granted.",
  failed:
    "Google consent could not be completed. Start a new request to retry.",
};

export function GoogleConnectPanel() {
  const [enabled, setEnabled] = useState(false);
  const [storage, setStorage] = useState<GoogleConnectionStorage>("volatile");
  const [refreshEnabled, setRefreshEnabled] = useState(false);
  const [connections, setConnections] = useState<GoogleConnection[]>([]);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  useEffect(() => {
    const url = new URL(window.location.href);
    const status = url.searchParams.get("google_connect");
    const notice =
      status && Object.hasOwn(statuses, status) ? statuses[status] : undefined;
    if (notice) {
      setMessage(notice);
      url.searchParams.delete("google_connect");
      window.history.replaceState(window.history.state, "", url);
    }
    let active = true;
    googleConnectApi
      .list()
      .then((result) => {
        if (active) {
          setEnabled(result.enabled);
          setStorage(result.storage ?? "volatile");
          setRefreshEnabled(result.refresh_enabled === true);
          setConnections(result.connections);
        }
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  const connect = async (capability: GoogleCapability) => {
    setBusy(true);
    setMessage("");
    try {
      const { authorization_url } = await googleConnectApi.begin(capability);
      const url = googleConsentUrl(authorization_url);
      if (!url) throw new Error("Invalid Google consent URL");
      window.location.assign(url);
    } catch {
      setMessage("Could not start Google consent.");
      setBusy(false);
    }
  };

  const disconnect = async (id: string) => {
    setBusy(true);
    try {
      await googleConnectApi.disconnect(id);
      setConnections((items) => items.filter((item) => item.id !== id));
      setMessage(
        "Connection removed from z8run. It was not revoked at Google.",
      );
    } catch {
      setMessage("Could not remove the Google connection.");
    } finally {
      setBusy(false);
    }
  };

  if (!enabled) return null;

  return (
    <section
      aria-label="Google Connect"
      className="mb-6 space-y-3 rounded-lg border border-slate-700 bg-slate-900 p-4"
    >
      <h3 className="font-semibold text-slate-100">Google Connect</h3>
      <p className="text-sm text-slate-400">
        {refreshEnabled
          ? "New Google connections can renew at manual Start for up to 30 days. Renewal is encrypted at rest and is not used for webhooks, schedules, or background runs."
          : storage === "durable"
            ? "Read-only connections are encrypted at rest and can survive a restart until they expire (up to one hour)."
            : "Read-only connections expire within one hour or when the server restarts."}{" "}
        Use a connection ID in a matching node for a manual Start.
      </p>
      <div className="flex flex-wrap gap-2">
        {(Object.keys(labels) as GoogleCapability[]).map((capability) => (
          <button
            className="rounded border border-slate-700 px-3 py-2 text-sm text-slate-100 disabled:opacity-60"
            disabled={busy}
            key={capability}
            onClick={() => connect(capability)}
            type="button"
          >
            Connect {labels[capability]}
          </button>
        ))}
      </div>
      {message && (
        <output className="block text-sm text-slate-300">{message}</output>
      )}
      {connections.map(({ id, capability, expires_at, renewable }) => (
        <div
          className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-800 pt-2"
          key={id}
        >
          <div className="space-y-1">
            <p className="text-sm text-slate-200">{labels[capability]}</p>
            <p className="text-xs text-slate-400">
              {renewable ? "Can renew until" : "Expires"}{" "}
              {new Date(expires_at).toLocaleString()}
            </p>
            <code className="select-all break-all text-xs text-slate-300">
              {id}
            </code>
          </div>
          <button
            className="rounded border border-slate-700 px-2 py-1 text-xs text-slate-200 disabled:opacity-60"
            disabled={busy}
            onClick={() => disconnect(id)}
            type="button"
          >
            Remove connection
          </button>
        </div>
      ))}
    </section>
  );
}
