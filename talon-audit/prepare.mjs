import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import {createHash} from 'node:crypto';

export const here = path.dirname(fileURLToPath(import.meta.url));
export const root = path.dirname(here);

export function revision(base) {
  const hash=createHash('sha256');
  for(const name of ['bridge','core','db','cli']) {
    const src=path.join(base,'crates/chess-cloud-'+name,'src');
    for(const f of fs.readdirSync(src,{recursive:true}).sort()) {
      if(f.endsWith('.rs')) hash.update(f).update(fs.readFileSync(path.join(src,f)));
    }
  }
  return hash.digest('hex').slice(0,12);
}
export function prepare(dir) {
  for (const file of ['Cargo.toml','Cargo.lock']) fs.copyFileSync(path.join(root,file),path.join(dir,file));
  for (const name of ['bridge','core','db','cli']) {
    const crate = 'crates/chess-cloud-' + name;
    const dst = path.join(dir,crate);
    fs.mkdirSync(dst,{recursive:true});
    fs.copyFileSync(path.join(root,crate,'Cargo.toml'),path.join(dst,'Cargo.toml'));
    fs.cpSync(path.join(root,crate,'src'),path.join(dst,'src'),{recursive:true});
  }
  const snapshot=revision(dir);
  console.log('Rust source snapshot',snapshot);
  // Substitute only external boundaries in the disposable copy. Fail on source drift.
  function patch(file, pattern, replacement) {
    const dest = path.join(dir,'crates/chess-cloud-'+file);
    const src = fs.readFileSync(dest,'utf8');
    if (!pattern.test(src)) throw Error('Update fixture adapter for '+file);
    fs.writeFileSync(dest,src.replace(pattern,replacement));
  }
  // Every way of ending a rental goes through this function. Only a destroy leaves a destroy marker.
  patch('bridge/src/vast.rs', /pub async fn end_instance_at\([^{}]+\{/, open=>open+`
       let kind = if action == EndAction::Destroy { "destroy" } else { "stop" };
       std::fs::write(format!("{kind}-{instance_id}"), b"requested")?;
       if instance_id == 705 { tokio::time::sleep(Duration::from_secs(6)).await; }
       return Ok(DestroyOutcome::AlreadyAbsent);
    `);
  const vast = path.join(dir,'crates/chess-cloud-bridge/src/vast.rs');
  fs.writeFileSync(vast,fs.readFileSync(vast,'utf8').replaceAll('https://console.vast.ai','http://127.0.0.1:1'));
  const builder = fs.readFileSync(path.join(dir,'crates/chess-cloud-db/src/builder.rs'),'utf8');
  const sink = builder.match(/let mut sink = (CbhIndexSink::create\([^;]+\)\?);/);
  if(!sink) throw Error('Update CBH index writer adapter');
  patch('db/src/builder.rs', /let db = Database::open\(cbh_path\)/, open=>`
    if cbh_path.extension().and_then(|s| s.to_str()) == Some("cbh") {
        // Exercise the real index writer, with a deterministic decoder failure.
        let _sink = ${sink[1]};
        std::fs::write(cbh_path.with_extension("started"), b"started")?;
        if cbh_path.ends_with("slow.cbh") {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        anyhow::bail!("fixture: decoder stopped after opening output");
    }
  `+open);
  // Give the engine probe its own Cargo target, independent of the app's route tests.
  fs.writeFileSync(path.join(dir,'crates/chess-cloud-bridge/src/lib.rs'),
    'pub mod engine;\n',{flag:'wx'});
  fs.appendFileSync(path.join(dir,'crates/chess-cloud-bridge/src/engine.rs'),
    '\n'+fs.readFileSync(path.join(here,'engine-test.rs'),'utf8'));
  return snapshot;
}

export function cargo(dir,args) {
  const res=spawnSync('cargo', [...args,'--locked','--offline','-p','chess-cloud-bridge'],{
    cwd:dir, stdio:'inherit',env:{...process.env,CARGO_TARGET_DIR:path.join(dir,'target'),CARGO_PROFILE_DEV_DEBUG:'0'},
    timeout:600000
  });
  if(res.status!==0) throw res.error || Error('cargo '+args.join(' ')+' failed');
}
