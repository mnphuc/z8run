import { describe, expect, it } from "vitest";
import { editorStartAction } from "./editorActions";

const node = (type: string, id = "node-1") => ({ id, data: { type } });

describe("editor start action", () => {
  it.each(["http-in", "webhook", "webhook-trigger"])(
    "distinguishes publication and republication for %s",
    (type) => {
      expect(editorStartAction([node(type)], false, false)).toBe("publish");
      expect(editorStartAction([node(type)], true, false)).toBe("republish");
    },
  );
  it("distinguishes manual runs, pinned runs, and withdrawing a live hook", () => {
    expect(editorStartAction([node("json")], false, false)).toBe("run");
    expect(editorStartAction([node("json")], false, true)).toBe("runPinned");
    expect(editorStartAction([node("json")], true, false)).toBe(
      "unpublishAndRun",
    );
  });
  it("does not count a legacy entrance without a node ID", () => {
    expect(editorStartAction([node("webhook", "")], false, false)).toBe("run");
  });
});
