import assert from "node:assert/strict";
import { createHmac, randomBytes } from "node:crypto";
import { once } from "node:events";
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { convertN8nExport } from "./convert-n8n.mjs";

assert.ok(process.argv[2], "Usage: node scripts/smoke-facebook-webhook.mjs /path/to/z8run");
const listener = net.createServer().listen({ host: "127.0.0.1", port: 0 });
await once(listener, "listening");
const { port } = listener.address();
await new Promise((done) => listener.close(done));

const directory = await mkdtemp(join(tmpdir(), "z8run-facebook-webhook-"));
const app = spawn(resolve(process.argv[2]), ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: directory,
  env: { PATH: process.env.PATH, Z8_DATA_DIR: directory, Z8_NO_BROWSER: "1" },
  stdio: "ignore",
});
const spawned = once(app, "spawn");
const closed = once(app, "close");

const request = (path, options) =>
  fetch("http://127.0.0.1:" + port + path, { signal: AbortSignal.timeout(5000), ...options });
const post = (path, body, cookie) =>
  request(path, {
    method: "POST",
    headers: { "content-type": "application/json", ...(cookie ? { cookie } : {}) },
    body: JSON.stringify(body),
  });
const putCred = async (cookie, key, value) => {
  const stored = await post("/api/v1/vault", { key, value }, cookie);
  assert.ok(stored.ok);
};
const random = () => randomBytes(24).toString("hex");
const page = "9221";
const fixture = JSON.parse(await readFile(new URL("./fixtures/n8n-webhook.json", import.meta.url), "utf8"));

try {
  await spawned;
  let ready = false;
  for (let i = 0; i < 100 && app.exitCode === null; i++) {
    try {
      if ((await request("/api/v1/health")).ok) {
        ready = true;
        break;
      }
    } catch {}
    await sleep(100);
  }
  assert.ok(ready);
  async function owner(username, secret, token) {
    const registered = await post("/auth/register", {
      email: username + "@example.test",
      username,
      password: "A1!" + random(),
    });
    assert.ok(registered.ok);
    const cookie = registered.headers.getSetCookie().find((s) => s.startsWith("z8_session="))?.split(";")[0];
    assert.ok(cookie);
    await putCred(cookie, "test-meta-sign", secret);
    await putCred(cookie, "test-meta-verify", token);
    return cookie;
  }

  async function imported(cookie, overrides = {}) {
    const canvas = convertN8nExport(fixture);
    const webhook = canvas.flow.canvas_nodes.find(({ data }) => data.type === "webhook" || data.type === "webhook-trigger");
    assert.ok(webhook);
    Object.assign(webhook.data.config, {
      path: "/facebook-example",
      method: "POST",
      authType: "facebook-page",
      authToken: "vault:test-meta-sign",
      facebookVerifyToken: "vault:test-meta-verify",
      facebookPageId: page,
      ...overrides,
    });
    const imported = await post("/api/v1/flows/import", canvas, cookie);
    assert.ok(imported.ok);
    const { id } = await imported.json();
    return { id, path: "/hook/" + id + "/facebook-example" };
  }

  const token1 = random();
  const token2 = random();
  const secret1 = random();
  const secret2 = random();
  const cookie1 = await owner("webhook-a", secret1, token1);
  const cookie2 = await owner("webhook-b", secret2, token2);
  const flow = await imported(cookie1);
  const query = (token) => "?" + new URLSearchParams({
    "hub.mode": "subscribe", "hub.verify_token": token, "hub.challenge": "42291",
  });
  assert.equal((await request(flow.path + query(token1))).status, 404);
  const start = await post("/api/v1/flows/" + flow.id + "/start", {}, cookie1);
  assert.ok(start.ok, await start.text().catch(() => ""));
  // Make a new GET rather than passing the callback challenge to the engine.
  const allowed = await request(flow.path + query(token1));
  assert.equal(allowed.status, 200);
  assert.equal(await allowed.text(), "42291");
  assert.equal((await request(flow.path + query(token2))).status, 403);
  assert.equal((await request(flow.path + query(token1).replace("subscribe", "other"))).status, 403);
  assert.equal((await request(flow.path + "/unknown" + query(token1))).status, 404);

  const content = {
    object: "page", entry: [{
      id: page,
      messaging: [
        { sender: { id: "1234" }, recipient: { id: page }, message: { mid: "m_42", text: "Xin chào" } },
      ],
      changes: [{
        field: "feed", value: {
          item: "comment", verb: "add", from: { id: "333" }, comment_id: "112_223",
          post_id: page + "_112", message: "Bình luận",
        },
      }],
    }],
  };

  const signed = (raw, secret = secret1) => "sha256=" + createHmac("sha256", secret).update(raw).digest("hex");
  const send = (raw, signature, extra = {}) => request(flow.path + "?private=not-forwarded", {
    method: "POST",
    headers: { "content-type": "application/json",
      ...(signature ? { "x-hub-signature-256": signature } : {}), ...extra },
    body: raw,
  });
  const raw = JSON.stringify(content, null, 2);
  assert.equal((await send(raw, null)).status, 401);
  assert.equal((await send(raw, null, { "x-signature": signed(raw) })).status, 401);
  assert.equal((await send(raw, signed(raw, secret2))).status, 401);
  assert.equal((await send(raw + " ", signed(raw))).status, 401);
  assert.equal((await send("{", signed("{"))).status, 400);
  const ignored = JSON.stringify({ object: "page", entry: [{ id: "100", messaging: content.entry[0].messaging }] });
  assert.equal((await send(ignored, signed(ignored))).status, 200);
  const history = async () => {
    const result = await request("/api/v1/flows/" + flow.id + "/executions", { headers: { cookie: cookie1 } });
    assert.ok(result.ok);
    return (await result.json()).executions;
  };
  assert.equal((await history()).length, 0, "validation and ignored deliveries must not run the workflow");
  const accepted = await send(raw, signed(raw));
  assert.equal(accepted.status, 200);
  assert.equal(await accepted.text(), "EVENT_RECEIVED");

  let executions = [];
  for (let i = 0; i < 30 && executions.length === 0; i++) {
    executions = await history();
    if (!executions.length) await sleep(100);
  }
  assert.equal(executions.length, 1);
  assert.equal((await post("/api/v1/flows/" + flow.id + "/stop", {}, cookie1)).status, 200);
  assert.equal((await send(raw, signed(raw))).status, 404);

  const misconfigured = await imported(cookie2, { authToken: "not-a-vault-key" });
  assert.equal((await post("/api/v1/flows/" + misconfigured.id + "/start", {}, cookie2)).status, 400);
  console.log("Meta webhook: challenge, Vault ownership, exact-body authentication, filtering, deployed workflow and Stop passed");
} finally {
  if (app.exitCode === null) app.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(directory, { recursive: true, force: true });
}
