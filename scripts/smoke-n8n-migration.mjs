import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as sleep } from "node:timers/promises";
import { auditN8nExport } from "./audit-n8n.mjs";
import { convertN8nExport } from "./convert-n8n.mjs";

if (!process.argv[2]) throw new Error("Usage: node scripts/smoke-n8n-migration.mjs /path/to/z8run [--native]");
const nativeConverter = process.argv[3] === "--native";
const listener = net.createServer().listen({ host: "127.0.0.1", port: 0 });
await once(listener, "listening");
const { port } = listener.address();
await new Promise((resolve, reject) => listener.close((error) => error ? reject(error) : resolve()));

const dir = await mkdtemp(join(tmpdir(), "z8run-migration-"));
const base = `http://127.0.0.1:${port}`;
const binary = resolve(process.argv[2]);
const app = spawn(binary, ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: dir,
  env: { PATH: process.env.PATH, Z8_DATA_DIR: dir, Z8_NO_BROWSER: "1" },
  stdio: "ignore",
});
const closed = once(app, "close");
try {
  await once(app, "spawn");
  const fetchLocal = (path, init) => fetch(base + path, { signal: AbortSignal.timeout(5000), ...init });
  let healthy = false;
  for (let i = 0; i < 100 && app.exitCode === null; i++) {
    try { if ((await fetchLocal("/api/v1/health")).ok) { healthy = true; break; } } catch {}
    await sleep(100);
  }
  assert.ok(healthy, "Disposable z8run server did not start");

  const post = (path, body, cookie) => fetchLocal(path, {
    method: "POST",
    headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
    body: JSON.stringify(body),
  });
  const registered = await post("/auth/register", {
    email: "migration@example.test", username: "migration", password: `Temporary-7!${randomUUID()}`,
  });
  assert.ok(registered.ok, `Register returned ${registered.status}`);
  const cookie = registered.headers.getSetCookie().find((value) => value.startsWith("z8_session="))?.split(";")[0];
  assert.ok(cookie, "Registration did not return a session cookie");

  const projectionCases = [false, 0, "0", "", null, "false", { nested: [false, 2] }, [0, false], "{{ 1 + 1 }}"]
    .map((value) => ({ input: { value, ignored: true }, body: { result: value } }));
  projectionCases.push({ input: { ignored: true }, body: { result: null } });
  const nestedProjectionCases = [
    { input: { customer: { profile: { name: "" }, enabled: false }, reference: 0 },
      body: { customerName: "", enabled: false, reference: 0 } },
    { input: { customer: { profile: null }, reference: false },
      body: { customerName: null, enabled: null, reference: false } },
    { input: { customer: [], reference: null },
      body: { customerName: null, enabled: null, reference: null } },
    { input: { customer: { profile: 7, enabled: 0 } },
      body: { customerName: null, enabled: 0, reference: null } },
    { input: { customer: { profile: { name: [null, false, 0] } } },
      body: { customerName: [null, false, 0], enabled: null, reference: null } },
    { input: {}, body: { customerName: null, enabled: null, reference: null } },
  ];
  const checks = [
    { file: "n8n-webhook.json", path: "migration-check", httpStatus: 201, body: { ok: true } },
    { file: "n8n-webhook-edit-fields.json", path: "migration-edit-fields", httpStatus: 202,
      body: { service: "migration", count: 3, active: false } },
    ...(nativeConverter ? [{
      file: "n8n-webhook-static-json.json", path: "migration-static-json", httpStatus: 202,
      body: { order: { lines: [{ sku: "A-1", quantity: 2 }], paid: false },
        tags: ["việt", 0], note: null, message: "" },
      rustOnly: true,
    }, {
      file: "n8n-webhook-last-all-entries.json", path: "migration-last-all-entries", httpStatus: 202,
      body: [{ order: { lines: [{ sku: "A-1", qty: 0 }], paid: false },
        labels: ["tiếng Việt", null, ""] }],
      rustOnly: true,
    }, {
      file: "n8n-webhook-response-all-items.json", path: "migration-response-all-items", httpStatus: 202,
      body: [{ service: "migration", count: 3, active: false }],
      rustOnly: true,
    }] : []),
    { file: "n8n-webhook-projection.json", path: "migration-project-field", httpStatus: 202,
      cases: projectionCases },
    { file: "n8n-webhook-multi-projection.json", path: "migration-project-fields", httpStatus: 202,
      cases: [
        { input: { ignored: true }, body: { "request-id": null, result: null, enabled: null } },
        { input: { id: "req-7", value: [0, false, null], enabled: false, ignored: true },
          body: { "request-id": "req-7", result: [0, false, null], enabled: false } },
        { input: { id: "", value: { nested: [false, 2] }, enabled: 0 },
          body: { "request-id": "", result: { nested: [false, 2] }, enabled: 0 } },
        { input: { id: null, value: "{{ 1 + 1 }}", enabled: true },
          body: { "request-id": null, result: "{{ 1 + 1 }}", enabled: true } },
      ] },
    { file: "n8n-webhook-nested-projection.json", path: "migration-nested-fields", httpStatus: 202,
      cases: nestedProjectionCases },
    { file: "n8n-webhook-direct-projection.json", path: "migration-direct-json", httpStatus: 202,
      cases: nestedProjectionCases },
    { file: "n8n-webhook-last-projection.json", path: "migration-last-json", httpStatus: 202,
      cases: nestedProjectionCases },
    { file: "n8n-webhook-last-node.json", path: "migration-last-node", httpStatus: 202,
      body: { service: "migration", count: 3, active: false } },
  ];
  for (const check of checks) {
    const fixtureURL = new URL(`./fixtures/${check.file}`, import.meta.url);
    const fixture = JSON.parse(await readFile(fixtureURL, "utf8"));
    const reference = check.rustOnly ? undefined : convertN8nExport(fixture);
    let converted = reference;
    if (nativeConverter) {
      const invoke = (command) => {
        const native = spawnSync(binary, [command, fileURLToPath(fixtureURL)], {
          cwd: dir,
          encoding: "utf8",
          env: { PATH: "", SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR },
          timeout: 5000,
        });
        assert.equal(native.status, 0, `${command} failed: ${native.stderr}`);
        return JSON.parse(native.stdout);
      };
      assert.deepEqual(invoke("audit-n8n"), auditN8nExport(fixture), `Native audit differs for ${check.file}`);
      converted = invoke("convert-n8n");
      if (!check.rustOnly) {
        assert.deepEqual(converted, reference, `Native converter differs for ${check.file}`);
      }
    }
    const imported = await post("/api/v1/flows/import", converted, cookie);
    assert.ok(imported.ok, `Import returned ${imported.status} for ${check.file}`);
    const { id, status } = await imported.json();
    assert.equal(status, "idle");
    assert.match(id, /^[a-f\d-]{36}$/i);
    const hookPath = `/hook/${id}/${check.path}`;
    const before = await post(hookPath, {});
    assert.ok(!before.ok, "Import alone must not expose a webhook");
    const started = await post(`/api/v1/flows/${id}/start`, {}, cookie);
    assert.ok(started.ok, `Start returned ${started.status} for ${check.file}`);
    const cases = check.cases ?? [{ input: { sample: true, service: "not-retained" }, body: check.body }];
    for (const item of cases) {
      const response = await post(hookPath, item.input);
      assert.equal(response.status, check.httpStatus);
      assert.match(response.headers.get("content-type"), /^application\/json\b/);
      assert.deepEqual(await response.json(), item.body);
    }
    console.log(`Converted, imported, started, and exercised ${check.file} in a disposable z8run server.`);
  }
} finally {
  if (app.exitCode === null) app.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(dir, { recursive: true, force: true });
}
