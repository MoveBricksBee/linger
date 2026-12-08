// Run the real scheduler against a private Cursor bridge and a Grok Bot journal.
'use strict';
const assert = require('node:assert/strict');
const {spawn, execFileSync} = require('node:child_process');
const {randomUUID} = require('node:crypto');
const fs = require('node:fs'), http = require('node:http'), os = require('node:os'), path = require('node:path');
const {DatabaseSync} = require('node:sqlite');
const {setTimeout: delay} = require('node:timers/promises');
const vm = require('node:vm');
const {WebSocketServer} = require(require.resolve('ws', {paths: [__dirname, path.join(os.tmpdir(), 'linger-mobile-probe')]}));

async function until(read, name, ms = 45000) {
  const end = Date.now() + ms;
  do { const value = await read(); if (value) return value; await delay(150); } while (Date.now() < end);
  throw Error('Timeout waiting for ' + name);
}
const binary = path.resolve(process.argv[2] || path.join(__dirname, '../src-tauri/target/debug', process.platform === 'win32' ? 'linger.exe' : 'linger'));
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-cursor-bot-'));
const project = path.join(root, 'checkout'), profile = path.join(root, 'profile'), home = path.join(root, 'user');
const appdata = path.join(home, 'AppData', 'Roaming');
const data = process.platform === 'win32' ? appdata : path.join(home, ...(process.platform === 'darwin' ? ['Library','Application Support'] : ['.config']));
const dbDir = path.join(data, 'Cursor', 'User', 'globalStorage');
for (const p of [project, profile, dbDir]) fs.mkdirSync(p, {recursive:true});
const git = (...args) => execFileSync('git', ['-C',project,...args], {windowsHide:true, stdio:'pipe'});
git('init','-q'); fs.writeFileSync(path.join(project,'base.txt'),'base\n');
git('add','.'); git('-c','user.name=Fixture','-c','user.email=fixture@localhost','commit','-qm','base');
const composer = randomUUID(), reviewComposer = randomUUID();
const agent = 'fixture-agent', reviewAgent = 'fixture-review-agent';
const botNames = new Map([[agent,'开发 Agent'],[reviewAgent,'评审 Agent']]);
const resumeToken = randomUUID(), controlFile = path.join(profile, 'control.json');
fs.writeFileSync(controlFile, JSON.stringify({token:resumeToken}));
const db = new DatabaseSync(path.join(dbDir, 'state.vscdb'));
db.exec('CREATE TABLE cursorDiskKV(key TEXT UNIQUE, value TEXT)');
const addBubble = (composerId, type, text, extra={}) => db.prepare('INSERT INTO cursorDiskKV VALUES(?,?)').run(
  'bubbleId:'+composerId+':'+randomUUID(), JSON.stringify({type, text, createdAt:new Date().toISOString(), ...extra}));
function input(prompt) { return JSON.parse(prompt.split('Input data (quoted JSON):\n')[1].split('\n\nThis is an automated')[0]); }
function answer(prompt, summary, review=null) {
  const dispatchId = /^Dispatch: (.+)$/m.exec(prompt)[1];
  return summary+'\n```linger-workflow-result\n'+JSON.stringify({version:1,dispatchId,status:'completed',summary,review})+'\n```';
}
function verifyReviewEvidence(payload) {
  assert.equal(payload.runWorkspace, null);
  assert.ok(payload.codeSnapshotId);
  assert.match(payload.codeDiff, /^\+cursor$/m);
  assert.match(payload.codeDiff, /^\+bot$/m);
  const verification=payload.verificationEvidence;
  assert.equal(verification.status,'passed');
  assert.equal(verification.snapshotId,payload.codeSnapshotId);
  assert.deepEqual(verification.commands[0].argv,['git','diff','--check']);
  assert.equal(verification.commands[0].exitCode,0);
}
const calls = [], entries = new Map([[agent,[]],[reviewAgent,[]]]);
let busyOnce = true, closing = false, host, control, commandStream, model, fixtureError, reviewedSnapshot, reviewMode;
const services = {
  selection: {readCurrentAgentId: ()=>'other-agent', select(){ throw Error('unexpected focus change'); }},
  roster: {snapshots: {get(){
    const busy = busyOnce; busyOnce = false;
    return {agents:{rows:[{id:agent,isRunningTurn:busy},{id:reviewAgent,isRunningTurn:false}]}};
  }}},
  transcript:{prefetch(){}, snapshotsFor(id){
    assert.ok(entries.has(id)); return {get:()=>({loadState:'ready',entries:entries.get(id)})};
  }},
  sendJournal:{async sendPrompt({agentId,prompt}){
    const payload=input(prompt);
    let reply;
    if(agentId===agent) {
      assert.equal(fs.realpathSync.native(payload.runWorkspace),fs.realpathSync.native(project));
      assert.match(payload.inputs[0].body,/CURSOR_DONE/);
      assert.equal(fs.readFileSync(path.join(project,'cursor.txt'),'utf8'),'cursor\n');
      fs.writeFileSync(path.join(project,'bot.txt'),'bot\n');
      reply=answer(prompt,'BOT_DONE');
      calls.push('bot.send');
    } else {
      assert.equal(agentId,reviewAgent);
      verifyReviewEvidence(payload);
      assert.equal(payload.codeSnapshotId,reviewedSnapshot);
      assert.match(payload.latestReview,/CURSOR_REVIEWED/);
      reply=answer(prompt,'BOT_REVIEWED',{verdict:'passed',findings:[]});
      calls.push('bot.review');
    }
    entries.get(agentId).push({kind:'message',role:'user',content:prompt},{kind:'send-message',message:{content:reply}});
  }}
};
const fiberRoot = {__reactContainerFixture:{dependencies:{firstContext:{memoizedValue:services}}}};
const context = vm.createContext({document:{
  querySelector: selector => selector === '#root' ? fiberRoot : null,
  querySelectorAll: selector => selector === '.sand-agent-item[data-agent-id]' ? [...botNames].map(([id,name])=>({
    getAttribute: key => key === 'data-agent-id' ? id : null,
    querySelector: () => ({innerText:name}),
  })) : [],
}});
const cdp = http.createServer((_,res)=>{
  res.setHeader('content-type','application/json');
  res.end(JSON.stringify([{id:'bot',type:'page',title:'Grok Bot',url:'file:///app.asar/dist/renderer/index.html',
    webSocketDebuggerUrl:'ws://127.0.0.1:'+cdp.address().port+'/bot'}]));
});
const ws = new WebSocketServer({server:cdp});
ws.on('connection',sock=>sock.on('message',async raw=>{
  const {id,method,params}=JSON.parse(raw);
  try {
    const result=method==='Runtime.evaluate'?{result:{value:await vm.runInContext(params.expression,context)}}:{};
    sock.send(JSON.stringify({id,result}));
  }catch(error){fixtureError=error; sock.send(JSON.stringify({id,error:{message:error.message}}));}
}));
async function post(url, body, token){
  const response=await fetch(url,{method:'POST',headers:{'Content-Type':'application/json',...(token?{Authorization:'Bearer '+token}:{})},body:JSON.stringify(body)});
  const value=await response.json(); assert.ok(response.ok, JSON.stringify(value)); return value;
}
function cursorCommand(cmd, payload) {
  if (cmd === 'composer.listModels') {
    return [{name:'fixture-model',label:'Cursor fixture',params:[
      {id:'effort',name:'Reasoning',values:[{value:'high',label:'High'}]},
      {id:'fast',name:'Speed',values:[{value:'true',label:'Fast'}]},
    ]}];
  }
  if (cmd === 'composer.create') {
    assert.equal(payload.options.submit, false);
    if(payload.title==='Review') {
      assert.equal(payload.options.mode,'chat');
      calls.push('composer.create.review');
      return {composerId:reviewComposer};
    }
    calls.push(cmd);
    return {composerId: composer};
  }
  const session=payload.composerId;
  assert.ok(session===composer||session===reviewComposer);
  switch (cmd) {
    case 'composer.getStatus':
      return {composerId:session,lingerIsComposerRunning:false,unifiedMode:session===reviewComposer?reviewMode:'agent'};
    case 'composer.setMode':
      assert.equal(session,reviewComposer);
      assert.equal(payload.mode,'chat');
      reviewMode=payload.mode;
      calls.push(cmd);
      return {ok:true,unifiedMode:reviewMode};
    case 'composer.setModel':
      assert.equal(session,composer);
      model = payload.model;
      assert.equal(payload.maxMode, true);
      assert.deepEqual(payload.modelParams, [{id:'effort',value:'high'},{id:'fast',value:'true'}]);
      calls.push(cmd);
      return {ok: true};
    case 'composer.submit':
      if(session===reviewComposer) {
        assert.equal(reviewMode,'chat');
        const payloadData=input(payload.text);
        verifyReviewEvidence(payloadData);
        assert.match(payloadData.inputs[0].body,/BOT_DONE/);
        reviewedSnapshot=payloadData.codeSnapshotId;
        addBubble(session,1,payload.text);
        addBubble(session,2,answer(payload.text,'CURSOR_REVIEWED',{verdict:'passed',findings:[]}));
        calls.push('composer.submit.review');
        return {ok:true,kicked:true};
      }
      assert.equal(model, 'fixture-model');
      assert.equal(fs.realpathSync.native(input(payload.text).runWorkspace), fs.realpathSync.native(project));
      addBubble(session, 1, payload.text);
      addBubble(session, 2, 'PRIVATE_THINKING', {capabilityType: 30});
      fs.writeFileSync(path.join(project, 'cursor.txt'), 'cursor\n');
      addBubble(session, 2, answer(payload.text, 'CURSOR_DONE'));
      calls.push(cmd);
      return {ok: true, kicked: true};
    default:
      throw Error('Unexpected Cursor command ' + cmd);
  }
}

async function hook(port) {
  const base = 'http://127.0.0.1:' + port + '/linger-bridge/';
  await post(base + 'heartbeat', {clientId: 'fixture', workspacePaths: [project], composerCount: 1});
  const ready = Promise.withResolvers();
  commandStream = http.get(base + 'events?clientId=fixture', async res => {
    let buffered = '';
    res.setEncoding('utf8');
    ready.resolve();
    try {
      for await (const chunk of res) {
        buffered += chunk.replaceAll('\r', '');
        let at;
        while ((at = buffered.indexOf('\n\n')) >= 0) {
          const frame = buffered.slice(0, at);
          buffered = buffered.slice(at + 2);
          if (!frame.includes('event: command\n')) continue;
          const {id, cmd, payload} = JSON.parse(/^data: (.*)$/m.exec(frame)[1]);
          let result;
          try {
            result = cursorCommand(cmd, payload);
          } catch (error) {
            fixtureError = error;
            await post(base + 'command-result', {id, ok: false, error: error.message});
            continue;
          }
          await post(base + 'command-result', {id, ok: true, result});
        }
      }
    } catch (err) {
      if (!closing) fixtureError = err;
    }
  });
  commandStream.on('error', err => {
    if (!closing) fixtureError = err;
    ready.reject(err);
  });
  await ready.promise;
}

async function main(){
  await new Promise(resolve=>cdp.listen(0,'127.0.0.1',resolve));
  const log=fs.openSync(path.join(root,'host.log'),'w');
  try{
    host=spawn(binary,['--workflow-host',profile],{windowsHide:true,stdio:['ignore',log,log],env:{...process.env,
      APPDATA:appdata,USERPROFILE:home,HOME:home,LINGER_TEST_CURSOR_BRIDGE:'1',LINGER_TEST_RESUME_TOKEN:resumeToken,
      LINGER_GROK_BOT_USER_DATA:path.join(home,'bot'),LINGER_GROK_BOT_CDP_PORT:String(cdp.address().port)}});
  }finally{fs.closeSync(log);}
  host.on('error',err=>{fixtureError=err;});
  control=await until(()=>{if(fixtureError)throw fixtureError;if(host.exitCode!=null)throw Error('Fixture host exited');
    try{const v=JSON.parse(fs.readFileSync(controlFile));return v.pid===host.pid&&v.cursorPort&&v;}catch{return false;}
  },'fixture host');
  await hook(control.cursorPort);
  const workflow=body=>post('http://127.0.0.1:'+control.port+'/workflows',body,control.token);
  const catalog=await workflow({action:'models',engine:'cursor',workspace:project});
  assert.equal(catalog.models[0].name,'fixture-model');
  assert.deepEqual(catalog.models[0].params.map(row=>row.id),['effort','fast']);
  const rows=await workflow({action:'sessions',engine:'grok-bot'});
  const bound=rows.find(row=>row.engine==='grok-bot'&&row.title==='开发 Agent');
  const reviewer=rows.find(row=>row.engine==='grok-bot'&&row.title==='评审 Agent');
  assert.ok(bound,'the picker discovers the Agent before any workflow has used it');
  assert.ok(reviewer&&reviewer.id!==bound.id,'review uses a separately bound Agent');
  const steps=[
    {id:'cursor',name:'Cursor',role:'execute',instruction:'Implement the first change',
      target:{engine:'cursor',model:'fixture-model',maxMode:true,modelParams:[{id:'effort',value:'high'},{id:'fast',value:'true'}]},inputs:[]},
    {id:'bot',name:'Grok Bot',role:'execute',instruction:'Use the first change',target:{engine:'grok-bot',sessionId:bound.id},inputs:['cursor']},
    {id:'cursor-review',name:'Cursor Review',role:'review',instruction:'Review both changes',target:{engine:'cursor'},inputs:['bot']},
    {id:'bot-review',name:'Grok Bot Review',role:'review',instruction:'Review both changes and the first verdict',target:{engine:'grok-bot',sessionId:reviewer.id},inputs:['cursor-review']}
  ];
  const definition={id:'cursor-bot',revision:0,schemaVersion:1,name:'Cursor to Grok Bot',workspace:project,steps,
    limits:{maxReworks:0,stepTimeoutMs:45000,runTimeoutMs:90000},verificationCommands:[['git','diff','--check']]};
  const saved=await workflow({action:'save',definition});
  const run=await workflow({action:'start',definition:saved,requirement:'Implement both changes in this checkout'});
  const final=await until(async()=>{if(fixtureError)throw fixtureError;
    const {run:r}=await workflow({action:'get',runId:run.id});return r.status!=='running'&&r;
  },'native handoff',65000);
  assert.equal(final.status,'succeeded',final.reason);
  assert.deepEqual(calls,['composer.create','composer.create.review','composer.setModel','composer.submit','bot.send','composer.setMode','composer.submit.review','bot.review']);
  assert.ok(final.attempts[1].busyCount>0,'busy agent stays in the workflow outbox');
  assert.deepEqual(final.artifacts.map(a=>a.stepId),['cursor','bot','cursor-review','bot-review']);
  assert.ok(final.artifacts.slice(1).every(a=>a.codeSnapshotId===reviewedSnapshot));
  assert.ok(final.artifacts.every(a=>a.codeSnapshotId&&!a.body.includes('PRIVATE_THINKING')));
  assert.match(final.codeDiff,/bot\.txt/);assert.match(final.codeDiff,/cursor\.txt/);
  assert.equal(final.verification.status,'passed');
  console.log('Cursor and Grok Bot passed two execution steps, busy retry, separate Ask/Agent reviews of the same verified snapshot, and one native send per step.');
}
main().catch(err=>{console.error(err.message,root);process.exitCode=1;}).finally(async()=>{
  closing = true;
  if(control)await post('http://127.0.0.1:'+control.port+'/shutdown',{},control.token).catch(()=>{});
  if(host?.pid&&host.exitCode==null){
    const exited=new Promise(resolve=>host.once('exit',resolve));
    await Promise.race([exited,delay(3000)]);
    if(host.exitCode==null&&host.signalCode==null){host.kill();await exited;}
  }
  commandStream?.destroy(); for(const socket of ws.clients)socket.terminate();ws.close();cdp.close();db.close();
});
