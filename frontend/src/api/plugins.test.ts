import { beforeEach, describe, expect, it, vi } from "vitest";

const { get, json } = vi.hoisted(() => {
  const json = vi.fn();
  return { json, get: vi.fn(() => ({ json })) };
});
vi.mock("./client", () => ({ api: { get } }));

const { pluginsApi } = await import("./plugins");

describe("plugin inventory", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("keeps inventory metadata but never carries configuration into the dashboard", async () => {
    json.mockResolvedValueOnce({
      plugins: [
        {
          type: "sample",
          label: " Sample ",
          version: " 0.1.0 ",
          author: " Local tester ",
          description: " An inert fixture ",
          defaultConfig: { ignoredByInventory: true },
        },
        { type: "" },
        { type: "example", version: 0, author: null, label: "" },
      ],
    });
    const controller = new AbortController();
    await expect(pluginsApi.inventory(controller.signal)).resolves.toEqual({
      entries: [
        {
          type: "sample",
          label: "Sample",
          version: "0.1.0",
          author: "Local tester",
          description: "An inert fixture",
        },
        { type: "example", label: "example", description: "" },
      ],
      skipped: 1,
    });
    expect(get).toHaveBeenCalledWith("plugins", { signal: controller.signal });
  });

  it("does not disguise an invalid API response as an empty inventory", async () => {
    json.mockResolvedValueOnce({ plugins: null });
    await expect(pluginsApi.inventory()).rejects.toThrow();
  });

  it("retains the existing editor palette definition", async () => {
    json.mockResolvedValueOnce({
      plugins: [{ type: "sample", defaultConfig: { mode: "sample" } }],
    });
    await expect(pluginsApi.list()).resolves.toEqual([
      {
        type: "sample",
        label: "sample",
        category: "plugin",
        icon: "Layers",
        description: "Plugin",
        inputs: [],
        outputs: [],
        defaultConfig: { mode: "sample" },
      },
    ]);
  });
});
