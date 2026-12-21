import { type AiSettings, aiSettingsApi } from "@/api/aiSettings";
import { useCallback, useEffect, useRef, useState } from "react";

type SettingsState =
  | { status: "loading" }
  | { status: "error" }
  | { status: "loaded"; settings: AiSettings };

export function useAiSettings(enabled = true) {
  const [state, setState] = useState<SettingsState>({ status: "loading" });
  const current = useRef<AbortController | undefined>(undefined);
  const reload = useCallback(() => {
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setState({ status: "loading" });
    void aiSettingsApi.get(request.signal).then(
      (settings) => {
        if (!request.signal.aborted) setState({ status: "loaded", settings });
      },
      () => {
        if (!request.signal.aborted) setState({ status: "error" });
      },
    );
  }, []);

  useEffect(() => {
    if (enabled) reload();
    else setState({ status: "loading" });
    return () => current.current?.abort();
  }, [enabled, reload]);

  return { state, reload };
}
