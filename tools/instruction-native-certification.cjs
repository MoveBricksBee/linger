// Opt-in local native-host certification. All configuration mutations stay in fixture projects.
'use strict';
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const cp = require('node:child_process');
const assert = require('node:assert/strict');
const {pathToFileURL} = require('node:url');

function run(executable, args, cwd, timeout = 15000, env = process.env) {
  const result = cp.spawnSync(executable, args, { cwd, env, windowsHide: true, encoding: 'utf8', timeout });
  if (result.error) throw result.error;
  if (result.status !== 0) throw Error(path.basename(executable) + ' exited ' + result.status + ': ' + result.stderr.slice(0,500));
  return result.stdout;
}

async function closeChild(child) {
  if (child.pid && child.exitCode === null && child.signalCode === null) {
    if (process.platform === 'win32') cp.spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore', timeout:5000 });
    else { try { process.kill(-child.pid, 'SIGTERM'); } catch {} }
  }
  child.stdin?.destroy(); child.stdout?.destroy(); child.stderr?.destroy();
  if (child.exitCode === null && child.signalCode === null) {
    await new Promise(resolve => {
      const timer = setTimeout(resolve, 2000);
      child.once('exit', () => { clearTimeout(timer); resolve(); });
    });
  }
  if (process.platform !== 'win32' && child.pid && child.exitCode === null && child.signalCode === null) {
    try { process.kill(-child.pid,'SIGKILL'); } catch {}
    await new Promise(resolve=>{
      const timer=setTimeout(resolve,2000);
      child.once('exit',()=>{clearTimeout(timer);resolve();});
    });
  }
  if (child.pid && child.exitCode === null && child.signalCode === null) throw Error('Owned native process did not exit: ' + child.pid);
}

class NativeRpc {
  constructor(executable, args, cwd, env = process.env) {
    this.nextId = 1; this.pending = new Map(); this.notifications = []; this.buffer = '';
    this.child = cp.spawn(executable, args, { cwd, env, windowsHide: true, detached: process.platform !== 'win32', stdio: ['pipe','pipe','pipe'] });
    this.child.stderr.resume();
    this.child.stdout.setEncoding('utf8');
    this.child.stdout.on('data', chunk => {
      this.buffer += chunk.toString('utf8');
      const lines = this.buffer.split('\n'); this.buffer = lines.pop();
      for (const line of lines) {
        let message; try { message = JSON.parse(line); } catch { continue; }
        const call = this.pending.get(message.id);
        if (call && ('result' in message || 'error' in message)) {
          clearTimeout(call.timer); this.pending.delete(message.id);
          if (message.error) call.reject(Error(JSON.stringify(message.error)));
          else call.resolve(message.result);
        } else if (message.method) {
          this.notifications.push(message);
          if (this.notifications.length > 200) this.notifications.shift();
        }
      }
    });
    const failed = error => {
      for (const call of this.pending.values()) { clearTimeout(call.timer); call.reject(error); }
      this.pending.clear();
    };
    this.child.on('error', failed);
    this.child.on('exit', code => failed(Error('Native host exited ' + code)));
  }
  call(method, params) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(Error(method + ' timed out')); }, 20000);
      this.pending.set(id, { resolve, reject, timer });
      this.child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
  }
  notify(method, params = {}) { this.child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n'); }
  async close() {
    await closeChild(this.child);
  }
}

function fixture({ workspace = false, repository = true } = {}) {
  const parent = workspace ? path.resolve('.linger-recon/instruction-certification/fixtures') : os.tmpdir();
  fs.mkdirSync(parent, {recursive:true});
  const root = fs.realpathSync.native(fs.mkdtempSync(path.join(parent, 'linger-instruction-cert-')));
  const write = (relative, content) => {
    const target = path.resolve(root, relative);
    assert.ok(target.startsWith(root + path.sep));
    fs.mkdirSync(path.dirname(target), { recursive: true }); fs.writeFileSync(target, content);
    return target;
  };
  if (repository) {
    run('git', ['init', '--quiet', root], root);
    run('git', ['-c','user.name=Linger Fixture','-c','user.email=fixture@example.invalid','commit','--quiet','--allow-empty','-m','Fixture baseline'], root);
  }
  const cleanup = { complete:false };
  return { root, write, cleanup, close() {
    assert.ok(path.resolve(root).startsWith(fs.realpathSync.native(parent) + path.sep));
    try { fs.rmSync(root, { recursive: true, maxRetries: 8, retryDelay: 200 }); cleanup.complete=true; }
    catch(error) { cleanup.retainedFixture=root;cleanup.error=error.message; }
  } };
}

const hash = file => fs.existsSync(file) ? crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex') : null;
const skill = name => `---\nname: ${name}\ndescription: Isolated native certification fixture\n---\nOnly a local fixture.\n`;

async function codex(executable) {
  const project = fixture({ workspace:true, repository:false });
  const globalConfig = path.join(os.homedir(), '.codex/config.toml');
  const globalBefore = hash(globalConfig);
  const sharedName = 'linger-cert-shared';
  const shared = project.write('.agents/skills/' + sharedName + '/SKILL.md', skill(sharedName));
  project.write('a/.agents/skills/linger-cert-a/SKILL.md', skill('linger-cert-a'));
  project.write('b/.agents/skills/linger-cert-b/SKILL.md', skill('linger-cert-b'));
  const a = path.join(project.root, 'a'), b = path.join(project.root, 'b');
  const config = project.write('a/.codex/config.toml', '# Native certification baseline\n');
  const baseline = fs.readFileSync(config, 'utf8');
  let rpc;
  const start = async (overrides = [], cwd = project.root) => {
    rpc = new NativeRpc(executable, ['app-server','--listen','stdio://',...overrides], cwd);
    await rpc.call('initialize', { clientInfo: { name: 'linger_instruction_certification', version: '1' }, capabilities: { experimentalApi: true } });
    rpc.notify('initialized');
  };
  const list = async () => {
    const response = await rpc.call('skills/list', { cwds: [a,b], forceReload: true });
    return (response.data || []).map(row => ({ cwd: row.cwd, errors: row.errors?.map(error => error.message),
      skills: row.skills?.filter(item => item.name.startsWith('linger-cert-')).map(item => ({ name: item.name, enabled: item.enabled, path: item.path, scope: item.scope })) }));
  };
  try {
    await start();
    const before = await list();
    const readConfig = async () => {
      const value = await rpc.call('config/read', {cwd:a,includeLayers:true});
      return {skills:value.config?.skills, layers:value.layers?.map(layer=>({name:layer.name,disabledReason:layer.disabledReason}))};
    };
    let write, nativeWriteApiError;
    try { write = await rpc.call('config/batchWrite', { filePath: config, edits: [{ keyPath:'skills.config', mergeStrategy:'replace', value:[{ path:shared, enabled:false }] }] }); }
    catch(error) { nativeWriteApiError=error.message; }
    if (!write) fs.writeFileSync(config, baseline + '\n[[skills.config]]\npath = ' + JSON.stringify(shared) + '\nenabled = false\n');
    const projectConfig = await readConfig();
    const sameProcess = await list();
    await rpc.close(); await start();
    const afterRestart = await list();
    await rpc.close(); await start([], a);
    const startedInA = await list();
    await rpc.close(); await start([], b);
    const startedInB = await list();
    fs.writeFileSync(config, baseline);
    const restored = await list();
    await rpc.close();
    await start(['-c','skills.config=[{path=' + JSON.stringify(shared) + ',enabled=false}]']);
    const startupOverride = await list();
    assert.equal(hash(globalConfig), globalBefore, 'User configuration must remain byte-identical');
    const state = (rows, cwd) => rows.find(row=>row.cwd===cwd)?.skills?.find(row=>row.name===sharedName)?.enabled;
    const projectCyclePassed = state(before,a)===true && state(sameProcess,a)===false && state(afterRestart,a)===false
      && state(sameProcess,b)===true && state(restored,a)===true;
    return { projectCyclePassed, before, configWrite: write ? { status:write.status, filePath:write.filePath } : null, nativeWriteApiError, projectConfig, sameProcess, afterRestart, startedInA, startedInB, restored, startupOverride,
      fixtureLocation:'Ignored fixture subdirectories inside the already-trusted workspace',
      globalConfigUnchanged:true, fixtureConfigRestored:fs.readFileSync(config,'utf8')===baseline, cleanup:project.cleanup,
      scope:'Project skill discovery and enabled flags. Model invocation and desktop channel are separate certifications.' };
  } finally { try { await rpc?.close(); } finally { project.close(); } }
}

async function grok(executable) {
  const project = fixture({workspace:true,repository:false});
  const name = 'linger-cert-skill';
  const globalConfig = path.join(os.homedir(), '.grok/config.toml');
  const globalBefore = hash(globalConfig);
  const skillFile = project.write('.grok/skills/' + name + '/SKILL.md', skill(name));
  const config = project.write('.grok/config.toml', '# Native certification baseline\n');
  const inspect = (env = process.env) => {
    const response = JSON.parse(run(executable, ['inspect','--json'], project.root,15000,env));
    return { version:response.grokVersion, projectRoot:response.projectRoot, projectTrusted:response.projectTrusted,
      skills:response.skills.filter(item => item.name === name) };
  };
  try {
    const before = inspect();
    fs.writeFileSync(config, '[skills]\ndisabled = [' + JSON.stringify(name) + ']\n');
    const disabled = inspect();
    fs.writeFileSync(config, '# Native certification baseline\n');
    const restored = inspect();
    fs.writeFileSync(skillFile,skill(name).replace('description:','user-invocable: false\ndisable-model-invocation: true\ndescription:'));
    const frontmatterDisabled = inspect();
    fs.writeFileSync(skillFile,skill(name));
    const frontmatterRestored = inspect();
    const profile = path.join(project.root,'isolated-grok-home');
    const profileConfig = project.write('isolated-grok-home/config.toml','# Empty isolated profile\n');
    project.write('isolated-grok-home/skills/' + name + '/SKILL.md',skill(name));
    const env = {...process.env,GROK_HOME:profile,GROK_DISABLE_AUTOUPDATER:'1'};
    const profileBefore = inspect(env);
    fs.writeFileSync(profileConfig,'[skills]\ndisabled = [' + JSON.stringify(name) + ']\n');
    const profileDisabled = inspect(env);
    fs.writeFileSync(profileConfig,'# Empty isolated profile\n');
    const profileRestored = inspect(env);
    assert.equal(hash(globalConfig),globalBefore,'Global Grok config must remain byte-identical');
    const state = row=>row.skills.find(item=>item.source?.type==='user')?.disabled===true;
    const userMetadataCyclePassed=profileBefore.skills.length>0 && !state(profileBefore) && state(profileDisabled) && !state(profileRestored)
      && profileRestored.skills.length>0;
    return { before, disabled, restored, frontmatterDisabled, frontmatterRestored, cleanup:project.cleanup,
      userMetadataCyclePassed,
      isolatedUserProfile:{before:profileBefore,disabled:profileDisabled,restored:profileRestored},
      globalConfigUnchanged:true,
      certification:before.skills.length===0?'blocked_baseline_not_discovered':'metadata_observed',
      scope:'Native inspect metadata only. ACP command visibility and explicit invocation remain separate.' };
  } finally { project.close(); }
}

async function claudeSdk(executable, entry) {
  assert.equal(hash(executable),hash(process.execPath),'Run the SDK probe with the selected Node binary');
  assert.ok(entry && path.isAbsolute(entry), 'Pass the absolute installed SDK sdk.mjs path');
  const pkg = JSON.parse(fs.readFileSync(path.join(path.dirname(entry),'package.json'),'utf8'));
  assert.equal(pkg.name,'@anthropic-ai/claude-agent-sdk');
  const sdk = await import(pathToFileURL(entry).href);
  const project = fixture();
  const peer = fixture();
  const name='linger-cert-skill';
  project.write('.claude/skills/' + name + '/SKILL.md',skill(name));
  project.write('.claude/skills/linger-cert-control/SKILL.md',skill('linger-cert-control'));
  const rule=project.write('.claude/rules/cert.md','Fixture rule: use the literal marker LINGER_CERT_RULE.\n');
  const memory=project.write('CLAUDE.md','Fixture memory: use the literal marker LINGER_CERT_MEMORY.\n@imports/context.md\n');
  const imported=project.write('imports/context.md','Imported fixture rule: LINGER_CERT_IMPORT.\n');
  project.write('.claude/rules/control.md','Untouched fixture rule.\n');
  peer.write('.claude/skills/' + name + '/SKILL.md',skill(name));
  peer.write('CLAUDE.md','Independent project memory.\n');
  const config=project.write('.claude/settings.local.json','{}\n');
  const globalConfig=path.join(os.homedir(),'.claude/settings.json'), globalBefore=hash(globalConfig);
  const env={...process.env};delete env.ANTHROPIC_BASE_URL;delete env.ANTHROPIC_AUTH_TOKEN;
  const disabledSettings={skillOverrides:{[name]:'off'},claudeMdExcludes:[rule,memory,imported]};
  const inspect = async (target = project.root, idleCycle = false) => {
    let release;
    const children=[];
    async function* idle() {await new Promise(resolve=>{release=resolve;});}
    const query = sdk.query({prompt:idle(),options:{cwd:target,settingSources:['user','project','local'],env,
      spawnClaudeCodeProcess:options=>{
        const child=cp.spawn(options.command,options.args,{cwd:options.cwd,env:options.env,signal:options.signal,
          windowsHide:true,detached:process.platform!=='win32',stdio:['pipe','pipe','pipe']});
        children.push(child);return child;
      }}});
    let timer;
    try {
      return await Promise.race([(async()=>{
        const collect=async()=>{
          const commands=await query.supportedCommands();
          const usage=await query.getContextUsage({detail:'summary'});
          return {commands:commands.filter(command=>command.name.startsWith('linger-cert')).map(command=>command.name),
            skills:usage.skills?.skillFrontmatter?.filter(item=>item.name.startsWith('linger-cert')),
            memoryFiles:usage.memoryFiles?.filter(item=>path.resolve(target,item.path).startsWith(target+path.sep)),
            nativeProcesses:children.map(child=>({executable:child.spawnfile,sha256:hash(child.spawnfile)}))};
        };
        const before=await collect();
        if(!idleCycle)return before;
        fs.writeFileSync(config,JSON.stringify(disabledSettings));
        await query.reloadSkills();
        const afterReload=await collect();
        fs.writeFileSync(config,'{}\n');
        await query.reloadSkills();
        return {before,afterReload,restored:await collect()};
      })(),new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error('SDK inspection timed out')),40000);})]);
    } finally {
      clearTimeout(timer);query.close();release?.();
      for(const child of children) await closeChild(child);
    }
  };
  try {
    const before=await inspect();
    fs.writeFileSync(config,JSON.stringify({claudeMdExcludes:[imported]}));
    const importOnlyExcluded=await inspect();
    fs.writeFileSync(config,JSON.stringify(disabledSettings));
    const disabled=await inspect();
    const peerWhileDisabled=await inspect(peer.root);
    fs.writeFileSync(config,'{}\n');
    const restored=await inspect();
    const idleReloadCycle=await inspect(project.root,true);
    assert.equal(hash(globalConfig),globalBefore,'Global Claude settings must remain byte-identical');
    const has=(rows,target)=>rows?.some(item=>path.resolve(project.root,item.path)===target);
    const memoryCyclePassed=[rule,memory,imported].every(target=>has(before.memoryFiles,target)&&!has(disabled.memoryFiles,target)&&has(restored.memoryFiles,target))
      && has(disabled.memoryFiles,path.join(project.root,'.claude/rules/control.md'));
    const importExclusionPassed=has(before.memoryFiles,imported)&&!has(importOnlyExcluded.memoryFiles,imported)
      &&has(importOnlyExcluded.memoryFiles,memory)&&has(restored.memoryFiles,imported);
    const independentProjectMetadataPassed=peerWhileDisabled.commands.includes(name)&&has(peerWhileDisabled.memoryFiles,path.join(peer.root,'CLAUDE.md'));
    return {sdkVersion:pkg.version,sdkEntry:entry,sdkEntrySha256:hash(entry),before,importOnlyExcluded,disabled,restored,peerWhileDisabled,idleReloadCycle,memoryCyclePassed,importExclusionPassed,independentProjectMetadataPassed,
      globalConfigUnchanged:true,cleanup:project.cleanup,peerCleanup:peer.cleanup,
      scope:'Native SDK local context metadata in fresh and pre-first-turn idle sessions; no model prompt, actual Skill call or ACP-loaded evidence event.'};
  } finally {project.close();peer.close();}
}

async function claudeAcp(executable, entry, nativeExecutable) {
  assert.ok(entry && path.isAbsolute(entry), 'Pass the absolute cached claude-agent-acp dist/index.js path');
  assert.ok(nativeExecutable && path.isAbsolute(nativeExecutable),'Pass the native Claude executable selected by the actual Linger launcher');
  const packageRoot = path.dirname(path.dirname(entry));
  const adapter = JSON.parse(fs.readFileSync(path.join(packageRoot,'package.json'),'utf8'));
  assert.equal(adapter.name,'@agentclientprotocol/claude-agent-acp');
  const sdkPackage = path.resolve(packageRoot,'../../@anthropic-ai/claude-agent-sdk/package.json');
  const sdk = JSON.parse(fs.readFileSync(sdkPackage,'utf8'));
  const project = fixture();
  const peer = fixture();
  const name = 'linger-cert-skill';
  project.write('.claude/skills/' + name + '/SKILL.md',skill(name));
  project.write('.claude/skills/linger-cert-control/SKILL.md',skill('linger-cert-control'));
  peer.write('.claude/skills/' + name + '/SKILL.md',skill(name));
  const config = project.write('.claude/settings.local.json','{}\n');
  const globalConfig = path.join(os.homedir(),'.claude/settings.json');
  const globalBefore = hash(globalConfig);
  const env = {...process.env};
  // Match Linger's ACP launch policy.
  delete env.ANTHROPIC_BASE_URL; delete env.ANTHROPIC_AUTH_TOKEN;
  env.CLAUDE_CODE_EXECUTABLE=nativeExecutable;
  const inspect = async (cwd = project.root) => {
    const rpc = new NativeRpc(executable,[entry],cwd,env);
    try {
      const initialize = await rpc.call('initialize',{protocolVersion:1,clientCapabilities:{},clientInfo:{name:'linger-instruction-certification',version:'1'}});
      const session = await rpc.call('session/new',{cwd,mcpServers:[]});
      const deadline = Date.now()+3000;
      while (!rpc.notifications.some(row=>row.params?.update?.sessionUpdate==='available_commands_update') && Date.now()<deadline) {
        await new Promise(resolve=>setTimeout(resolve,50));
      }
      const updates = rpc.notifications.filter(row=>row.method==='session/update').map(row=>row.params?.update);
      const inventories = updates.filter(update=>update?.sessionUpdate==='available_commands_update');
      return {agentInfo:initialize.agentInfo,sessionCreated:!!session.sessionId,inventoryObserved:inventories.length>0,
        commands:inventories.at(-1)?.availableCommands?.filter(command=>command.name.includes('linger-cert')).map(command=>command.name) || [],
        notificationTypes:[...new Set(updates.map(update=>update?.sessionUpdate))]};
    } finally {await rpc.close();}
  };
  try {
    const before = await inspect();
    fs.writeFileSync(config,JSON.stringify({skillOverrides:{[name]:'off'}}));
    const disabled = await inspect();
    const peerWhileDisabled = await inspect(peer.root);
    fs.writeFileSync(config,'{}\n');
    const restored = await inspect();
    assert.equal(hash(globalConfig),globalBefore,'Global Claude settings must remain byte-identical');
    const found = (row, key) => row.inventoryObserved && row.commands.some(command=>command.replace(/^\//,'')===key);
    return {adapterVersion:adapter.version,sdkVersion:sdk.version,nativeExecutable,nativeExecutableSha256:hash(nativeExecutable),
      nativeVersion:run(nativeExecutable,['--version'],project.root).trim(),adapterEntry:entry,adapterEntrySha256:hash(entry),before,disabled,restored,peerWhileDisabled,
      independentProjectCommandPassed:found(peerWhileDisabled,name)&&disabled.inventoryObserved&&!found(disabled,name),
      commandCyclePassed:found(before,name) && !found(disabled,name) && disabled.inventoryObserved && found(disabled,'linger-cert-control') && found(restored,name),
      globalConfigUnchanged:true,cleanup:project.cleanup,peerCleanup:peer.cleanup,
      scope:'ACP available command discovery across fresh sessions only; no model prompt, automatic invocation, explicit invocation, Rule adoption or long-session reload.'};
  } finally {project.close();peer.close();}
}

async function kiro(executable) {
  const project = fixture();
  const globalSettings = path.join(os.homedir(),'.kiro/settings.json');
  const globalBefore = hash(globalSettings);
  project.write('.kiro/skills/linger-cert-a/SKILL.md',skill('linger-cert-a'));
  project.write('.kiro/skills/linger-cert-b/SKILL.md',skill('linger-cert-b'));
  project.write('.kiro/steering/cert.md','Local rule certification fixture.\n');
  const agent = { name:'linger-cert',prompt:'Local initialization-only fixture.',tools:[],allowedTools:[],includeMcpJson:false,
    resources:['skill://.kiro/skills/linger-cert-a/SKILL.md','skill://.kiro/skills/linger-cert-b/SKILL.md','file://.kiro/steering/cert.md'] };
  const config = project.write('.kiro/agents/linger-cert.json',JSON.stringify(agent,null,2));
  const inspect = async () => {
    const rpc = new NativeRpc(executable,['acp','--agent','linger-cert'],project.root);
    try {
      const initialize = await rpc.call('initialize',{protocolVersion:1,clientCapabilities:{},clientInfo:{name:'linger-instruction-certification',version:'1'}});
      const session = await rpc.call('session/new',{cwd:project.root,mcpServers:[]});
      await new Promise(resolve=>setTimeout(resolve,200));
      const updates=rpc.notifications.filter(row=>row.method==='session/update').map(row=>row.params?.update);
      const commands=updates.filter(update=>update?.sessionUpdate==='available_commands_update').flatMap(update=>update.availableCommands||[])
        .filter(command=>command.name.includes('linger-cert')).map(command=>command.name);
      return {agentInfo:initialize.agentInfo,sessionCreated:!!session.sessionId,commands,notificationTypes:[...new Set(updates.map(update=>update?.sessionUpdate))]};
    } finally {await rpc.close();}
  };
  try {
    run(executable,['settings','--workspace','chat.disableInheritingDefaultResources','true'],project.root);
    const validation = run(executable,['agent','validate','--path',config],project.root).slice(0,1000);
    const before = await inspect();
    agent.resources=agent.resources.filter(uri=>!uri.includes('linger-cert-a'));
    fs.writeFileSync(config,JSON.stringify(agent,null,2));
    const disabled = await inspect();
    agent.resources.unshift('skill://.kiro/skills/linger-cert-a/SKILL.md');fs.writeFileSync(config,JSON.stringify(agent,null,2));
    const restored = await inspect();
    assert.equal(hash(globalSettings),globalBefore,'Global Kiro settings must remain byte-identical');
    return {validation,before,disabled,restored,globalSettingsUnchanged:true,cleanup:project.cleanup,
      scope:'Explicit resources of an isolated custom agent with default inheritance disabled. Rule loading remains unverified.'};
  } finally {project.close();}
}

(async () => {
  const [engine, executable, output, entry, nativeExecutable] = process.argv.slice(2);
  if (!['codex','grok','kiro','claude-acp','claude-sdk'].includes(engine) || !executable || !path.isAbsolute(executable) || !output) throw Error('Usage: node tools/instruction-native-certification.cjs codex|grok|kiro|claude-acp|claude-sdk ABSOLUTE_EXECUTABLE REPORT.json [ABSOLUTE_JS_ENTRY] [ABSOLUTE_NATIVE_CLAUDE_FOR_ACP]');
  const report = { engine, productionWriteCertified:false, executable:path.resolve(executable), executableSha256:hash(executable),
    version:run(executable,['--version'],process.cwd()).trim(), os:process.platform, checkedAt:new Date().toISOString() };
  try {
    report.result = await ({codex,grok,kiro,'claude-acp':claudeAcp,'claude-sdk':claudeSdk}[engine](executable,entry,nativeExecutable));
    report.probeCompleted = true;
    if (!report.result.cleanup.complete || report.result.peerCleanup?.complete===false) { report.error='Fixture cleanup incomplete';process.exitCode=1; }
  }
  catch (error) { report.error=error.message; process.exitCode=1; }
  fs.mkdirSync(path.dirname(path.resolve(output)),{recursive:true}); fs.writeFileSync(output,JSON.stringify(report,null,2));
  console.log(JSON.stringify(report,null,2));
})().catch(error => { console.error(error.message); process.exitCode=1; });
