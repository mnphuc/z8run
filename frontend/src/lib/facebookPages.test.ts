import { expect, it } from "vitest";
import { lookupField } from "./fieldRegistry";
import { NODE_DEFINITIONS, createNodeData } from "./nodeDefinitions";

it("creates a text-ID Facebook Pages node with Vault guidance and no URL override", () => {
  const def = NODE_DEFINITIONS.find((node) => node.type === "facebook-pages");
  expect(def).toBeDefined();
  if (!def) throw new Error("Facebook Pages node definition missing");
  const node = createNodeData(def);
  expect(node.config).toEqual({
    action: "getPage",
    pageId: "",
    limit: 10,
    token: "",
    timeout: 5000,
  });
  expect(
    lookupField(node.type, "action")?.options?.map(({ value }) => value),
  ).toEqual(["getPage", "listPublishedPosts"]);
  expect(lookupField(node.type, "limit")).toMatchObject({
    type: "number",
    min: 1,
    max: 25,
  });
  expect(node.outputs.map((output) => output.id)).toEqual(["output", "error"]);
  expect(lookupField(node.type, "pageId")?.type).toBe("text");
  expect(lookupField(node.type, "token")?.placeholder).toMatch(/^vault:/);
  expect(lookupField(node.type, "timeout")?.max).toBe(15000);
});
