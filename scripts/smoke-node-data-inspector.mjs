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
const scratch = await mkdtemp(join(tmpdir(), "z8-node-inspector-"));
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
  assert.ok((await page.request.post(z8+"/auth/register",{data:{username:"inspector",email:"inspector@example.test",password:key()}})).ok());
  const ports = (ids) => ids.map((id) => ({id,name:id,type:"any"}));
  const node = (id, kind, config, input, output, x) => ({
    id,type:"z8node",position:{x,y:100},
    data:{type:kind,label:id,config,inputs:ports(input),outputs:ports(output)}
  });
  const create = async (name, sourceValue) => {
    const made = await page.request.post(z8+"/api/v1/flows/import",{data:{export_format:1,flow:{
      name,canvas_nodes:[
        node("Fixture Input","function",{outputValue:sourceValue},[],["output"],10),
        node("Map Code","mapper",{mappings:[{from:"orderId",to:"code"}]},["input"],["output"],255),
        node("Inspect","debug",{},["input"],[],500),
      ],
      canvas_edges:[
        ["Fixture Input","Map Code"],["Map Code","Inspect"],
      ].map(([source,target],i)=>({id:"edge"+i,source,target,sourceHandle:"output",targetHandle:"input"})),
    }}});
    assert.ok(made.ok(), await made.text());
    return (await made.json()).id;
  };
  const id=await create("Inspector fixture", {orderId:"A101",token:"synthetic-test-marker"});
  const other=await create("Other inspector fixture", {orderId:"B999"});
  await page.goto(z8+"/flow/"+id);
  await page.getByRole("button",{name:"Tiếng Việt",exact:true}).click();
  await page.getByText("Đã kết nối sự kiện",{exact:true}).waitFor();
  await page.getByText("Map Code",{exact:true}).dblclick();
  await page.getByRole("button",{name:"Đầu vào",exact:true}).click();
  await page.getByText("Chưa có mẫu cho node này.",{exact:false}).waitFor();
  await page.getByRole("button",{name:"Chạy ngay",exact:true}).click();
  await page.locator("pre").filter({hasText:'"orderId": "A101"'}).waitFor();
  assert.ok((await page.locator("pre").filter({hasText:'"orderId": "A101"'}).innerText()).includes("[REDACTED]"));
  assert.equal(await page.getByText("synthetic-test-marker",{exact:false}).count(),0);
  await page.getByRole("button",{name:"Đầu ra",exact:true}).click();
  await page.locator("pre").filter({hasText:'"code": "A101"'}).waitFor();
  await page.getByRole("button",{name:"Bảng",exact:true}).click();
  const table=page.getByRole("table",{name:"Bảng dữ liệu mẫu"});
  await table.getByRole("columnheader",{name:"code",exact:true}).waitFor();
  await table.getByRole("cell",{name:'"A101"',exact:true}).waitFor();
  await page.getByRole("button",{name:"Đầu vào",exact:true}).click();
  await table.getByRole("cell",{name:'"[REDACTED]"',exact:true}).waitFor();
  assert.equal(await page.getByText("synthetic-test-marker",{exact:false}).count(),0);
  await page.getByRole("button",{name:"Đầu ra",exact:true}).click();
  await page.setViewportSize({ width:390, height:844 });
  assert.equal(await page.getByRole("button",{name:"Đầu ra",exact:true}).isVisible(),true);
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await page.getByRole("button",{name:"English",exact:true}).click();
  await page.getByRole("button",{name:"Table",exact:true}).waitFor();
  await page.getByRole("button",{name:"JSON",exact:true}).click();
  await page.locator("pre").filter({hasText:'"code": "A101"'}).waitFor();
  await page.getByRole("button",{name:"Parameters",exact:true}).click();
  await page.getByLabel("Node name",{exact:true}).waitFor();
  await page.goto(z8+"/flow/"+other);
  await page.getByText("Map Code",{exact:true}).dblclick();
  await page.getByRole("button",{name:"Output",exact:true}).click();
  await page.getByText("No samples for this node yet.",{exact:false}).waitFor();
  assert.equal(await page.getByText('"code": "A101"',{exact:false}).count(),0);
  console.log("Chromium: real Run to per-node JSON and Table inputs/outputs, verified redaction, responsive 390px, bilingual tabs and no cross-flow samples.");
} finally {
  if(browser) await browser.close();
  for(const {child} of children) if(child.exitCode===null&&child.signalCode===null) child.kill();
  await Promise.allSettled(children.map(x=>x.end));
  await rm(scratch,{recursive:true,force:true});
}
