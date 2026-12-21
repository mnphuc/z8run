import { NODE_DEFINITIONS } from "@/lib/nodeDefinitions";
import { describe, expect, it } from "vitest";
import { matchesPalette, paletteText } from "./nodePaletteLocale";

describe("node palette localization", () => {
  it("translates descriptions for every built-in node", () => {
    for (const node of NODE_DEFINITIONS) {
      expect(paletteText(node, "vi").description, node.type).not.toBe(
        node.description,
      );
      expect(paletteText(node, "en"), node.type).toBe(node);
    }
  });
  it("finds Vietnamese nodes without diacritics and keeps English aliases", () => {
    const node = NODE_DEFINITIONS.find((n) => n.type === "http-request");
    if (!node) throw new Error("Missing HTTP Request");
    expect(matchesPalette(node, "gui yeu cau", "vi")).toBe(true);
    expect(matchesPalette(node, "http request", "vi")).toBe(true);
    expect(matchesPalette(node, "gui yeu cau", "en")).toBe(false);
  });
  it("does not replace third-party metadata or treat inherited keys as translations", () => {
    const base = NODE_DEFINITIONS[0];
    if (!base) throw new Error("Missing node definitions");
    const plugin = {
      ...base,
      type: "constructor",
      label: "My plugin",
    };
    expect(paletteText(plugin, "vi")).toBe(plugin);
  });
});
