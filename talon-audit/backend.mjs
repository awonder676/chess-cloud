import fs from 'node:fs';
import path from 'node:path';
import net from 'node:net';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {setTimeout as sleep} from 'node:timers/promises';
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function until(check,ms=6000) {
  const end=Date.now()+ms;
  while(Date.now()<end) {
    const result=await check();
    if(result) return result;
    await sleep(75);
  }
  throw Error('Condition unmet after '+ms+' ms');
}

export async function runBackend(tmp,test) {
  const local=net.createServer();
  local.listen(0,'127.0.0.1');
  await once(local,'listening');
  const host='127.0.0.1:'+local.address().port;
  await new Promise(resolve=>local.close(resolve));
  const token=randomUUID();
  const dir=path.join(tmp,'fixtures');
  fs.mkdirSync(dir);
  const file=name=>path.join(dir,name);
  const deadline=Date.now()+10000;
  const instances=['auto','auto','manual','stopped_saved','auto'].map((mode,i)=>({
    id:701+i,mode,deadline:new Date(i===1?deadline:Date.now()-10000),updated_at:new Date()
  }));
  fs.writeFileSync(file('vast_lifecycle.json'),JSON.stringify({instances}));
  const env={BRIDGE_BIND:host,BRIDGE_TOKEN:token,TALON_DATA_DIR:dir,MYWORK_DIR:file('MyWork'),
    AUTO_SHUTDOWN_MINUTES:'0',VAST_API_KEY:'fake-key',WEB_DIR:file('empty'),
    STOCKFISH_BIN:file('absent'),LC0_BIN:file('absent')};
  for(const key of ['SystemRoot','PATH','TEMP','TMP','USERPROFILE']) if(process.env[key]) env[key]=process.env[key];
  const child=spawn(path.join(tmp,'target/debug/chess-cloud-bridge.exe'),[],{
    cwd:dir,env,windowsHide:true,stdio:['ignore','ignore','inherit']
  });
  const closed=once(child,'close');
  async function api(route,data) {
    return fetch('http://'+host+route,{method:data?'POST':'GET',
      headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},
      body:data?JSON.stringify(data):undefined,signal:AbortSignal.timeout(3500)});
  }
  const destroyed=id=>fs.existsSync(file('destroy-'+id));
  async function job(request) {
    const response=await api('/api/import/start',request);
    if(!response.ok) throw Error(await response.text());
    const {id}=await response.json();
    return until(async()=>{
      const snap=await (await api('/api/import/job/'+id)).json();
      return snap.status!=='running' && snap;
    });
  }
  try {
    await until(async()=>{try{return (await api('/health')).ok;}catch{return false;}});
    await test('Startup cleanup reaches mock provider',()=>until(()=>destroyed(705),12000));
    await test('Reject extension once destruction starts',async()=>{
      const res=await api('/api/vast/instances/705/timer',{extend_minutes:10});
      assert.equal(res.status,409,'expected explicit conflict during destruction');
    });
    await test('Failed CBH build preserves previous index',async()=>{
      const dest=file('reference');
      fs.mkdirSync(dest);
      const games=path.join(dest,'games.bin');
      fs.writeFileSync(games,'existing index');
      const src=file('incomplete.cbh');
      fs.writeFileSync(src,'fixture');
      const result=await job({mode:'build_ref_db',conflict_policy:'overwrite',dest_dir:dest,items:[{source_path:src}]});
      assert(fs.existsSync(file('incomplete.started')),'fixture decoder was never reached');
      assert.equal(fs.readFileSync(games,'utf8'),'existing index');
      assert.equal(result.status,'failed');
      assert(!result.ref_db_attached);
    });
    await test('Reject unsupported multi-CBH build before writing',async()=>{
      const items=['one','two'].map(name=>{
        const source_path=file(name+'.cbh');
        fs.writeFileSync(source_path,'fixture');
        return {source_path};
      });
      const res=await api('/api/import/start',{mode:'build_ref_db',dest_dir:file('multi'),items});
      assert.equal(res.status,400);
      assert.match(await res.text(),/multiple|single|one at a time/i);
      assert(!fs.existsSync(file('one.started')));
    });
    await test('Concurrent imports admit only one writer',async()=>{
      const src=file('slow.cbh');
      fs.writeFileSync(src,'fixture');
      const req={mode:'build_ref_db',dest_dir:file('scratch'),items:[{source_path:src}]};
      const responses=await Promise.all(Array.from({length:6},()=>api('/api/import/start',req)));
      const accepted=responses.filter(r=>r.ok);
      for(const r of accepted) {
        const {id}=await r.json();
        await until(async()=> (await (await api('/api/import/job/'+id)).json()).status!=='running');
      }
      assert.equal(accepted.length,1);
      assert(responses.every(r=>r.ok || [400,409].includes(r.status)));
    });
    await test('Repeat PGN import keeps both copies',async()=>{
      const source=file('practice.pgn');
      const pgn='[Event "Fixture"]\n\n1. e4 e5 *\n';
      fs.writeFileSync(source,pgn);
      for(let i=0;i<2;i++) {
        const result=await job({mode:'pgn_to_mywork',items:[{source_path:source}],conflict_policy:'rename'});
        assert.equal(result.status,'completed',JSON.stringify(result.errors));
      }
      const names=fs.readdirSync(file('MyWork')).filter(n=>n.endsWith('.pgn'));
      assert.equal(names.length,2);
      for(const name of names) assert.equal(fs.readFileSync(file('MyWork/'+name),'utf8'),pgn);
      assert.equal(fs.readFileSync(source,'utf8'),pgn);
    });
    await test('Overdue Auto cleaned after restart',()=>until(()=>destroyed(701),9000));
    await test('Save game #5, reject stale and missing fingerprints',async()=>{
      const name='five.pgn';
      const dest=file('MyWork/'+name);
      const games=Array.from({length:5},(_,i)=>'[Event "Game '+(i+1)+'"]\n\n1. e4 *');
      fs.writeFileSync(dest,games.join('\n\n')+'\n');
      const original=await (await api('/api/mywork/game?path=five.pgn&index=4')).json();
      assert(original.fingerprint);
      const body={path:name,index:4,pgn:'[Event "Saved"]\n\n1. d4 *'};
      const save=fp=>api('/api/mywork/replace-game',{...body,expected_fingerprint:fp});
      assert.equal((await save(original.fingerprint)).status,200);
      const after=fs.readFileSync(dest,'utf8');
      assert.equal(after.trim(),[...games.slice(0,4),body.pgn].join('\n\n'));
      body.pgn=games[0];
      for(const fp of [original.fingerprint,null]) {
        assert.equal((await save(fp)).status,409);
        assert.equal(fs.readFileSync(dest,'utf8'),after);
      }
    });
    await test('Future Auto deadline monitored after restart',async()=>{
      await until(()=>destroyed(702),Math.max(1000,deadline+22000-Date.now()));
    });
    await test('Manual and stopped rentals preserved',async()=>{
      assert(!destroyed(703) && !destroyed(704));
    });
  } finally {
    child.kill();
    await closed;
  }
}
