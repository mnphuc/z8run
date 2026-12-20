import assert from "node:assert/strict";
import { createHmac, randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";
import { convertN8nExport } from "./convert-n8n.mjs";

const base = process.env.Z8_BROWSER_TEST_BASE || "http://127.0.0.1:47531";
assert.equal(new URL(base).hostname, "127.0.0.1", "test is local-only");
const browser = await chromium.launch({ executablePath: process.env.Z8_CHROMIUM || undefined });
const uid = randomUUID().replaceAll("-", "").slice(0, 12);
const secrets = {
  page: randomUUID(),
  app: randomUUID(),
  verify: randomUUID(),
};
try {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  page.setDefaultTimeout(12000);
  await page.goto(base + "/register");
  await page.locator("#register-email").fill("facebook-ui-" + uid + "@example.test");
  await page.locator("#register-username").fill("u" + uid);
  await page.locator("#register-password").fill("A7!" + randomUUID());
  await page.getByRole("button", { name: "Create account" }).click();
  await page.getByRole("button", { name: "New Flow" }).waitFor();

  const addVaultKey = async (label, key, secret, open = true) => {
    const menu = page.getByRole("button", { name: label, exact: true });
    if (open) await menu.click();
    const picker = menu.locator("..");
    await picker.getByRole("button", { name: "New credential", exact: true }).click();
    await picker.getByPlaceholder("Key name (e.g. openai-api-key)").fill(key);
    const value = picker.getByPlaceholder("Secret value", { exact: true });
    assert.equal(await value.getAttribute("type"), "password");
    await value.fill(secret);
    const submitted = page.waitForResponse(r => r.url().endsWith("/api/v1/vault") && r.request().method() === "POST");
    await picker.getByRole("button", { name: "Save", exact: true }).click();
    assert.ok((await submitted).ok());
    await menu.getByText(key, { exact: true }).waitFor();
  };
  const save = async () => {
    const saved = page.waitForResponse(r => r.url().includes("/api/v1/flows/") && r.request().method() === "PUT");
    await page.getByRole("button", { name: "Save", exact: true }).first().click();
    const res = await saved;
    assert.ok(res.ok(), "workflow save");
    const persisted = await page.request.get(res.url());
    assert.ok(persisted.ok(), "read persisted workflow");
    return persisted.json();
  };

  // Verify a Page token can be created inline and only its reference is saved.
  await page.getByRole("button", { name: "New Flow" }).click();
  await page.getByPlaceholder("Flow name...").fill("Facebook Page credentials");
  await page.getByRole("button", { name: "Create", exact: true }).click();
  await page.waitForURL("**/flow/*");
  const canvas = page.locator(".react-flow__pane");
  await canvas.waitFor();
  const transfer = await page.evaluateHandle(() => {
    const data = new DataTransfer();
    data.setData("application/z8run-node", "facebook-pages");
    return data;
  });
  const box = await canvas.boundingBox();
  await canvas.dispatchEvent("drop", { dataTransfer: transfer, clientX: box.x + 250, clientY: box.y + 180 });
  const facebook = page.locator(".react-flow__node").filter({ hasText: "Facebook Pages" });
  await facebook.dblclick();
  assert.equal(await page.getByRole("button", { name: "Manual", exact: true }).count(), 0);
  const pageKey = "mock-page-" + uid;
  await addVaultKey("Facebook Page access token", pageKey, secrets.page);
  const savedPage = await save();
  assert.equal(savedPage.canvas_nodes[0].data.config.token, "vault:" + pageKey);
  assert.ok(!JSON.stringify(savedPage).includes(secrets.page));
  await page.reload();
  await facebook.dblclick();
  await page.getByRole("button", { name: "Facebook Page access token", exact: true }).getByText(pageKey).waitFor();

  // Use a synthetic imported fixture to provide a normal trigger→response flow.
  const fixture = JSON.parse(await readFile(new URL("./fixtures/n8n-webhook.json", import.meta.url), "utf8"));
  const layout = convertN8nExport(fixture);
  const imported = await page.request.post(base + "/api/v1/flows/import", { data: layout });
  assert.ok(imported.ok());
  const id = (await imported.json()).id;
  await page.goto(base + "/flow/" + id);
  const trigger = page.locator(".react-flow__node").filter({ hasText: "webhook-trigger" });
  await trigger.dblclick();
  await page.locator("select[name=method]").selectOption("GET");
  const auth = page.getByRole("combobox", { name: "Webhook authentication" });
  await auth.selectOption("facebook-page");
  await page.getByText("GET to verify, POST to receive events").waitFor();
  assert.equal(await page.locator("select[name=method]").count(), 0);
  await page.getByRole("textbox", { name: "Facebook Page ID" }).fill("9221");
  const appKey = "mock-app-" + uid;
  const verifyKey = "mock-verify-" + uid;
  await addVaultKey("Meta App Secret", appKey, secrets.app);
  const verifyMenu = page.getByRole("button", { name: "Facebook Verification Token", exact: true });
  await verifyMenu.click();
  assert.equal(await verifyMenu.locator("..").getByRole("button", { name: appKey, exact: true }).count(), 0);
  await addVaultKey("Facebook Verification Token", verifyKey, secrets.verify, false);
  await page.getByText("Configuration entered.", { exact: false }).waitFor();
  const callback = await page.getByLabel("Published callback URL").inputValue();
  assert.ok(callback.startsWith(base + "/hook/" + id + "/"));
  assert.ok(!Object.values(secrets).some(secret => callback.includes(secret)));
  const savedHook = await save();
  const config = savedHook.canvas_nodes.find(n => n.data.type === "webhook-trigger").data.config;
  assert.equal(config.method, "POST");
  assert.equal(config.authToken, "vault:" + appKey);
  assert.equal(config.facebookVerifyToken, "vault:" + verifyKey);
  assert.ok(!Object.values(secrets).some(secret => JSON.stringify(savedHook).includes(secret)));
  await page.reload();
  await trigger.dblclick();
  assert.equal(await auth.inputValue(), "facebook-page");
  await page.getByRole("button", { name: "Meta App Secret" }).getByText(appKey).waitFor();
  await page.getByRole("button", { name: "Facebook Verification Token" }).getByText(verifyKey).waitFor();

  const deployed = page.waitForResponse(r => r.url().endsWith("/api/v1/flows/" + id + "/start"));
  await page.getByRole("button", { name: "Deploy", exact: true }).click();
  assert.ok((await deployed).ok(), "UI deploy");
  const query = new URLSearchParams({
    "hub.mode": "subscribe", "hub.verify_token": secrets.verify, "hub.challenge": "42291",
  });
  const challenge = await page.request.get(callback + "?" + query);
  assert.equal(challenge.status(), 200);
  assert.equal(await challenge.text(), "42291");
  const raw = JSON.stringify({ object: "page", entry: [{ id: "9221", messaging: [{
    sender: { id: "1234" }, recipient: { id: "9221" }, message: { mid: "synthetic-id", text: "Xin chào" },
  }] }] });
  const sign = "sha256=" + createHmac("sha256", secrets.app).update(raw).digest("hex");
  const accepted = await page.request.post(callback, {
    data: raw,
    headers: { "content-type": "application/json", "x-hub-signature-256": sign },
  });
  assert.equal(accepted.status(), 200);
  assert.equal(await accepted.text(), "EVENT_RECEIVED");
  const stopped = await page.request.post(base + "/api/v1/flows/" + id + "/stop");
  assert.ok(stopped.ok());
  console.log("Editor: Vault-only token, two distinct webhook credentials, save/reopen/deploy, loopback challenge and signed event passed");
} finally {
  await browser.close();
}
