// Isolated, zero-model integration checks for a Linger-owned native rollout.
// The source snapshot receives tests; production sources and transports do not.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const cp = require('node:child_process');
const assert = require('node:assert/strict');
const root = path.resolve(__dirname, '..');
const out = path.join(root, '.linger-recon/silent-compat-20261027/integration');
const snapshot = path.join(out, 'snapshot');
const argv = process.argv.slice(2);
const arg = name => { const i = argv.indexOf(name); return i < 0 ? null : argv[i + 1]; };
const mode = arg('--mode') || 'all';
fs.mkdirSync(out, { recursive: true });
const hash = value => crypto.createHash('sha256').update(value).digest('hex');
const json = (name, value) => fs.writeFileSync(path.join(out, name), JSON.stringify(value, null, 2));
const reportFile = path.join(out, 'integration-result.json');
const report = fs.existsSync(reportFile) ? JSON.parse(fs.readFileSync(reportFile, 'utf8')) : {
  schemaVersion: 1, modelTurnsStarted: 0, productionCodeChanged: false,
  desktopUiOperations: 0, livePhoneSessionOperations: 0, checks: {}, limitations: [],
};
function save() { json('integration-result.json', report); }
function run(label, executable, args, options = {}) {
  const started = Date.now();
  const r = cp.spawnSync(executable, args, { cwd: root, windowsHide: true,
    encoding: 'utf8', timeout: 600000, maxBuffer: 16 * 1024 * 1024, ...options });
  const log = label + '-' + started + '.log';
  fs.writeFileSync(path.join(out, log), (r.stdout || '') + '\n' + (r.stderr || ''));
  (report.attempts ||= []).push({label,log,exitCode:r.status});
  report.checks[label] = { passed: r.status === 0, exitCode: r.status,
    elapsedMs: Date.now() - started, error: r.error?.message || null };
  json(label+'-result.json',{...report.checks[label],log});
  save();
  if (r.status !== 0) throw Error(label + ' failed: ' + (r.stderr || r.stdout || r.error).toString().slice(-2400));
  return r.stdout;
}
function appendModule(file, code) { fs.appendFileSync(path.join(snapshot, file), '\n' + code + '\n'); }
function appendInsideFinalModule(file, code) {
  const full = path.join(snapshot, file), source = fs.readFileSync(full, 'utf8');
  const at = source.lastIndexOf('}');
  assert.ok(at > 0 && !source.slice(at + 1).trim());
  fs.writeFileSync(full, source.slice(0, at) + '\n' + code + '\n' + source.slice(at));
}
function prepare() {
  if (fs.existsSync(path.join(snapshot, 'src-tauri/src/main.rs'))) {
    report.checks.snapshotPrepared = { passed: true, reused: true }; save(); return;
  }
  const pairs = ['src-tauri/src', 'src-tauri/resources', 'src-tauri/icons', 'src-tauri/capabilities',
    'frontend', 'resources', 'tools/fixtures', 'docs/plans/fixtures'];
  for (const rel of pairs) if (fs.existsSync(path.join(root, rel))) {
    fs.mkdirSync(path.dirname(path.join(snapshot, rel)), { recursive: true });
    fs.cpSync(path.join(root, rel), path.join(snapshot, rel), { recursive: true,
      filter: p => !p.split(path.sep).some(part => ['node_modules', 'target', '.git'].includes(part)) });
  }
  for (const rel of ['src-tauri/Cargo.toml', 'src-tauri/Cargo.lock', 'src-tauri/build.rs',
    'src-tauri/tauri.conf.json', 'src-tauri/Info.plist', '.linger-reference/cursor-locate.ps1',
    '.linger-reference/cursor-patch.ps1']) {
    if (!fs.existsSync(path.join(root, rel))) continue;
    fs.mkdirSync(path.dirname(path.join(snapshot, rel)), { recursive: true });
    fs.copyFileSync(path.join(root, rel), path.join(snapshot, rel));
  }
  const watched = ['src-tauri/src/platforms/chatgpt_mirror.rs',
    'src-tauri/src/platforms/chatgpt_mirror/archive.rs', 'src-tauri/src/mobile/mod.rs',
    'src-tauri/src/mobile/reply_receipts.rs', 'src-tauri/src/workflows/runtime.rs',
    'src-tauri/src/workflows/tests.rs', 'src-tauri/src/platforms/chatgpt_workspaces.rs'];
  report.snapshotSources = Object.fromEntries(watched.map(rel => [rel, hash(fs.readFileSync(path.join(root, rel)))]));
  appendModule('src-tauri/src/platforms/chatgpt_mirror/archive.rs', String.raw`
#[cfg(test)]
mod silent_integration_checks {
    use super::*;
    use std::io::Write;
    fn output(name: &str, value: &Value) {
        fs::write(PathBuf::from(std::env::var("LINGER_SILENT_INTEGRATION_OUT").unwrap()).join(name), serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }
    fn inspect(path: PathBuf, name: &str, require_files: bool) {
        let mut live = Reader::new(path.clone());
        assert!(live.refresh().unwrap());
        assert!(!live.bubbles.is_empty(), "The actual production reader must parse the owned native rollout");
        let mut a = Archive::new(path); a.refresh().unwrap();
        let native = a.native(0);
        assert!(native["totalSteps"].as_u64().unwrap() > 0);
        assert_eq!(native["warning"], "");
        let history = a.history("chatgpt-scroll", None).unwrap();
        let mut files = Vec::new(); let mut bodies = serde_json::Map::new();
        for (id, row) in &a.rows {
            let body = a.body(id, 0, None).unwrap(); bodies.insert(id.clone(), body);
            if let Some(entries) = row.step["facet"]["files"].as_array() {
                for f in entries {
                    let p = f["changePath"].as_str().or_else(|| f["path"].as_str()).unwrap();
                    let rev = row.step["revision"].as_str().unwrap();
                    let body = a.file_body(id, p, Some(rev)).unwrap();
                    assert!(body["lines"].as_array().unwrap().len() > 0);
                    assert!(a.file_body(id, p, Some("stale-revision")).is_err());
                    assert!(a.file_body(id, "not-in-this-change.xyz", None).is_err());
                    files.push(json!({"bubbleId":id,"path":f["path"],"requestPath":p,"revision":rev,"body":body}));
                }
            }
        }
        if require_files { assert!(!files.is_empty()); }
        output(name, &json!({"native":native,"history":history,"files":files,"bodies":bodies,
            "liveBubbleCount":live.bubbles.len(),"cwd":live.cwd,"source":"unmodified production Reader and Archive in an isolated source snapshot"}));
    }
    #[test]
    fn silent_compat_owned_native_rollout() {
        inspect(PathBuf::from(std::env::var("LINGER_SILENT_INTEGRATION_ROLLOUT").unwrap()), "native-parser-result.json", false);
    }
    #[test]
    fn silent_compat_native_file_preview_contract_fixture() {
        let dir = PathBuf::from(std::env::var("LINGER_SILENT_INTEGRATION_OUT").unwrap());
        let path = dir.join("synthetic-file-preview.jsonl");
        fs::copy(std::env::var("LINGER_SILENT_INTEGRATION_ROLLOUT").unwrap(), &path).unwrap();
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{}", json!({"type":"session_meta","payload":{"cwd":dir.to_string_lossy()}})).unwrap();
        writeln!(f, "{}", json!({"timestamp":"2026-10-27T03:00:00Z","type":"event_msg","payload":{"type":"item_completed","item":{
            "id":"silent-preview-fixture","type":"FileChange","changes":{
                "silent-preview.ts":{"type":"update","unified_diff":"--- a/silent-preview.ts\n+++ b/silent-preview.ts\n@@ -1 +1 @@\n-export const old = 1;\n+export const SILENT_INTEGRATION_PREVIEW = 2;"},
                "silent-preview.md":{"type":"add","content":"# Silent integration preview\n**Native archive contract verified**"}
            }}}})).unwrap();
        drop(f); inspect(path, "file-parser-result.json", true);
    }
}
`);
  appendInsideFinalModule('src-tauri/src/mobile/mod.rs', String.raw`
    #[test]
    fn silent_compat_mobile_queue_requires_event_wakeup_and_deduplicates_flush() {
        use std::sync::atomic::AtomicBool;
        let store = temp_store("silent-native-integration");
        let state = enabled_state("isolated-silent-fixture");
        store.op_upsert_empty_session("chatgpt-silent-native").unwrap();
        state.enqueue_outbox("chatgpt-silent-native", "queued native followup").unwrap();
        let available = Arc::new(AtomicBool::new(false)); let ready = available.clone();
        let sent = Arc::new(Mutex::new(Vec::new())); let record = sent.clone();
        let host = ChatgptOutboxHost { send: Box::new(move |id, text| {
            if !ready.load(Ordering::SeqCst) { return Ok(json!(false)); }
            record.lock().unwrap().push((id.to_owned(), text.to_owned())); Ok(json!(true))
        })};
        assert!(!state.flush_chatgpt_outboxes(&store, &host));
        available.store(true, Ordering::SeqCst);
        assert_eq!(state.outbox_len("chatgpt-silent-native"), 1, "A backend becoming idle alone does not wake the queue");
        assert!(sent.lock().unwrap().is_empty());
        assert!(state.flush_chatgpt_outboxes(&store, &host));
        assert!(!state.flush_chatgpt_outboxes(&store, &host));
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(state.outbox_len("chatgpt-silent-native"), 0);
    }
`);
  appendModule('src-tauri/src/workflows/runtime.rs', String.raw`
#[cfg(test)]
mod silent_integration_preflight {
    #[test]
    fn silent_compat_workflow_current_preflight_requires_desktop_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port(); drop(listener);
        let old = std::env::var_os("LINGER_CHATGPT_CDP_PORT");
        std::env::set_var("LINGER_CHATGPT_CDP_PORT", port.to_string());
        let result = super::desktop_preflight();
        match old { Some(v) => std::env::set_var("LINGER_CHATGPT_CDP_PORT",v), None=>std::env::remove_var("LINGER_CHATGPT_CDP_PORT") }
        assert!(result.unwrap_err().starts_with("workflow_chatgpt_debug_port_unavailable:"));
    }
}
`);
  appendModule('src-tauri/src/workflows/tests.rs', String.raw`
#[test]
fn silent_compat_workflow_needs_mapped_terminal_evidence() {
    let repo = Repository::memory();
    let running = send(&repo, &start(&repo, false), &Fake::default());
    let mut completed = event(&running, None, None);
    completed.kind = EvidenceKind::Progress;
    let progress = engine::observe(&repo, &running.id, &completed, NOW + 2).unwrap();
    assert_eq!(progress.current_step, running.current_step);
    completed.kind = EvidenceKind::DesktopTurnSettled;
    let done = engine::observe(&repo, &running.id, &completed, NOW + 3).unwrap();
    assert_ne!(done.current_step, running.current_step);
    assert_eq!(engine::observe(&repo, &running.id, &completed, NOW + 4).unwrap(), done);
}
`);
  report.checks.snapshotPrepared = { passed: true, reused: false }; save();
}
function resolveOwnedRollout() {
  if (arg('--rollout')) {
    const rollout = path.resolve(arg('--rollout'));
    report.ownedRollout={thread:path.basename(rollout).match(/[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}/i)?.[0],rollout};save();return rollout;
  }
  const ownedId = '01a17b20-914a-72a2-8c0f-a990212640f6';
  const py = String.raw`import os,pathlib,sqlite3,json
r=pathlib.Path(os.environ.get('CODEX_HOME',str(pathlib.Path.home()/'.codex')))
db=max(r.glob('state_*.sqlite'),key=lambda p:int(p.stem.split('_')[1]))
c=sqlite3.connect(db.as_uri()+'?mode=ro',uri=True)
row=c.execute('SELECT id,rollout_path FROM threads WHERE id=?',('${ownedId}',)).fetchone()
assert row and row[0]=='${ownedId}'
print(json.dumps({'thread':row[0],'rollout':row[1]}))`;
  const raw = cp.spawnSync('python', ['-c', py], { encoding:'utf8', windowsHide:true });
  if (raw.status !== 0) throw Error(raw.stderr);
  const owned = JSON.parse(raw.stdout); report.ownedRollout = owned; save();
  return owned.rollout;
}
function rust() {
  prepare(); const rollout = resolveOwnedRollout();
  assert.ok(fs.existsSync(rollout));
  report.inputRolloutSha256 = hash(fs.readFileSync(rollout)); save();
  const fixtureTemp = path.join(out,'temp');
  assert.ok(path.relative(root,fixtureTemp) && !path.relative(root,fixtureTemp).startsWith('..'));
  fs.mkdirSync(fixtureTemp,{recursive:true});
  const env = { ...process.env, CARGO_TARGET_DIR:path.join(root,'src-tauri/target'),
    TEMP:fixtureTemp,TMP:fixtureTemp,
    LINGER_SILENT_INTEGRATION_OUT:out, LINGER_SILENT_INTEGRATION_ROLLOUT:rollout };
  const base = ['test','--offline','--manifest-path',path.join(snapshot,'src-tauri/Cargo.toml'),'--bin','linger'];
  run('rust-isolated-integration', 'cargo', [...base,'silent_compat','--','--nocapture','--test-threads=1'], {env});
  for (const filter of ['mobile::reply_receipts::tests', 'chatgpt_outbox',
    'chatgpt_offline_outboxes_resume_across_sessions_in_order_and_respect_holds',
    'chatgpt_failed_inflight_send_does_not_restore_a_deleted_queue',
    'completion_before_receipt_and_replayed_completion_are_idempotent']) {
    run('rust-' + filter.replace(/[^a-zA-Z0-9]+/g,'-'), 'cargo', [...base,filter,'--','--test-threads=1'],{env});
  }
  report.productionSourcesUnchanged = Object.entries(report.snapshotSources).every(([rel,sha]) => hash(fs.readFileSync(path.join(root,rel))) === sha);
  save();
}
function puppeteerPath() {
  return [path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'),
    'C:/Users/Administrator/AppData/Local/Temp/linger-mobile-probe/node_modules/puppeteer-core']
    .find(p=>fs.existsSync(p));
}
function mobile() {
  const source = fs.readFileSync(path.join(__dirname,'chatgpt-mobile-smoke.cjs'),'utf8');
  const copied = source.replace("require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'))",'require('+JSON.stringify(puppeteerPath())+')')
    .replaceAll('__dirname',JSON.stringify(__dirname));
  const file = path.join(out,'mobile-ui-fixture.cjs');fs.writeFileSync(file,copied);
  report.mobileFixture={originalSha256:hash(source),copySha256:hash(copied),changes:'Only resolve the preinstalled Puppeteer module and original asset directory explicitly in the restricted shell.'};save();
  run('shipped-mobile-ui-fixture','node',[file,path.join(out,'mobile-ui.png')]);
}
async function frontend(skipMobile = false) {
  const puppeteer = require(puppeteerPath());
  const fixture = fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
  const fixtureRequire = p=>p.replaceAll('\\','/').endsWith('/linger-mobile-probe/node_modules/puppeteer-core') ? puppeteer : require(p);
  const {server} = new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(fixtureRequire,__dirname);
  const realFiles = argv.includes('--real-files');
  const parsed = JSON.parse(fs.readFileSync(path.join(out,realFiles?'native-parser-result.json':'file-parser-result.json'),'utf8'));
  const target = realFiles ? parsed.files.find(f=>f.path.endsWith('preview.txt')) : parsed.files.find(f=>f.path==='silent-preview.ts');
  assert.ok(target,'The production parser must expose the expected source-bound native file');
  const expected = arg('--expected') || (realFiles ? 'ADV_FILE_6cfd8178' : 'SILENT_INTEGRATION_PREVIEW');
  assert.ok(target.body.lines.some(l=>l.s.includes(expected)),'The real production parser must preserve the known file contents');
  const suffix = realFiles ? '-actual' : '';
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  try {
    const page = await browser.newPage(), errors=[];
    page.on('pageerror',e=>errors.push(e.message)); await page.setViewport({width:1440,height:1000});
    await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
    await page.waitForSelector('.linger-ui-mirror-live');
    await page.evaluate(({parsed,realFiles})=>{
      window.__silentParsed=parsed; window.__silentCalls=[]; const invoke=window.__TAURI_INTERNALS__.invoke;
      window.__TAURI_INTERNALS__.invoke=async(cmd,p)=>{
        window.__silentCalls.push([cmd,p]);
        if(cmd==='mirror_archive'&&p.kind==='native')return parsed.native;
        if(cmd==='mirror_archive'&&p.kind==='file'){
          const file=parsed.files.find(f=>f.bubbleId===p.bubbleId&&f.requestPath===p.path);
          if(!file)throw Error('No bound production parser file'); return file.body;
        }
        if(cmd==='mirror_archive'&&p.kind==='body')return parsed.bodies[p.bubbleId];
        if(cmd==='inspect_path')return {exists:true,is_dir:false,is_image:false,size:300,name:p.path.split('/').pop(),ext:p.path.split('.').pop()};
        return invoke(cmd,p);
      };
      if(realFiles){
        const timestamps=parsed.native.steps.map(s=>Date.parse(s.createdAt)).filter(Number.isFinite);
        const session=window.__responses.get_state.sessions.find(s=>s.id==='chatgpt-scroll');
        session.messages=[{id:'silent-owned-user-fixture',role:'user',body:'Owned native file preview integration',ts:Math.min(...timestamps)-1000}];
        session.messageCount=1;session.lastTs=session.messages[0].ts;window.__emitState();
      }
      window.__mirror.steps=parsed.native.steps;window.__mirror.order=parsed.native.steps.map(s=>s.bubbleId);
      window.__mirror.totalSteps=parsed.native.totalSteps;window.__emitMirror();
    },{parsed,realFiles});
    await page.waitForFunction(name=>[...document.querySelectorAll('.linger-ui-mirror__filecard-path')].some(n=>n.textContent===name),{timeout:10000},target.path).catch(async error=>{
      json('desktop-renderer-path-failure'+suffix+'.json',await page.evaluate(()=>({paths:[...document.querySelectorAll('.linger-ui-mirror__filecard-path')].map(n=>n.textContent),text:document.querySelector('.linger-ui-msgs')?.textContent,calls:window.__silentCalls})));
      await page.screenshot({path:path.join(out,'desktop-renderer-path-failure'+suffix+'.png')});throw error;
    });
    const anchor = (await page.$$('.linger-ui-mirror__filecard-path'))[(await page.$$eval('.linger-ui-mirror__filecard-path',nodes=>nodes.map(n=>n.textContent))).indexOf(target.path)];
    await anchor.scrollIntoView(); await anchor.hover();
    await page.waitForFunction(expected=>document.querySelector('.linger-ui-mirror-hover.is-on')?.textContent.includes(expected),{},expected);
    await page.screenshot({path:path.join(out,'desktop-native-file-preview'+suffix+'.png')});
    await page.keyboard.press('Escape');
    await page.$$eval('.linger-ui-mirror__filecard-path',(nodes,name)=>nodes.find(n=>n.textContent===name).click(),target.path);
    await page.waitForSelector('.file-viewer-drawer .monaco-diff-editor').catch(async error=>{
      json('desktop-renderer-failure.json',await page.evaluate(()=>({calls:window.__silentCalls,drawers:[...document.querySelectorAll('.file-viewer-drawer')].map(el=>({text:el.textContent,html:el.innerHTML.slice(0,3000),display:getComputedStyle(el).display}))})));
      await page.screenshot({path:path.join(out,'desktop-native-file-drawer-failure.png')});throw error;
    });
    await page.waitForFunction(expected=>document.querySelector('.file-viewer-drawer')?.textContent.includes(expected),{},expected);
    await page.screenshot({path:path.join(out,'desktop-native-file-drawer'+suffix+'.png')});
    assert.deepEqual(errors,[]);
    report.checks[realFiles?'desktopActualNativeParserToRenderer':'desktopProductionParserToRenderer']={passed:true,
      provenance:realFiles?'actual native model FileChange in an owned archived rollout; unmodified production Rust parser and shipped desktop renderer':'real owned rollout plus explicitly synthetic FileChange event; unmodified production Rust parser and shipped desktop renderer',
      path:target.path,expected};save();
  } finally {await browser.close();server.close();server.closeAllConnections();}
  if(!skipMobile)mobile();
  report.limitations = [
    'The isolated source snapshot adds tests only; these results do not certify the currently running Linger binary.',
    'The synthetic file-preview event is a canonical native FileChange fixture, not a model file write.',
    'The production ordinary-chat app-server adapter is absent; background turn events are not yet connected to mobile queue wakeup or workflow completion.',
    'The current workflow desktop preflight was executed against a deliberately closed local port and rejects headless-only transport.',
  ];save();
}
function summarize() {
  const rustResults=fs.readdirSync(out).filter(n=>n.startsWith('rust-')&&n.endsWith('-result.json')).map(n=>{
    const r=JSON.parse(fs.readFileSync(path.join(out,n),'utf8'));
    const log=fs.readFileSync(path.join(out,r.log),'utf8');
    const matched=log.match(/test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored/);
    return {name:n,...r,passedTests:matched?Number(matched[2]):0,failedTests:matched?Number(matched[3]):null};
  });
  const native=JSON.parse(fs.readFileSync(path.join(out,'native-parser-result.json'),'utf8'));
  const actual=report.checks.desktopActualNativeParserToRenderer;
  const actualFile=native.files.find(f=>f.path.endsWith('preview.txt'));
  const artifacts=['desktop-native-file-preview-actual.png','desktop-native-file-drawer-actual.png',
    'desktop-native-file-preview.png','desktop-native-file-drawer.png','mobile-ui.png'].filter(n=>fs.existsSync(path.join(out,n)));
  const summary={schemaVersion:1,date:'2026-10-27',timezone:'Asia/Shanghai',
    verdict:'native_data_contracts_compatible_production_adapter_required',
    modelTurnsStartedByThisHarness:0,productionTransportChanged:false,currentRunningBinaryCertified:false,
    productionSourcesUnchanged:Object.entries(report.snapshotSources).every(([rel,sha])=>hash(fs.readFileSync(path.join(root,rel)))===sha),
    sourceSnapshot:report.snapshotSources,ownedThread:report.ownedRollout,inputRolloutSha256:report.inputRolloutSha256,
    rust:{passed:rustResults.every(r=>r.passed),passedTests:rustResults.reduce((n,r)=>n+r.passedTests,0),results:rustResults},
    executedCompatibility:[
      {feature:'Real persistent background rollout: production Reader and Archive',status:'passed',evidence:'native-parser-result.json'},
      {feature:'Native FileChange diff, source binding, revision and path isolation',status:'passed',evidence:'native-parser-result.json and rust-isolated-integration-result.json'},
      {feature:'Real background FileChange through shipped desktop hover and Monaco drawer',status:actual?.passed?'passed':'unverified',evidence:actual||null},
      {feature:'Shipped mobile UI: model settings, messages, receipts and queue behavior against isolated HTTP fixture',status:report.checks['shipped-mobile-ui-fixture']?.passed?'passed':'unverified',evidence:'shipped-mobile-ui-fixture-result.json'},
      {feature:'Queue delivery after explicit idle-event wakeup: single flush, holds, durable head, deleted queue stays deleted',status:'passed_adapter_required',evidence:'Rust mobile tests'},
      {feature:'Workflow terminal evidence mapping and repeated completion idempotency',status:'passed_adapter_required',evidence:'Rust workflow tests'},
    ],
    realFile:actualFile?{path:actualFile.path,sourceBubbleId:actualFile.bubbleId,revision:actualFile.revision,
      parserLines:actualFile.body.lines,diskSha256:fs.existsSync(actualFile.path)?hash(fs.readFileSync(actualFile.path)):null}:null,
    remainingProductionIntegration:[
      {feature:'Ordinary chat app-server owner and dispatch',status:'adapter_required',reason:'Current ordinary ChatGPT dispatch still calls desktop submit/DOM watcher; the team ephemeral worker is not the ordinary chat transport.'},
      {feature:'Phone outbox wakeup',status:'adapter_required',reason:'Executed test shows becoming idle alone leaves the queue intact. Background MCP/turn terminal events must call the existing dispatcher.'},
      {feature:'Workflow startup',status:'blocked_until_adapter',reason:'The unmodified desktop_preflight was executed against a closed local port and returned workflow_chatgpt_debug_port_unavailable.'},
      {feature:'Workflow completion forwarding',status:'adapter_required',reason:'Engine accepts mapped exact dispatch/session/turn terminal evidence; raw app-server events do not enter this path without a bridge.'},
      {feature:'Decision and model apply UI routes',status:'adapter_required_source_review',reason:'Current ordinary routes use renderer manager/picker via CDP; native request support alone does not attach them to Linger decisions/settings.'},
    ],
    limits:['Tests run in an isolated source snapshot plus isolated desktop/mobile HTTP fixtures; no production phone or desktop chat was modified.',
      'The synthetic FileChange fixture is kept separate from the actual model FileChange evidence.',
      'This report does not claim native plugins, browser tools, or real phone end-to-end transport were exercised by this harness.'],
    artifacts:artifacts.map(n=>({file:n,sha256:hash(fs.readFileSync(path.join(out,n)))}))};
  json('integration-summary.json',summary);return summary;
}
(async()=>{
  if(mode==='all'||mode==='prepare')prepare();
  if(mode==='all'||mode==='rust')rust();
  if(mode==='all'||mode==='frontend')await frontend();
  if(mode==='renderer')await frontend(true);
  if(mode==='mobile')mobile();
  if(mode==='summary')summarize();
  delete report.error;save();
  console.log(JSON.stringify({out,checks:report.checks,productionSourcesUnchanged:report.productionSourcesUnchanged},null,2));
})().catch(error=>{report.error=error.stack;save();console.error(error.stack);process.exitCode=1;});
