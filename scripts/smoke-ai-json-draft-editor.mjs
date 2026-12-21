import assert from "node:assert/strict";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { syntheticGraph } from "./smoke-ai-draft-provider.mjs";

const origin = new URL(process.argv[2] ?? "http://127.0.0.1:4173");
assert.equal(origin.protocol, "http:");
assert.equal(origin.hostname, "127.0.0.1");
const { chromium } = await import(process.env.PLAYWRIGHT_CORE_PATH
  ? pathToFileURL(resolve(process.env.PLAYWRIGHT_CORE_PATH)).href
  : "playwright-core");
const browser = await chromium.launch({
  ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
});

try {
  const page = await browser.newPage({ locale: "en-US", viewport: { width: 1200, height: 900 } });
  const testFilter = process.argv.includes("--filter-array");
  const testSlow = process.argv.includes("--slow-preview");
  if (testSlow) await page.clock.install();
  let holdPreview;
  const holdNextPreview = () => {
    let entered;
    let release;
    const waiting = new Promise((done) => { entered = done; });
    const released = new Promise((done) => { release = done; });
    holdPreview = { entered, released };
    return { waiting, release };
  };
  const fixture = testFilter ? {
    nodes: [
      { id: "source", label: "Sample orders", operation: {
        kind: "literal", value: '[{"id":"A001","status":"paid"},{"id":"A002","status":"Paid"}]',
      } },
      { id: "decode", label: "Decode JSON", operation: { kind: "parse_json" } },
      { id: "filter", label: "Only paid orders", operation: {
        kind: "filter_array_eq", path: "status", equals: "paid",
      } },
      { id: "encode", label: "Result as JSON text", operation: { kind: "stringify_json" } },
    ],
    edges: [{ source: "source", target: "decode" }, { source: "decode", target: "filter" },
      { source: "filter", target: "encode" }],
  } : syntheticGraph();
  const repair = {
    nodes: [...fixture.nodes, {
      id: "tail", label: "Final JSON text", operation: { kind: "stringify_json" },
    }],
    edges: [...fixture.edges, { source: testFilter ? "encode" : "decode", target: "tail" }],
  };
  const renderCanvas = (graph) => ({
    canvas_nodes: graph.nodes.map((node, index) => {
      const { operation } = node;
      let type = "json";
      let config;
      switch (operation.kind) {
        case "literal":
          type = "function";
          config = { outputValue: operation.value };
          break;
        case "filter_array_eq":
        case "extract": {
          const { kind: action, ...fields } = operation;
          config = { action, ...fields };
          break;
        }
        default:
          config = { action: operation.kind === "parse_json" ? "parse" : "stringify" };
      }
      return {
        id: node.id, type: "z8node", position: { x: index * 220, y: 10 },
        data: { type, label: node.label, config },
      };
    }),
    canvas_edges: graph.edges.map((edge, index) => ({
      id: `edge-${index}`, ...edge, sourceHandle: "output", targetHandle: "input",
    })),
  });
  let saved = { id: "fixture", name: "JSON draft fixture", description: "", version: "0.1.0",
    status: "idle", updated_at: "rev-0", created_at: "rev-0", deployed: false, nodes: [], edges: [],
    viewport: { x: 0, y: 0, zoom: 1 }, config: {}, canvas_nodes: [], canvas_edges: [] };
  let lastPreview;
  const calls = [];
  let saves = 0;
  let starts = 0;

  await page.route("**/auth/session", (route) => route.fulfill({
    json: { user: { id: "fixture", email: "fixture@example.test", username: "fixture", roles: [] } },
  }));
  await page.route("**/api/v1/**", async (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/settings/ai")) {
      return route.fulfill({ json: { configured: true, provider: "openai", model: "fixture-model" } });
    }
    if (path.endsWith("/plugins")) return route.fulfill({ json: { plugins: [] } });
    if (path.endsWith("/flows/fixture")) return route.fulfill({ json: saved });
    if (path.endsWith("/drafts/generate")) {
      const input = route.request().postDataJSON();
      calls.push(input.intent);
      assert.equal(input.allow_model_request, true);
      assert.equal(input.base_updated_at, saved.updated_at);
      assert.deepEqual(Object.keys(input).sort(), [
        "allow_model_request", "base_updated_at", "instruction", "intent",
      ]);
      const graph = input.intent === "repair" ? repair : fixture;
      lastPreview = {
        mode: "preview", requires_review: true, base_updated_at: saved.updated_at,
        review_id: "a".repeat(64), proposal: { base_updated_at: saved.updated_at, ...graph },
        changes: input.intent === "repair"
          ? { added_nodes: ["tail"], updated_nodes: [], removed_nodes: [], added_edges: 1, removed_edges: 0 }
          : { added_nodes: fixture.nodes.map(({ id }) => id), updated_nodes: [], removed_nodes: [], added_edges: fixture.edges.length, removed_edges: 0 },
        ...renderCanvas(graph),
      };
      if (holdPreview) {
        const pending = holdPreview;
        holdPreview = undefined;
        pending.entered();
        if (await pending.released === "abort") return route.abort().catch(() => {});
      }
      return route.fulfill({ json: lastPreview });
    }
    if (path.endsWith("/drafts/apply")) {
      assert.deepEqual(route.request().postDataJSON(), {
        confirmed: true, review_id: lastPreview.review_id, proposal: lastPreview.proposal,
      });
      saves += 1;
      saved = {
        ...saved, updated_at: `rev-${saves}`,
        canvas_nodes: lastPreview.canvas_nodes, canvas_edges: lastPreview.canvas_edges,
      };
      return route.fulfill({ json: { id: "fixture", status: "saved", published: false } });
    }
    if (path.endsWith("/start")) {
      starts += 1;
      return route.fulfill({ json: { flow_id: "fixture", trace_id: "fixture-trace", status: "running", node_map: {} } });
    }
    return route.fulfill({ status: 404 });
  });

  await page.goto(new URL("/flow/fixture", origin).href);
  const ai = page.getByRole("button", { name: "AI draft", exact: true });
  const useDraft = async (intent, instruction, expectedText) => {
    await ai.click();
    const dialog = page.getByRole("dialog");
    if (intent === "repair") await dialog.getByRole("combobox", { name: "Draft mode" }).selectOption("repair");
    await dialog.getByRole("textbox", { name: "Instructions" }).fill(instruction);
    const generate = dialog.getByRole("button", { name: "Generate preview" });
    assert.ok(await generate.isDisabled(), "model consent is required");
    await dialog.getByRole("checkbox", { name: /Send these instructions/ }).check();
    const stalled = testSlow && intent === "create" ? holdNextPreview() : undefined;
    await generate.click();
    if (stalled) {
      await stalled.waiting;
      await page.clock.fastForward(30_000);
      assert.ok(await dialog.getByRole("button", { name: "Generating…" }).isDisabled());
      assert.equal(await dialog.getByRole("alert").count(), 0);
      stalled.release("reply");
    }
    await dialog.getByText(expectedText, { exact: false }).first().waitFor();
    const save = dialog.getByRole("button", { name: "Save reviewed draft" });
    assert.ok(await save.isDisabled(), "explicit draft review is required");
    await dialog.getByRole("checkbox", { name: /I reviewed this draft/ }).check();
    await save.click();
    await ai.waitFor();
    await dialog.waitFor({ state: "hidden" });
  };

  await useDraft("create", testFilter
    ? "Parse the sample list, keep only paid orders, and encode the result"
    : "Encode then decode the safe fixture", testFilter ? "filter_array_eq" : "parse_json");
  await page.getByText("Decode JSON", { exact: true }).waitFor();
  if (testFilter) await page.getByText("Only paid orders", { exact: true }).waitFor();
  assert.equal(saves, 1);
  assert.equal(starts, 0);
  await useDraft("repair", "Append final JSON text", "Final JSON text");
  await page.getByText("Final JSON text", { exact: true }).waitFor();
  assert.equal(saves, 2);
  assert.equal(starts, 0, "saving either draft does not start the workflow");
  const manual = page.getByRole("button", { name: "Run now", exact: true });
  const started = page.waitForResponse((response) => response.url().endsWith("/start"));
  await manual.click();
  assert.ok((await started).ok());
  assert.equal(starts, 1);
  assert.deepEqual(calls, ["create", "repair"]);
  if (testSlow) {
    await ai.click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Instructions" }).fill("Synthetic stalled preview");
    await dialog.getByRole("checkbox", { name: /Send these instructions/ }).check();
    const stalled = holdNextPreview();
    await dialog.getByRole("button", { name: "Generate preview" }).click();
    await stalled.waiting;
    try {
      await page.clock.fastForward(98_000);
      await dialog.getByRole("alert").waitFor();
      assert.ok(await dialog.getByRole("button", { name: "Generate preview" }).isEnabled());
      assert.equal(await dialog.getByRole("button", { name: "Save reviewed draft" }).count(), 0);
      assert.equal(saves, 2);
      assert.equal(starts, 1);
      assert.deepEqual(calls, ["create", "repair", "create"], "no automatic generate retries");
    } finally {
      stalled.release("abort");
    }
    console.log("Chromium virtual clock: slow preview kept waiting at 30s and an unresponsive preview stopped by 98s, without retry or save.");
  }
  console.log("Chromium: opt-in create and repair, explicit review, save without execution, then manual Start passed.");
} finally {
  await browser.close();
}
