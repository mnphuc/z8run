import { describe, expect, it } from "vitest";
import { httpPreviewError, selectHttpPreview } from "./httpPreview";

const endpoint = "https://api.example.test/status";

describe("saved HTTP check", () => {
  it("allows only explicit read methods for a literal HTTPS destination", () => {
    expect(selectHttpPreview({ method: "GET", url: endpoint })).toEqual({
      method: "GET",
      url: endpoint,
      origin: "https://api.example.test",
    });
    expect(
      selectHttpPreview({
        method: "HEAD",
        url: endpoint,
        bodyPath: "req.body",
        headers: {},
        auth: { type: "none" },
        pagination: null,
      })?.method,
    ).toBe("HEAD");
    for (const method of [undefined, null, "get", "POST", "PATCH", "DELETE"]) {
      expect(selectHttpPreview({ url: endpoint, method })).toBeNull();
    }
  });

  it("does not expose userinfo or accept templated or non-HTTPS destinations", () => {
    for (const url of [
      "http://api.example.test",
      "https://user:secret@api.example.test",
      "https://@api.example.test",
      "https://api.example.test/{body.host}",
      "https://api.example.test:444",
      "https://api.example.test?q=secret",
      "https://api.example.test/#secret",
      "https://api.example.test/x y",
    ]) {
      expect(selectHttpPreview({ method: "GET", url })).toBeNull();
    }
  });

  it("does not offer a partial check for auth, custom headers or pagination", () => {
    for (const options of [
      { headers: { accept: "application/json" } },
      { headers: [] },
      { auth: { type: "bearer", token: "vault:fixture" } },
      { auth: { type: "none", token: "vault:fixture" } },
      { pagination: { pageSize: 2 } },
    ]) {
      expect(
        selectHttpPreview({ method: "GET", url: endpoint, ...options }),
      ).toBeNull();
    }
  });

  it("offers actionable messages without using the response error text", () => {
    expect(httpPreviewError(403)).toMatch(/not approved/);
    expect(httpPreviewError(409)).toMatch(/Reload/);
    expect(httpPreviewError(429)).toMatch(/Try again later/);
  });
});
