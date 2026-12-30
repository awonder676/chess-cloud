import {prepare,cargo,revision,root} from './prepare.mjs';
import {runFrontend} from './frontend.mjs';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
let passed=0,failed=0;
async function test(name,fn) {
  let timer;
  try {
    await Promise.race([fn(),new Promise((_,reject)=>{
      timer=setTimeout(()=>reject(Error('timed out')),35000);
    })]);
    passed++;
    console.log('PASS',name);
  } catch(e) {
    failed++;
    console.error('FAIL',name,'\n ',e.message);
  } finally {clearTimeout(timer);}
}
await runFrontend(test);
if(!process.argv.includes('--frontend')) {
  const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'talon-check-'));
  try {
    const snapshot=prepare(tmp);
    console.log('Building temporary bridge offline...');
    cargo(tmp,['build','-q']);
    await test('UCI missing bestmove',async()=>cargo(tmp,['test','--lib','-q','talon_audit::missing_bestmove_recovers']));
    const {runBackend}=await import('./backend.mjs');
    await runBackend(tmp,test);
    if(snapshot!==revision(root)) {
      console.warn('Rust sources changed during run. Rerun to check latest edits.');
      process.exitCode=2;
    }
  } finally {
    fs.rmSync(tmp,{recursive:true,force:true,maxRetries:4});
  }
}
console.log(passed+' passed, '+failed+' failed');
process.exitCode ||= failed?1:0;
