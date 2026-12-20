import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

// Test against a Vite preview server on loopback. All authenticated workflow
// requests are mocked; this neither contacts a live server nor executes flows.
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
  const flowId = randomUUID();
  const source = randomUUID();
  const legacy = randomUUID();
  const sourceTrace = randomUUID();
  const newTrace = randomUUID();
  const stamp = "2026-12-20T02:31:10+00:00";
  const flow = {
    id: flowId, name: "Retry fixture", description: "", version: "0.1.0", status: "idle",
    nodes: [], edges: [], config: {}, viewport: { x: 0, y: 0, zoom: 1 },
    created_at: stamp, updated_at: stamp, canvas_edges: [],
    canvas_nodes: [{
      id: "batch", type: "z8node", position: { x: 10, y: 10 },
      data: { type: "batch", label: "Current editable name", config: { size: 4 } },
    }],
  };
  const starts = [];
  const retries = [];
  let state = "ready";
  let historyRequests = 0;
  let retryAccepted = false;
  const history = () => ({
    flow_id: flowId,
    executions: [
      { id: source, trace_id: sourceTrace, started_at: stamp, status: "error", graph: "hidden-graph-fixture" },
      { id: legacy, trace_id: randomUUID(), started_at: stamp, status: "error" },
      ...(retryAccepted ? [{ id: randomUUID(), trace_id: newTrace, started_at: stamp, status: "completed" }] : []),
    ],
    previous_revision_retries: {
      [source]: { status: state, revision: state === "not_retained" ? null : stamp },
      [legacy]: { status: "not_retained", revision: null },
    },
  });

  const page = await browser.newPage({ viewport: { width: 1200, height: 850 } });
  await page.route("**/auth/session", (route) => route.fulfill({
    json: { user: { id: "fixture", email: "fixture@example.test", username: "fixture", roles: [] } },
  }));
  await page.route("**/api/v1/**", (route) => {
    const url = new URL(route.request().url());
    const path = url.pathname;
    if (path.endsWith("/plugins")) return route.fulfill({ json: { plugins: [] } });
    if (path.endsWith("/start")) {
      starts.push(url.search);
      const captured = url.searchParams.get("capture_retry_revision") === "true";
      return route.fulfill({ json: {
        flow_id: flowId, trace_id: randomUUID(), status: "running", node_map: {},
        ...(captured ? { retry_revision: stamp } : {}),
      } });
    }
    if (path.endsWith("/executions")) {
      historyRequests += 1;
      return route.fulfill({ json: history() });
    }
    if (path.endsWith("/retry")) {
      assert.equal(path, `/api/v1/flows/${flowId}/executions/${source}/retry`);
      retries.push(route.request().postDataJSON());
      if (retries.length === 1) {
        state = "active_run";
        return route.fulfill({ status: 409, json: { error: { message: "The flow already has an active run" } } });
      }
      retryAccepted = true;
      return route.fulfill({ json: {
        flow_id: flowId, trace_id: newTrace, retry_of: source, status: "running",
        mode: "previous_revision", retry_revision: stamp,
      } });
    }
    if (path.endsWith(`/flows/${flowId}`)) return route.fulfill({ json: flow });
    return route.fulfill({ status: 404 });
  });

  await page.goto(new URL(`/flow/${flowId}`, origin).href);
  await page.getByText("Current editable name", { exact: true }).waitFor();
  const toggle = page.getByRole("checkbox", { name: "Keep revision for next run" });
  assert.equal(await toggle.isChecked(), false);
  const ordinary = page.getByRole("button", { name: "Start workflow", exact: true });
  await ordinary.click();
  await ordinary.waitFor();
  assert.deepEqual(starts, [""]);

  await toggle.check();
  assert.equal(starts.length, 1, "selecting the opt-in does not start a run");
  await page.getByRole("button", { name: "Start with pinned revision" }).click();
  await page.getByText("Revision captured. See run history.").waitFor();
  assert.equal(await toggle.isChecked(), false, "capture resets after one start");
  assert.deepEqual(starts, ["", "?capture_retry_revision=true"]);

  await page.getByRole("button", { name: "Run history", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const action = dialog.getByRole("button", { name: "Retry previous revision", exact: true });
  const confirm = dialog.getByRole("button", { name: "Confirm previous revision retry" });
  const refresh = dialog.getByRole("button", { name: "Refresh history" });
  await action.waitFor();
  await dialog.getByText("No retained revision", { exact: true }).waitFor();
  assert.ok(!(await dialog.innerText()).includes("hidden-graph-fixture"));
  assert.equal(await action.count(), 1);

  await action.click();
  await confirm.waitFor();
  assert.equal(retries.length, 0, "opening confirmation does not retry");
  state = "not_retained";
  await confirm.click();
  await dialog.getByRole("alert").filter({ hasText: "no longer available" }).waitFor();
  assert.equal(retries.length, 0, "a stale trace is checked before submitting");

  state = "ready";
  await refresh.click();
  await action.click();
  await confirm.click();
  await dialog.getByRole("alert").filter({ hasText: "already has an active run" }).waitFor();
  await dialog.getByText("Unavailable while a run is active").waitFor();
  assert.equal(await action.count(), 0);
  assert.deepEqual(retries, [{ mode: "previous_revision" }]);

  state = "ready";
  await refresh.click();
  await action.click();
  await confirm.click();
  await dialog.getByRole("status").filter({ hasText: "Previous revision started" }).waitFor();
  assert.deepEqual(retries, [{ mode: "previous_revision" }, { mode: "previous_revision" }]);
  assert.equal(starts.length, 2, "retry never calls normal Start");
  assert.ok(historyRequests >= 6, "availability is refreshed before and after retry");
  await dialog.getByRole("button", { name: "Close history" }).click();
  await page.getByText("Current editable name", { exact: true }).waitFor();
  console.log("Chromium verified one-run opt-in, exact confirmation, stale/409 refresh, and unchanged canvas.");
} finally {
  await browser.close();
}
