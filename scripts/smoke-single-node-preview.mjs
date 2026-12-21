import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";
import { mkdtemp, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { pathToFileURL } from "node:url";
import { spawn } from "node:child_process";
import { setTimeout as sleep } from "node:timers/promises";

assert.ok(process.argv[2], "Pass a z8run binary with embed-ui");
const { chromium } = await import(process.env.PLAYWRIGHT_CORE_PATH
  ? pathToFileURL(resolve(process.env.PLAYWRIGHT_CORE_PATH)).href : "playwright");
const scratch = await mkdtemp(join(tmpdir(), "z8-single-node-"));
const children = [];
const key = () => randomBytes(32).toString("hex");
async function listen() {
  const socket = createServer().listen(0,"127.0.0.1");
  await once(socket,"listening");
  const {port} = socket.address();
  await new Promise(done=>socket.close(done));
  return port;
}
async function launch(binary,args,vars,port,health) {
  const child=spawn(resolve(binary),args,{cwd:scratch,env:{PATH:"",HOME:process.env.HOME,SystemRoot:process.env.SystemRoot,WINDIR:process.env.WINDIR,...vars},stdio:["ignore","ignore","pipe"]});
  let diagnostic="";
  child.stderr.on("data", part => { diagnostic=(diagnostic+String(part)).slice(-2500); });
  children.push({child,end:once(child,"close")});
  const base="http://127.0.0.1:"+port;
  for(let i=0;i<115;i++){
    if(child.exitCode!==null) break;
    try { if((await fetch(base+health)).ok) return base; } catch {}
    await sleep(45);
  }
  throw Error("Synthetic local service unavailable: "+diagnostic);
}
let browser;
try {
  const port=await listen();
  const z8=await launch(process.argv[2],["--data-dir",join(scratch,"z8"),"serve","--bind","127.0.0.1","--port",String(port)],{Z8_NO_BROWSER:"1",Z8_EGRESS_POLICY:"strict"},port,"/api/v1/health");
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_EXECUTABLE,args:["--no-sandbox","--disable-dev-shm-usage"]});
  const page=await browser.newPage({locale:"en-US",viewport:{width:1280,height:850}});
  page.setDefaultTimeout(7000);
  assert.ok((await page.request.post(z8+"/auth/register",{data:{username:"node_preview",email:"node-preview@example.test",password:key()}})).ok());
  const node = {
    id:"limit",type:"z8node",position:{x:80,y:100},
    data:{type:"limit",label:"Limit fixture",config:{maxItems:1,keep:"first"},
      inputs:[{id:"input",name:"Input",type:"array"}],
      outputs:[{id:"output",name:"Output",type:"array"}]},
  };
  const made = await page.request.post(z8+"/api/v1/flows/import",{data:{export_format:1,flow:{
    name:"Isolated node fixture",canvas_nodes:[node],canvas_edges:[],
  }}});
  assert.ok(made.ok(), await made.text());
  const {id} = await made.json();
  const url = z8+"/api/v1/flows/"+id;
  const request = {nodeType:"limit",config:{maxItems:1},input:[1,2]};
  for (const [nodeType, config, input, expected] of [
    ["mapper", {mappings:[{from:"a",to:"mapped"}]}, {a:false}, [false]],
    ["remove-duplicates", {}, [1,1,"1",null,null], [[1,"1",null]]],
    ["split-out", {field:"lines",includeFields:"orderId"}, {orderId:"A",lines:["shared","second"]}, ["shared","second"]],
    ["json", {action:"parse"}, '{"quantity":0}', [0]],
  ]) {
    const ran = await page.request.post(url+"/node-preview",{data:{nodeType,config,input}});
    if (!ran.ok()) assert.fail(await ran.text());
    const result = await ran.json();
    const values = result.results.map(({value}) => nodeType === "mapper" ? value.mapped :
      nodeType === "split-out" ? value.item : nodeType === "json" ? value.quantity : value);
    assert.deepEqual(values,expected,nodeType);
  }
  const unknown = await page.request.post(url+"/node-preview",{data:{...request,nodeType:"http-request",config:{url:"http://127.0.0.1:9/never-called"}}});
  assert.equal(unknown.status(),400);
  const oversized = await page.request.post(url+"/node-preview",{data:{...request,input:"x".repeat(65_536)}});
  assert.equal(oversized.status(),413);
  const outsider = await browser.newContext();
  assert.equal((await outsider.request.post(url+"/node-preview",{data:request})).status(),401);
  assert.ok((await outsider.request.post(z8+"/auth/register",{data:{username:"other",email:"other@example.test",password:key()}})).ok());
  assert.equal((await outsider.request.post(url+"/node-preview",{data:request})).status(),404);
  await outsider.close();

  await page.goto(z8+"/flow/"+id);
  await page.getByRole("button",{name:"Tiếng Việt",exact:true}).click();
  await page.getByText("Limit fixture",{exact:true}).dblclick();
  await page.getByLabel("Số phần tử tối đa",{exact:true}).fill("2");
  await page.getByLabel("Giữ phần tử",{exact:true}).selectOption("last");
  await page.getByRole("button",{name:"Thử node",exact:true}).click();
  await page.getByLabel("Dữ liệu thử (JSON)",{exact:true}).fill("[1, 2, 3]");
  await page.getByRole("button",{name:"Chạy riêng node này",exact:true}).click();
  await page.getByText("Kết quả thử: 1 mục",{exact:true}).waitFor();
  assert.deepEqual(JSON.parse(await page.locator("pre").innerText()),[2,3]);
  await page.getByLabel("Dữ liệu thử (JSON)",{exact:true}).fill("[");
  await page.getByRole("button",{name:"Chạy riêng node này",exact:true}).click();
  await page.getByRole("alert").filter({hasText:"không phải JSON hợp lệ"}).waitFor();
  assert.equal(await page.locator("pre").count(),0);
  await page.setViewportSize({width:390,height:844});
  await page.getByRole("button",{name:"English",exact:true}).click();
  await page.getByLabel("Test data (JSON)",{exact:true}).fill("[4, 5, 6]");
  await page.getByRole("button",{name:"Run this node only",exact:true}).click();
  await page.getByText("Test result: 1 item(s)",{exact:true}).waitFor();
  assert.deepEqual(JSON.parse(await page.locator("pre").innerText()),[5,6]);
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  const stored = await (await page.request.get(url)).json();
  assert.deepEqual(stored.canvas_nodes[0].data.config,{maxItems:1,keep:"first"});
  assert.equal(stored.deployed,false);
  const history = await (await page.request.get(url+"/executions")).json();
  assert.deepEqual(history.executions,[]);
  console.log("Real Chromium: one node uses unsaved config on actual Rust runtime, doesn't save/publish/record, renders VI/EN and 390px. API denies anonymous, other owner, oversized and network node.");

} finally {
  if(browser) await browser.close();
  for(const {child} of children) if(child.exitCode===null&&child.signalCode===null) child.kill();
  await Promise.allSettled(children.map(x=>x.end));
  await rm(scratch,{recursive:true,force:true});
}
