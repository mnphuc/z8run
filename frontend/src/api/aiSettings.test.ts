import { describe, expect, it, vi } from "vitest";
import {
  aiSettingsApi,
  buildAiSettingsUpdate,
  parseAiSettings,
} from "./aiSettings";
import { api } from "./client";

vi.mock("./client", () => ({ api: { post: vi.fn() } }));

describe("account AI settings", () => {
  it("reads only public profile fields, even if the server returns extra data", () => {
    const profile = { configured: true, model: "demo", provider: "openai" };
    expect(parseAiSettings({ ...profile, api_key: "synthetic" })).toEqual(
      profile,
    );
    expect(
      parseAiSettings({ configured: false, api_key: "synthetic" }),
    ).toEqual({ configured: false });
    expect(() =>
      parseAiSettings({ ...profile, provider: "unknown" }),
    ).toThrow();
    expect(() => parseAiSettings({ configured: true })).toThrow();
  });

  it("omits a blank key for edits to a saved profile", () => {
    expect(buildAiSettingsUpdate("groq", " demo ", " ")).toEqual({
      provider: "groq",
      model: "demo",
    });
    expect(buildAiSettingsUpdate("groq", "demo", " test-key ")).toEqual({
      provider: "groq",
      model: "demo",
      api_key: "test-key",
    });
  });

  it("uses an empty-body connection test without automatic retries", async () => {
    const post = vi.mocked(api.post);
    post.mockReturnValue({
      json: async () => ({ ok: true }),
    } as unknown as ReturnType<typeof api.post>);
    await expect(aiSettingsApi.test()).resolves.toEqual({ ok: true });
    expect(post).toHaveBeenCalledWith("settings/ai/test", {
      json: {},
      retry: 0,
      timeout: 97_000,
    });
  });
});
