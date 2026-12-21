export type HttpPreviewMethod = "GET" | "HEAD";

export type HttpPreviewConfiguration = {
  method: HttpPreviewMethod;
  url: string;
  origin: string;
};

/** A client-side usability check; the server validates the saved node and destination. */
export function selectHttpPreview(
  config: Record<string, unknown>,
): HttpPreviewConfiguration | null {
  const method = config.method;
  if (method !== "GET" && method !== "HEAD") return null;

  const url = config.url;
  if (
    typeof url !== "string" ||
    !url.startsWith("https://") ||
    /[{}?#\\\s]/u.test(url)
  ) {
    return null;
  }

  const headers = config.headers;
  if (
    headers !== undefined &&
    (headers === null ||
      typeof headers !== "object" ||
      Array.isArray(headers) ||
      Object.keys(headers).length !== 0)
  ) {
    return null;
  }

  const auth = config.auth;
  if (
    auth !== undefined &&
    auth !== null &&
    (typeof auth !== "object" ||
      Object.keys(auth).length !== 1 ||
      !("type" in auth) ||
      auth.type !== "none")
  ) {
    return null;
  }
  if (config.pagination !== undefined && config.pagination !== null)
    return null;

  try {
    const parsed = new URL(url);
    if (
      !parsed.hostname ||
      parsed.port !== "" ||
      parsed.username ||
      parsed.password ||
      url.split("/")[2]?.includes("@")
    ) {
      return null;
    }
    return { method, url, origin: parsed.origin };
  } catch {
    return null;
  }
}

export function httpPreviewError(status: number | undefined): string {
  switch (status) {
    case 400:
    case 422:
      return "This saved request is not supported by the real HTTP check.";
    case 403:
      return "Real HTTP checks are disabled or this destination is not approved by the server.";
    case 404:
    case 409:
      return "The saved flow or node changed. Reload it before testing again.";
    case 429:
      return "Another check is running or the test limit was reached. Try again later.";
    case 502:
    case 504:
      return "No response was received from the destination.";
    default:
      return "The real HTTP check did not complete.";
  }
}
