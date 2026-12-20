import { api } from "./client";

export type GoogleConnectionStorage = "volatile" | "durable";

export type GoogleCapability = "sheets_read" | "calendar_owned_events_read";

export interface GoogleConnection {
  id: string;
  capability: GoogleCapability;
  expires_at: string;
  renewable?: boolean;
}

export const googleConnectApi = {
  list: () =>
    api.get("google-connect", { retry: 0 }).json<{
      enabled: boolean;
      storage?: GoogleConnectionStorage;
      refresh_enabled?: boolean;
      connections: GoogleConnection[];
    }>(),
  begin: (capability: GoogleCapability) =>
    api
      .post("google-connect/start", { json: { capability }, retry: 0 })
      .json<{ authorization_url: string }>(),
  disconnect: (id: string) =>
    api.delete(`google-connect/${encodeURIComponent(id)}`, { retry: 0 }),
};

export function googleConsentUrl(raw: string): string | undefined {
  try {
    const url = new URL(raw);
    if (
      url.origin !== "https://accounts.google.com" ||
      url.username ||
      url.password ||
      url.hash ||
      url.pathname !== "/o/oauth2/v2/auth" ||
      url.searchParams.has("access_token") ||
      url.searchParams.has("client_secret") ||
      url.searchParams.get("response_type") !== "code"
    ) {
      return;
    }
    return url.href;
  } catch {
    return;
  }
}
