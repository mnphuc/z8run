import assert from "node:assert/strict";
import { join, resolve } from "node:path";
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
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  const fixture = syntheticGraph();
  const repair = {
    nodes: [...fixture.nodes, {
      id: "tail", label: "Final JSON text", operation: { kind: "stringify_json" },
    }],
    edges: [...fixture.edges, { source: "decode", target: "tail" }],
  };
  const renderCanvas = (graph) => ({
    canvas_nodes: graph.nodes.map((node, index) => ({
      id: node.id, type: "z8node", position: { x: index * 220, y: 10 }, data: {
        type: "json", label: node.label, config: node.operation.kind === "extract"
          ? { action: "extract", path: node.operation.path }
          : { action: node.operation.kind === "parse_json" ? "parse" : "stringify" },
      },
    })),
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
  let publishes = false;

  await page.route("**/auth/session", (route) => route.fulfill({
    json: { user: { id: "fixture", email: "fixture@example.test", username: "fixture", roles: [] } },
  }));
  await page.route("**/api/v1/**", (route) => {
    const path = new URL(route.request().url()).pathname;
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
          : { added_nodes: ["read", "encode", "decode"], updated_nodes: [], removed_nodes: [], added_edges: 2, removed_edges: 0 },
        ...renderCanvas(graph),
      };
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
      if (publishes) {
        return route.fulfill({ json: { flow_id: "fixture", status: "deployed", node_map: {},
          routes: [{ method: "POST", path: "/hook/fixture" }] } });
      }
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
    await generate.click();
    await dialog.getByText(expectedText, { exact: false }).first().waitFor();
    const save = dialog.getByRole("button", { name: "Save reviewed draft" });
    assert.ok(await save.isDisabled(), "explicit draft review is required");
    await dialog.getByRole("checkbox", { name: /I reviewed this draft/ }).check();
    await save.click();
    await ai.waitFor();
    await dialog.waitFor({ state: "hidden" });
  };

  const draftArea = page.getByRole("region", { name: "Workflow draft" });
  const runArea = page.getByRole("region", { name: "Run or publish workflow" });
  const start = runArea.getByRole("button", { name: "Start workflow", exact: true });
  await start.waitFor();
  assert.equal(await draftArea.getByRole("button", { name: "AI draft" }).count(), 1);
  assert.equal(await draftArea.getByRole("button", { name: "Draft saved" }).count(), 1);
  assert.equal(await start.getAttribute("aria-describedby"), "workflow-start-help");
  await runArea.getByText(/publishes live URLs/).waitFor();
  const ensureHeaderFits = async () => {
    const dimensions = await page.getByRole("banner").evaluate((element) => ({
      content: element.scrollWidth, available: element.clientWidth,
    }));
    assert.ok(dimensions.content <= dimensions.available + 1, JSON.stringify(dimensions));
  };
  await ensureHeaderFits();
  if (process.env.Z8_EDITOR_SCREENSHOT_DIR) {
    await page.screenshot({ path: join(process.env.Z8_EDITOR_SCREENSHOT_DIR, "editor-desktop.png") });
  }
  await page.setViewportSize({ width: 360, height: 800 });
  await ensureHeaderFits();
  const rename = page.getByRole("button", { name: "Rename workflow: JSON draft fixture" });
  await rename.focus();
  await page.keyboard.press("Enter");
  const nameField = page.getByRole("textbox", { name: "Workflow name" });
  assert.ok(await nameField.evaluate((element) => element === document.activeElement));
  await nameField.fill("Discard this name");
  await page.keyboard.press("Escape");
  assert.ok(await rename.evaluate((element) => element === document.activeElement));
  await ai.focus();
  assert.ok(await ai.evaluate((element) => element === document.activeElement));
  if (process.env.Z8_EDITOR_SCREENSHOT_DIR) {
    await page.screenshot({ path: join(process.env.Z8_EDITOR_SCREENSHOT_DIR, "editor-narrow.png") });
  }

  await useDraft("create", "Encode then decode the safe fixture", "parse_json");
  await page.getByText("Decode JSON", { exact: true }).waitFor();
  assert.equal(saves, 1);
  assert.equal(starts, 0);
  await page.setViewportSize({ width: 1200, height: 900 });
  await useDraft("repair", "Append final JSON text", "Final JSON text");
  await page.getByText("Final JSON text", { exact: true }).waitFor();
  assert.equal(saves, 2);
  assert.equal(starts, 0, "saving either draft does not start the workflow");
  const manual = page.getByRole("button", { name: "Start workflow", exact: true });
  await manual.click();
  await manual.waitFor();
  assert.equal(starts, 1);
  assert.deepEqual(calls, ["create", "repair"]);
  publishes = true;
  saved = { ...saved, canvas_nodes: [...saved.canvas_nodes, {
    id: "hook", type: "z8node", position: { x: 0, y: 200 },
    data: { type: "webhook-trigger", label: "Webhook Trigger", config: { method: "POST" } },
  }] };
  await page.reload();
  await page.getByText("Webhook Trigger", { exact: true }).first().waitFor();
  await manual.click();
  await page.getByText("Webhooks live", { exact: true }).waitFor();
  await runArea.getByRole("button", { name: "Stop webhooks" }).waitFor();
  assert.equal(starts, 2, "publishing still requires an explicit start");
  console.log("Chromium (desktop and 360px): clear editor groups, opt-in create and repair, explicit review, save without execution, then explicit manual and webhook starts passed.");
} finally {
  await browser.close();
}
