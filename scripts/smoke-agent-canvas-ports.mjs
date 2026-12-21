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
const scratch = await mkdtemp(join(tmpdir(), "z8-agent-ports-"));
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
  assert.ok((await page.request.post(z8+"/auth/register",{data:{username:"agent_ports",email:"agent-ports@example.test",password:key()}})).ok());
  const portDef = (id,type="any") => ({id,name:id,type});
  const made = await page.request.post(z8+"/api/v1/flows/import",{data:{
    export_format:1,flow:{name:"Agent wiring fixture",canvas_nodes:[
      {id:"agent",type:"z8node",position:{x:60,y:120},data:{type:"ai-agent",label:"Review Agent",
        config:{},inputs:[portDef("input")],outputs:[portDef("response","object")]}},
      {id:"existing",type:"z8node",position:{x:420,y:290},data:{type:"debug",label:"Existing next step",
        config:{},inputs:[portDef("input")],outputs:[]}},
    ],canvas_edges:[]},
  }});
  assert.ok(made.ok(),await made.text());
  const {id}=await made.json();
  await page.goto(z8+"/flow/"+id);
  await page.getByRole("button",{name:"Tiếng Việt",exact:true}).click();
  const agent=page.locator('.react-flow__node[data-id="agent"]');
  for (const label of ["Phản hồi","Gọi công cụ","Lỗi"]) {
    await agent.getByRole("button",{name:"Thêm node sau cổng "+label,exact:true}).waitFor();
  }
  const from=await agent.locator('[data-handleid="response"]').boundingBox();
  const to=await page.locator('.react-flow__node[data-id="existing"] [data-handleid="input"]').boundingBox();
  assert.ok(from && to);
  await page.mouse.move(from.x+from.width/2,from.y+from.height/2);
  await page.mouse.down();
  await page.mouse.move(to.x+to.width/2,to.y+to.height/2,{steps:24});
  await page.mouse.up();
  await page.locator(".react-flow__edge").first().waitFor();
  for (const label of ["Gọi công cụ","Lỗi"]) {
    await agent.getByRole("button",{name:"Thêm node sau cổng "+label,exact:true}).click();
    await page.getByText("Review Agent · "+label,{exact:true}).waitFor();
    const search=page.getByRole("searchbox",{name:"Tìm node",exact:true});
    assert.equal(await search.evaluate((e)=>e===document.activeElement),true);
    await search.fill("ghi nhat ky thu");
    await page.getByRole("button",{name:"Thêm Ghi nhật ký thử",exact:true}).click();
  }
  await page.getByRole("button",{name:"Lưu bản nháp",exact:true}).click();
  await page.getByRole("button",{name:"Đã lưu bản nháp",exact:true}).waitFor();
  const flow=await (await page.request.get(z8+"/api/v1/flows/"+id)).json();
  assert.equal(flow.deployed,false);
  assert.equal(flow.canvas_nodes.length,4);
  assert.deepEqual(flow.canvas_edges.map(e=>[e.source,e.sourceHandle,e.targetHandle]).sort(),
    [["agent","error","input"],["agent","response","input"],["agent","tool_call","input"]]);
  assert.equal(flow.canvas_edges.find(e=>e.sourceHandle==="response").target,"existing");
  await page.getByRole("button",{name:"English",exact:true}).click();
  await agent.getByRole("button",{name:"Add node after Error",exact:true}).waitFor();
  await page.reload();
  await page.locator(".react-flow__edge").nth(2).waitFor();
  assert.equal(await page.locator(".react-flow__edge").count(),3);
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  console.log("Chromium: Agent missing-port recovery; dragged Response; plus added distinct Tool Call/Error actions; save/reopen exact port IDs; VI/EN and 390px; no run or deployment.");

} finally {
  if(browser) await browser.close();
  for(const {child} of children) if(child.exitCode===null&&child.signalCode===null) child.kill();
  await Promise.allSettled(children.map(x=>x.end));
  await rm(scratch,{recursive:true,force:true});
}
