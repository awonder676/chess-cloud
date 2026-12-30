import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import assert from 'node:assert/strict';
import {root} from './prepare.mjs';

const source = fs.readFileSync(path.join(root,'web/app.js'),'utf8');
function extract(name) {
  const match = source.match(new RegExp('^(?:async )?function '+name+'[(][^]*?^}', 'm'));
  assert(match,'Missing frontend function '+name);
  return match[0];
}

function fixture() {
  const board={id:1,editRev:0};
  const noop=()=>{};
  const rows=[];
  const element=()=>({style:{},dataset:{},append:noop,replaceChildren:noop,querySelector:()=>null});
  const ctx={
    adjacentNavSeq:0,activeBoardId:1,boards:[board],study:{line:[]},activeGameHeaders:{},activeMyWorkPath:null,
    activeMyWorkGameIndex:null,activeMyWorkFingerprint:null,pendingCloseBoardId:null,
    cfg:{},boardSaveQueues:new Map(),pgnSingleFingerprintCache:new Map(),snippetCache:new Map(),
    document:{createElement(tag){const el=element(); if(tag==='tr') rows.push(el);return el;}},
    getHiddenColsSet:()=>new Set(['notation']),exploreTableSortState:{},EXPLORE_COLUMNS:[],
    sortGamesArray:g=>g,escHtml:String,shortSurname:String,lastDbSelectedIdx:-1,
    showContextMenu:(_,menu)=>ctx.menu=menu,findMatchingPly:()=>0,frozenDbFen:'fixture',
    fetchSingleMyWorkGamePgn:async (p,i)=>{
      ctx.pgnSingleFingerprintCache.set(p+'#'+i,'fp'+i);
      return 'game '+(i+1);
    },
    fetchMyWorkGamesForPath:async()=>[{}, {}, {}],
    importPgnText:pgn=>board.text=pgn,
    setActiveMyWorkFile(p,i,fp){
      ctx.activeMyWorkPath=board.activeMyWorkPath=p;
      ctx.activeMyWorkGameIndex=board.activeMyWorkGameIndex=i;
      ctx.activeMyWorkFingerprint=board.activeMyWorkFingerprint=fp;
    },
    buildRichPgnForBoard:b=>b.text, bridgeFetch:async(url,opt)=>{
      ctx.request={url,...JSON.parse(opt.body)};
      return {path:ctx.request.path,index:ctx.request.index,fingerprint:'updated'};
    },
    markBoardDirty:(value,id)=>ctx.boards.find(b=>b.id===id).dirty=value,
    STORAGE_CFG:'config',$:()=>null,confirm:()=>false
  };
  for(const key of ['snapshotActiveBoard','renderGameHeaderBanner','autoBoardTitle','persistBoards',
    'renderBoardsBar','recordRecentGame','clearBoardAutoSaveTimer','toast','invalidateMyWorkCache',
    'loadMyWorkTree','writeJSON','scheduleBoardAutoSave']) ctx[key]=noop;
  ctx.window=ctx;
  vm.runInNewContext(['renderSortableGamesTable','openGameInTab','saveBoardToMyWork','loadAdjacentDbGame']
    .map(extract).join('\n'),ctx);
  ctx.openRow=async index=>{
    ctx.renderSortableGamesTable({container:element(),games:[{id:99,_myworkPath:'study.pgn',
      _myworkGameIndex:index,white:'White',black:'Black'}]});
    rows.find(row=>row._boardDbGame).oncontextmenu({});
    await ctx.menu.find(item=>item.label?.includes('Open in New Board Tab')).action();
  };
  ctx.board=board;
  return ctx;
}

export async function runFrontend(test) {
  await test('Missing game index never targets game #1',async()=>{
    const c=fixture();
    c.pgnSingleFingerprintCache.set('study.pgn#0','fp0');
    c.openGameInTab('unknown game','study.pgn');
    assert.equal(c.board.activeMyWorkGameIndex,null);
    assert.equal(c.board.activeMyWorkFingerprint,null);
  });
  await test('Autosave refuses an unverified replacement',async()=>{
    const c=fixture();
    c.setActiveMyWorkFile('study.pgn',2,null);
    c.board.dirty=true;
    const res=await c.saveBoardToMyWork(1,{isAutoSave:true});
    assert(!res.ok && c.board.dirty && !c.request);
  });
  for(const i of [0,4]) {
    await test('MyWork context menu -> Save game #'+(i+1),async()=>{
      const c=fixture();
      c.pgnSingleFingerprintCache.set('study.pgn#0','fp0');
      await c.openRow(i);
      assert.equal(c.board.text,'game '+(i+1));
      const result=await c.saveBoardToMyWork(1);
      assert(result.ok,result.error);
      assert.deepEqual(c.request,{url:'/api/mywork/replace-game',path:'study.pgn',
        pgn:'game '+(i+1),index:i,expected_fingerprint:'fp'+i});
    });
  }
  for(const edit of [false,true]) {
    await test(edit?'Preserve edit during Next Game':'Next Game with no edits',async()=>{
      const c=fixture();
      c.setActiveMyWorkFile('study.pgn',0,'fp0');
      const started=Promise.withResolvers(),pending=Promise.withResolvers();
      c.fetchSingleMyWorkGamePgn=()=>{started.resolve();return pending.promise;};
      const nav=c.loadAdjacentDbGame(1);
      await Promise.race([started.promise,nav]);
      if(edit) Object.assign(c.board,{dirty:true,editRev:1,text:'new variation'});
      pending.resolve('game 2');
      await nav;
      assert.equal(c.board.text,edit?'new variation':'game 2');
      assert.equal(c.board.dirty,edit);
      assert.equal(c.activeMyWorkGameIndex,edit?0:1);
    });
  }
  await test('Save A while switching to B and editing A again',async()=>{
    const c=fixture();
    c.setActiveMyWorkFile('study.pgn',0,'fp0');
    const started=Promise.withResolvers(),reply=Promise.withResolvers();
    c.bridgeFetch=()=>{started.resolve();return reply.promise;};
    const saving=c.saveBoardToMyWork(1);
    await Promise.race([started.promise,saving]);
    Object.assign(c.board,{dirty:true,editRev:1});
    c.boards.push({id:2,dirty:true});
    c.activeBoardId=2;
    c.setActiveMyWorkFile=()=>assert.fail('save touched board B');
    reply.resolve({path:'study.pgn',index:0,fingerprint:'saved'});
    const res=await saving;
    assert(res.ok,res.error);
    assert(c.board.dirty && c.boards[1].dirty);
    assert.equal(c.board.activeMyWorkFingerprint,'saved');
  });
}
