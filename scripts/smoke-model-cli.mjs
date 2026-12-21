import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

assert.equal(process.platform, 'linux');
assert.ok(process.argv[2] && process.argv[3], 'Usage: node smoke-model-cli.mjs <z8run binary> <test double binary>');
const bin=resolve(process.argv[2]);
const fake=resolve(process.argv[3]);
const tmp=await mkdtemp(join(tmpdir(),'z8-model-cli-smoke-'));
const children=[];
const secret=()=> randomBytes(32).toString('hex');
const request=async(url,{method='GET',body,cookie,bearer}={})=>{
  const r=await fetch(url, {
    method,body:body===undefined?undefined:JSON.stringify(body),
    headers:{'content-type':'application/json',...(cookie?{cookie}:{}),...(bearer?{authorization:'Bearer '+bearer}:{})},
    signal:AbortSignal.timeout(7000),
  });
  const raw=await r.text();
  let json;
  try {json=JSON.parse(raw)} catch {}
  return {status:r.status,json,raw,cookie:r.headers.getSetCookie().find(x=>x.startsWith('z8_session='))?.split(';')[0]};
};
const port=async()=>{
  const s=createServer().listen(0,'127.0.0.1');
  await once(s,'listening');
  const p=s.address().port;
  await new Promise(r=>s.close(r));
  return p;
};
const launch=(args,env)=>{
  const child=spawn(bin,args,{env,cwd:tmp,stdio:['ignore','ignore','pipe']});
  let logs=''; child.stderr.on('data',chunk=>{logs+=chunk});
  children.push({child,closed:once(child,'close')});
  return {child,logs:()=>logs};
};
const wait=async(predicate,process)=>{
  for(let i=0;i<140;i++){
    if(process.child.exitCode!==null) throw Error(process.logs());
    try {if(await predicate()) return} catch {}
    await sleep(30);
  }
  throw Error('Not ready: '+process.logs());
};
try {
  const zport=await port();
  const app=launch(['--data-dir',join(tmp,'data'),'serve','--bind','127.0.0.1','--port',String(zport)],
    {PATH:process.env.PATH, HOME:tmp, Z8_NO_BROWSER:'1',Z8_EGRESS_POLICY:'strict',Z8_EGRESS_ALLOW:'127.0.0.1'});
  const api='http://127.0.0.1:'+zport;
  await wait(async()=> (await request(api+'/api/v1/health')).status===200,app);
  const owner=await request(api+'/auth/register',{
    method:'POST',body:{username:'fixtureowner',email:'fixture@example.test',password:secret()+'A1!'},
  });
  assert.equal(owner.status,200);
  const call=(path,method,body)=>request(api+path,{method,body,cookie:owner.cookie});
  const unexpected=launch(['model-cli','--provider','codex','--executable',fake],{});
  const denied=await children.at(-1).closed;
  assert.notEqual(denied[0],0);
  assert.match(unexpected.logs(),/acknowledge-isolated-worker/);

  for(const [provider,expected] of [['codex-cli','Codex trả lời tiếng Việt'],['claude-cli','Claude trả lời tiếng Việt']]){
    const claimed=await port();
    const token=secret();
    const worker=launch(['model-cli','--provider',provider.split('-')[0],'--executable',fake,'--acknowledge-isolated-worker','--port',String(claimed),'--timeout-secs','1'],
      { Z8_MODEL_CLI_TOKEN:token,CODEX_API_KEY:secret(),ANTHROPIC_API_KEY:secret(),Z8_FAKE_UNRELATED_ENV:'not to be inherited' });
    const url='http://127.0.0.1:'+claimed+'/v1';
    const completion=url+'/chat/completions';
    const raw=(body,bearer=token)=>request(completion,{method:'POST',body,bearer});
    const payload={model:provider,messages:[{role:'user',content:'Tiếng Việt'}],stream:false};
    await wait(async()=> (await raw(payload,'wrong')).status===401,worker);
    assert.equal((await raw({...payload,stream:true})).status,400);
    assert.equal((await raw({...payload,executable:'/not-allowed'})).status,400);
    assert.equal((await raw({...payload,messages:[{role:'tool',content:'x'}]})).status,400);
    assert.equal((await raw({...payload,messages:[{role:'user',content:'x'.repeat(70000)}]})).status,413);
    const bad=await raw({...payload,messages:[{role:'user',content:'synthetic raw error'}]});
    assert.equal(bad.status,502);
    assert.doesNotMatch(bad.raw,/DO NOT EXPOSE/);
    assert.equal((await raw({...payload,messages:[{role:'user',content:'synthetic output limit'}]})).status,502);
    assert.equal((await raw({...payload,messages:[{role:'user',content:'synthetic timeout'}]})).status,504);
    assert.equal((await raw(payload)).json.choices[0].message.content,expected);
    const vaultName=provider.replace('-','_')+'_bridge';
    assert.equal((await call('/api/v1/vault','POST',{key:vaultName,value:token})).status,200);
    const flow=await call('/api/v1/flows','POST',{name:provider+' fixture'});
    assert.equal(flow.status,200);
    const id=flow.json.id;
    const nodes=[{id:'start',data:{type:'webhook-trigger',label:'Webhook',config:{method:'POST',path:'/model'}}},
      {id:'llm',data:{type:'llm',label:provider,config:{provider,model:provider,apiKey:'vault:'+vaultName,baseUrl:url}}},
      {id:'out',data:{type:'http-out',label:'Response',config:{statusCode:201}}},
      {id:'bad',data:{type:'http-out',label:'Error',config:{statusCode:502}}}];
    const edges=[{source:'start',target:'llm',sourceHandle:'output'},
      {source:'llm',target:'out',sourceHandle:'response'},{source:'llm',target:'bad',sourceHandle:'error'}];
    assert.equal((await call('/api/v1/flows/'+id,'PUT',{canvas_nodes:nodes,canvas_edges:edges})).status,200);
    assert.equal((await call('/api/v1/flows/'+id+'/start','POST')).status,200);
    const reply=await request(api+'/hook/'+id+'/model',{method:'POST',body:'Tiếng Việt'});
    assert.equal(reply.status,201,reply.raw);
    assert.equal(reply.json.text,expected);
    assert.equal(reply.json.provider,provider);
    const failed=await request(api+'/hook/'+id+'/model',{method:'POST',body:'synthetic raw error'});
    assert.equal(failed.status,502,failed.raw);
    assert.doesNotMatch(failed.raw,/DO NOT EXPOSE/);
    console.log(provider+': auth, invalid input, bounds, timeout, recovery and actual workflow passed with a synthetic CLI.');
  }
} finally {
  for(const {child} of children) if(child.exitCode===null&&child.signalCode===null) child.kill();
  await Promise.allSettled(children.map(x=>x.closed));
  await rm(tmp,{recursive:true,force:true});
}
