import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const binary = process.argv[2];
assert.ok(binary, "Usage: node scripts/smoke-remove-duplicates.mjs /path/to/z8run");
const cases = [
  { config: {}, input: [null, 0, false, 0, [0, 1], [1, 0], [0, 1], null, {b:2,a:1},{a:1,b:2}],
    expected: [null, 0, false, [0, 1], [1, 0], {a:1,b:2}] },
  { config: {dedupeField:"sku"}, input: [{sku:1,label:"first"}, {sku:1,label:"later"}, {sku:"1"}, {sku:null}, {sku:null,extra:1}],
    expected: [{sku:1,label:"first"}, {sku:"1"}, {sku:null}] },
  { config: {}, input: [], expected: [] },
  { config: {dedupeField:"sku"}, input: [{sku:null},{}], status: 500 },
];
const listener = createServer().listen(0, "127.0.0.1");
await once(listener, "listening");
const {port} = listener.address();
await new Promise((done) => listener.close(done));
const dir = await mkdtemp(join(tmpdir(), "z8-dedupe-smoke-"));
const base = `http://127.0.0.1:${port}`;
const child = spawn(resolve(binary), ["serve", "--bind", "127.0.0.1", "--port", String(port)], {
  cwd: dir,
  env: {PATH:"", SystemRoot:process.env.SystemRoot, WINDIR:process.env.WINDIR,
    Z8_DATA_DIR:dir, Z8_NO_BROWSER:"1", Z8_EGRESS_POLICY:"strict"},
  stdio:"ignore",
});
const closed = once(child,"close");
let cookie;
function request(path, method="GET", data, auth=true) {
  return fetch(base+path, {method, signal:AbortSignal.timeout(5000), headers:{
    ...(data===undefined?{}:{"content-type":"application/json"}),
    ...(auth&&cookie?{cookie}:{}),
  }, ...(data===undefined?{}:{body:JSON.stringify(data)})});
}
const portDef = (id, type) => ({id, name:id, type});
const canvas = (config) => ({
  export_format:1,
  flow:{
    name:"Synthetic Remove Duplicates flow",
    canvas_nodes:[
      ["start","webhook-trigger",{path:"/dedupe",method:"POST",authType:"none"},[],[portDef("output","object")]],
      ["extract","json",{action:"extract",path:"body.items"},[portDef("input","any")],[portDef("output","any")]],
      ["dedupe","remove-duplicates",config,[portDef("input","array")],[portDef("output","array")]],
      ["out","http-out",{statusCode:200},[portDef("input","any")],[]],
    ].map(([id,type,config,inputs,outputs],i)=>({id,type:"z8node",position:{x:i*200,y:0},data:{type,label:type,config,inputs,outputs}})),
    canvas_edges:[
      ["start","extract"],["extract","dedupe"],["dedupe","out"],
    ].map(([source,target])=>({id:`${source}-${target}`,source,target,sourceHandle:"output",targetHandle:"input"})),
  },
});
try {
  let ready=false;
  for(let i=0;i<100&&child.exitCode===null;i++){
    try {if((await request("/api/v1/health")).ok){ready=true;break;}}catch{}
    await sleep(60);
  }
  assert.ok(ready,"Disposable z8run could not start");
  const created=await request("/auth/register","POST",{username:"dedupe_fixture",email:"dedupe@example.test",password:randomBytes(24).toString("hex")});
  assert.ok(created.ok);
  cookie=created.headers.getSetCookie().find((value)=>value.startsWith("z8_session="))?.split(";")[0];
  assert.ok(cookie);
  for(const fixture of cases){
    const importResult=await request("/api/v1/flows/import","POST",canvas(fixture.config));
    assert.ok(importResult.ok, `import: ${await importResult.clone().text()}`);
    const {id,status}=await importResult.json();
    assert.equal(status,"idle");
    const hook=`/hook/${id}/dedupe`;
    const before=await request(hook,"POST",{items:fixture.input},false);
    assert.ok(!before.ok,"Import must not publish");
    const start=await request(`/api/v1/flows/${id}/start`,"POST",{});
    assert.ok(start.ok, `start: ${await start.clone().text()}`);
    const reply=await request(hook,"POST",{items:fixture.input},false);
    assert.equal(reply.status,fixture.status ?? 200);
    if (reply.ok) assert.deepEqual(await reply.json(),fixture.expected,JSON.stringify(fixture.config));
  }
  console.log(`${cases.length} cases: z8run Rust webhook checks verified stable results and missing-field failure.`);
} finally {
  if(child.exitCode===null) child.kill("SIGKILL");
  try { await closed; } catch {}
  await rm(dir,{recursive:true,force:true});
}
