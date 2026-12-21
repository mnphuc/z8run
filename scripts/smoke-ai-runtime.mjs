import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp,rm} from 'node:fs/promises';
import {createServer} from 'node:http';
import {join,resolve} from 'node:path';
import {tmpdir} from 'node:os';
import {setTimeout as sleep} from 'node:timers/promises';
assert.ok(process.argv[2], 'Usage: node smoke-ai-runtime.mjs <z8run binary>');
const bin=resolve(process.argv[2]);
const modelKey=randomBytes(24).toString('hex');
const dir=await mkdtemp(join(tmpdir(),'z8-runtime-llm-'));
const conversations=[];
let timeoutStarted;
const timeoutReached=new Promise(r=> timeoutStarted=r);
const event=text=>'data: '+JSON.stringify({choices:[{delta:{content:text}}]})+'\n\n';
const done='data: [DONE]\n\n';
const reply=async(res,...chunks)=>{
 for(const chunk of chunks.slice(0,-1)){res.write(chunk); await sleep(150)}
 res.end(chunks.at(-1))
}
const provider=createServer(async (req,res)=>{
 try {
   const requestChunks=[]; for await(const b of req) requestChunks.push(b);
   const json=JSON.parse(Buffer.concat(requestChunks).toString('utf8'));
   const mode=req.url?.split('/')[1];
   const prompt=json?.messages?.at(-1)?.content;
   conversations.push({mode,prompt,stream:json.stream,authorized:req.headers.authorization==='Bearer '+modelKey});
   if(req.method!=='POST'||!req.url?.endsWith('/chat/completions')) {res.writeHead(404).end();return}
   if(mode==='fail') {res.writeHead(429,{'content-type':'application/json'}).end('{"error":"synthetic-provider-quota"}');return}
   if(mode==='slow') {timeoutStarted(); await new Promise(r=>res.once('close',r));return}
   if(json.stream===false) { res.writeHead(200,{'content-type':'application/json'}).end(JSON.stringify({choices:[{message:{content:'Không dùng streaming'}}]})); return; }
   res.writeHead(200,{'content-type':'text/event-stream'});
   if(mode==='invalid') {res.end('data: not-json\n\ndata: [DONE]\n\n');return}
   if(mode==='split') {
     const full=Buffer.from(event('Đã kiểm thử'));
     const at=full.indexOf(Buffer.from('Đ'));
     assert.ok(at>=0);
     res.write(full.subarray(0,at+1));
     await sleep(160);
     res.write(full.subarray(at+1));
     await sleep(120);
     res.end('data: [DONE]\n\n');return;
   }
   if(mode==='ascii-json-cut') {
     const full=event('Ascii payload');
     const cut=full.indexOf('payload')+2;
     await reply(res,full.slice(0,cut),full.slice(cut),done);return;
   }
   if(mode==='prefix-cut') {await reply(res,'da',event('Prefix intact').slice(2),done);return}
   if(mode==='blank-boundary-cut') {
     const full=event('Whole data line');
     await reply(res,full.slice(0,-1),full.slice(-1),done);return;
   }
   if(mode==='crlf') {res.end(('\n'+event('Kiểm tra CRLF')+done+'\n').replaceAll('\n','\r\n'));return}
   if(mode==='empty-delta') {res.end('data: {"choices":[{"delta":{"content":""}}]}\n\n'+done);return}
   if(mode==='done-only') {res.end(done);return}
   if(mode==='valid-no-done') {res.end(event('No terminator'));return}
   if(mode==='done-then-data') {await reply(res,event('Before ')+done,event('AFTER marker'));return}
   if(mode==='partial-valid') {
     const mid=event('MIDDLE ');
     const cut=mid.indexOf('MIDDLE')+3;
     await reply(res,event('PREFIX '),mid.slice(0,cut),mid.slice(cut),event('SUFFIX')+done);return
   }
   if(mode==='ok') {res.end(event('Đã kiểm thử')+'data: [DONE]\n\n');return}
   res.end();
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
   const config={provider:'openai',model:'deterministic-fixture-model',baseUrl:'http://127.0.0.1:'+provider.address().port+'/'+mode,apiKey:key,timeout,...(stream===undefined?{}:{stream}),systemPrompt:'Return the synthetic fixture reply only.'};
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
 for(const mode of ['ok','fail','invalid','split','slow','missing','missing-vault','missing-prompt','ascii-json-cut','prefix-cut','blank-boundary-cut','crlf','empty-delta','done-only','valid-no-done','done-then-data','partial-valid']){
   const scenario=await saveAndStart(mode,{...(mode==='slow'?{timeout:400}:{}),...(mode==='missing'?{key:''}:mode==='missing-vault'?{key:'vault:runtime_missing'}:{})});
   const before=conversations.length;
   const hook='/hook/'+scenario.id+'/llm';
   let response;
   if(scenario.started.status===200) response=await req(hook,'POST',{prompt:mode==='missing-prompt'?'':'Dữ liệu kiểm thử, không có thông tin cá nhân.'});
   const history=await watchHistory(scenario.path);
   const denied=(await req(scenario.path+'/executions','GET',undefined,stranger)).status;
   assert.equal(denied,404);
   const requests=conversations.slice(before);
   results[mode]={started:scenario.started.status,startError:scenario.started.status===200?undefined:scenario.started.value,response:response?{status:response.status,body:response.value}:undefined,history,requests};
   console.log(JSON.stringify({case:mode,...results[mode]}));
 }
 assert.equal(results.ok.response?.status,200); assert.equal(results.ok.response?.body?.text,'Đã kiểm thử');
 for(const m of ['ok','fail','invalid','split','slow']) {assert.equal(results[m].requests.length,1);assert.equal(results[m].requests[0].authorized,true);assert.equal(results[m].requests[0].stream,true);assert.equal(results[m].requests[0].prompt,'Dữ liệu kiểm thử, không có thông tin cá nhân.')}
 const complete={split:'Đã kiểm thử','ascii-json-cut':'Ascii payload','prefix-cut':'Prefix intact','blank-boundary-cut':'Whole data line',crlf:'Kiểm tra CRLF','partial-valid':'PREFIX MIDDLE SUFFIX'};
 for(const [m,expected] of Object.entries(complete)) {assert.equal(results[m].response?.status,200,m);assert.equal(results[m].response?.body?.text,expected,m);}
 for(const m of ['fail','slow','invalid','empty-delta','done-only','valid-no-done']) assert.equal(results[m].response?.status,502,m);
 assert.equal(results['done-then-data'].response?.body?.text,'Before ');

 const unhandled=await saveAndStart('fail',{onlyResponse:true});
 const unhandledResult=await req('/hook/'+unhandled.id+'/llm','POST',{prompt:'Synthetic unhandled provider failure'});
 const failedHistory=await watchHistory(unhandled.path);
 assert.equal(unhandledResult.status,500, 'provider failure must not reach the success response');
 assert.equal(failedHistory.status,'error');
 const errorOnly=await saveAndStart('ok',{onlyError:true});
 const errorOnlyResult=await req('/hook/'+errorOnly.id+'/llm','POST',{prompt:'Synthetic valid provider success'});
 assert.notEqual(errorOnlyResult.status,502,'successful response must not reach explicit error edge');
 const attemptNonStreaming=await saveAndStart('ok',{stream:false});
 const requestsBefore=conversations.length;
 const attempted=await req('/hook/'+attemptNonStreaming.id+'/llm','POST',{prompt:'Synthetic stream flag false'});
 assert.equal(attempted.status,200);
 assert.equal(attempted.value.text,'Không dùng streaming');
 assert.deepEqual(conversations.slice(requestsBefore).map(x=>x.stream),[false]);
 const f=await saveAndStart('ok');
 assert.equal(f.started.status,200);
 assert.equal((await req(f.path+'/stop','POST',undefined,stranger)).status,404);
 assert.equal((await req(f.path+'/start','POST',undefined,stranger)).status,404);
 const remains=await req('/hook/'+f.id+'/llm','POST',{prompt:'synthetic owner hook still active'});
 assert.equal(remains.status,200);
 assert.equal((await req(f.path+'/stop','POST',undefined,owner)).status,200);
 const before=conversations.length;
 const stopped=await req('/hook/'+f.id+'/llm','POST',{prompt:'synthetic stopped'});
 assert.equal(stopped.status,404);assert.equal(conversations.length,before);
 console.log(JSON.stringify({stopped:{status:stopped.status,providerCalled:false}}));
} finally {
 if (app.exitCode===null&&app.signalCode===null) app.kill('SIGTERM');
 await closed;
 provider.closeAllConnections(); await new Promise(r=>provider.close(r)); await rm(dir,{recursive:true,force:true});
}
