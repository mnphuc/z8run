import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp,rm} from 'node:fs/promises';
import {createServer} from 'node:http';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {setTimeout as sleep} from 'node:timers/promises';
assert.ok(process.argv[2], 'Usage: node smoke-ai-runtime-providers.mjs <z8run binary>');
const bin=resolve(process.argv[2]);
const modelKey=randomBytes(24).toString('hex');
const dir=await mkdtemp(join(tmpdir(),'z8-runtime-llm-'));
const conversations=[];
const sent=[];
const marker='do not expose provider detail';
const seed='Đã nhận đủ Tiếng Việt';
const provided = {
  anthropic: {
    path:'/messages',
    type:'text/event-stream',
    first: 'data: '+JSON.stringify({type:'content_block_delta',delta:{type:'text_delta',text:seed}})+'\r\n\r\n',
    end: 'data: {"type":"message_stop"}\r\n\r\n',
    malformed: 'data: {"type":"content_block_delta","delta":{"type":"text_delta"}}\n\n',
    plain: {content:[{type:'thinking',thinking:'discard me'},{type:'text',text:'Đã nhận đủ '},{type:'text',text:'Tiếng Việt'}]},
    empty: {content:[{type:'thinking',thinking:'not a text reply'}]}
  },
  ollama: {
    path:'/api/chat',
    type:'application/x-ndjson',
    first: JSON.stringify({done:false,message:{content:seed}})+'\r\n',
    end: '{"done":true,"message":{"content":""}}',
    malformed: '{"done":false}\n',
    plain:{done:true,message:{content:seed}},
    empty:{done:true,message:{content:''}}
  }
};
const provider=createServer(async(req,res)=>{
  try {
    let raw=''; for await (const b of req) raw+=b;
    const body=JSON.parse(raw);
    const [providerName, mode]=req.url.split('/')[1].split('_');
    const cfg=provided[providerName];
    assert(req.url.endsWith(cfg.path));
    assert.equal(req.method,'POST');
    if(providerName==='anthropic') {
      assert.equal(req.headers['x-api-key'],modelKey);
      assert.equal(req.headers['anthropic-version'],'2023-06-01');
    }
    sent.push({providerName,mode,stream:body.stream});
    if(mode==='limit') {
      res.writeHead(429,{'content-type':'application/json'}).end(JSON.stringify({error:marker})); return;
    }
    if(mode==='plain'||mode==='empty') {
      res.writeHead(200,{'content-type':'application/json'});
      res.end(JSON.stringify(cfg[mode])); return;
    }
    assert.equal(body.stream,true);
    res.writeHead(200,{'content-type':cfg.type});
    const bytes=Buffer.from(cfg.first);
    const pos=bytes.indexOf(Buffer.from('Đ'));
    assert.ok(pos>=0);
    res.write(bytes.subarray(0,pos+1)); await sleep(100);
    res.write(bytes.subarray(pos+1)); await sleep(100);
    res.end(mode==='malformed' ? cfg.malformed+cfg.end : mode==='truncated' ? '' : cfg.end);
  } catch(e) {res.destroy(e)}
}).listen(0,'127.0.0.1');
await once(provider,'listening');
const probe=createServer().listen(0,'127.0.0.1');
await once(probe,'listening');const port=probe.address().port;
await new Promise(r=>probe.close(r));
const api='http://127.0.0.1:'+port;
const app=spawn(bin,['--data-dir',join(dir,'data'),'serve','--bind','127.0.0.1','--port',String(port)],{cwd:dir,env:{PATH:process.env.PATH,SystemRoot:process.env.SystemRoot,WINDIR:process.env.WINDIR,TEMP:dir,TMP:dir,HOME:dir,Z8_DATA_DIR:join(dir,'data'),Z8_NO_BROWSER:'1',Z8_HOOK_TIMEOUT_SECS:'2',Z8_EGRESS_POLICY:'strict',Z8_EGRESS_ALLOW:'127.0.0.1'},stdio:['ignore','ignore','pipe']});
let runtimeDiagnostics=''; app.stderr.on('data', b => { runtimeDiagnostics=(runtimeDiagnostics+String(b)).slice(-6000); });
const closed=once(app,'close');
const req=async(path,method='GET',body,cookie)=>{
 const res=await fetch(api+path,{method,headers:{...(body!==undefined?{'content-type':'application/json'}:{}),...(cookie?{cookie}:{})},...(body!==undefined?{body:JSON.stringify(body)}:{}),signal:AbortSignal.timeout(6000)});
 return {status:res.status,value:await res.text().then(x=>{try{return JSON.parse(x)}catch{return x}}),cookie:res.headers.getSetCookie().find(x=>x.startsWith('z8_session='))?.split(';')[0]};
};
const node=(id,type,config)=>({id,data:{type,config,label:id}});
const edge=(source,target,sourceHandle='output')=>({source,target,sourceHandle});
const results={};
try {
 await once(app,'spawn');let healthy=false;
 for(let i=0;i<250;i++){try{if((await req('/api/v1/health')).status===200){healthy=true;break}}catch{}await sleep(40)}
 assert.ok(healthy,'runtime health: '+runtimeDiagnostics);
 const register=async(kind)=>{ const r=await req('/auth/register','POST',{username:kind,email:kind+'@example.test',password:randomBytes(18).toString('hex')+'!A9'}); assert.equal(r.status,200,JSON.stringify(r)); assert.ok(r.cookie);return r.cookie};
 const owner=await register('ownerai');const stranger=await register('otherai');
 assert.equal((await req('/api/v1/vault','POST',{key:'runtime_mock_key',value:modelKey},owner)).status,200);
 const saveAndStart=async(mode,{key='vault:runtime_mock_key',timeout=2400,onlyResponse=false,onlyError=false,stream}={})=>{
   const flow=await req('/api/v1/flows','POST',{name:'synthetic LLM '+mode},owner);
   assert.equal(flow.status,200,JSON.stringify(flow));
   const path='/api/v1/flows/'+flow.value.id;
   const config={provider:mode.split('_')[0],model:'deterministic-fixture-model',baseUrl:'http://127.0.0.1:'+provider.address().port+'/'+mode,apiKey:key,timeout,...(stream===undefined?{}:{stream}),systemPrompt:'Return the synthetic fixture reply only.'};
   const saved=await req(path,'PUT',{canvas_nodes:[
    node('intake','webhook-trigger',{method:'POST',path:'/llm'}),node('field','function',{template:{prompt:'{body.prompt}'}}),
    node('llm','llm',config),node('good','http-out',{statusCode:200}),node('bad','http-out',{statusCode:502})
   ],canvas_edges:[edge('intake','field'),edge('field','llm'),...(onlyError?[]:[edge('llm','good','response')]),...(onlyResponse?[]:[edge('llm','bad','error')])]},owner);
   assert.equal(saved.status,200,JSON.stringify(saved));
   return {id:flow.value.id,path,started:await req(path+'/start','POST',undefined,owner)};
 };
 const watchHistory=async(path)=>{
   for(let i=0;i<100;i++){const r=await req(path+'/executions','GET',undefined,owner);
   assert.equal(r.status,200);const terminal=r.value.executions?.find(x=>x.status!=='running');if(terminal) return {status:terminal.status,error:terminal.error,noTriggerPayload:terminal.no_trigger_payload};
   await sleep(20)}
   return {};
 };
 for(const providerName of Object.keys(provided)) for(const mode of ['split','truncated','malformed','plain','empty','limit']) {
   const scenario=await saveAndStart(providerName+'_'+mode,{stream:!['plain','empty','limit'].includes(mode)});
   assert.equal(scenario.started.status,200,JSON.stringify(scenario));
   const response=await req('/hook/'+scenario.id+'/llm','POST',{prompt:'Synthetic provider fixture'});
   const expected=['plain','split'].includes(mode);
   assert.equal(response.status,expected ? 200 : 502,JSON.stringify(response));
   if (expected) assert.equal(response.value.text,seed);
   if (mode==='limit') {
     assert.match(response.value.error,/API error \(429\)/);
     assert.ok(!JSON.stringify(response.value).includes(marker));
   }
   assert.deepEqual(sent.at(-1),{providerName,mode,stream:!['plain','empty','limit'].includes(mode)});
   console.log(providerName,mode,response.status);
 }
} finally {
 if (app.exitCode===null&&app.signalCode===null) app.kill('SIGTERM');
 await closed;
 provider.closeAllConnections(); await new Promise(r=>provider.close(r)); await rm(dir,{recursive:true,force:true});
}
