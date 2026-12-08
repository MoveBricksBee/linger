// Real phone shell, isolated APIs: long inventories must remain scannable and operable.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const {pathToFileURL} = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const out = path.resolve(__dirname, '../.linger-recon/instructions/review-layout');
const sid = 'chatgpt-instructions-layout-fixture', streams = new Set(), errors = [];
const names = ['canvas-design','design-taste-frontend','frontend-design','impeccable','make-interfaces-feel-better','ui-ux-pro-max','documents','spreadsheets','imagegen','openai-docs','pdf','presentations','reverse-engineer-anything','skill-creator'];
const descriptions = [
  'Create beautiful visual art in .png and .pdf documents using design philosophy. You should use this skill when the user asks to create a poster, piece of art, design, or other static piece. Create original visual designs, never copying existing artists’ work to avoid copyright violations.',
  'tasteskill v2, the anti-slop frontend skill. Art direction for websites, distilled from a study of 247 curated gallery sites (One Page Love, Awwwards Sites of the Day). Deals researched directions and runs a look-and-fix loop on screenshots.',
  'Guidance for distinctive, intentional visual design when building new UI or reshaping an existing one. Helps with aesthetic direction, typography, and making choices that fit the product.'
];
const inventory = {ok:true, revision:'layout-v1', context:{contextId:'layout-context', hostId:'layout-host', engine:'chatgpt', transport:'silent', workspace:'\\\\?\\C:\\lcc\\workspace\\empty\\linger'},
  capabilities:{skill:'read_only', rule:'read_only', observeHost:true},
  resources:names.map((name,i)=>({kind:'skill', resourceId:'skill-'+i, name, description:descriptions[i%descriptions.length], sourceKind:'user',
    path:'C:\\Users\\Administrator\\.agents\\skills\\'+name+'\\SKILL.md', contentRevision:'v1', configuredMode:i===0?'unknown':'manual',
    observedLoaded:'unknown', controllable:i===0, reason:'来自配对电脑的用户技能目录。', importChain:[]})),
  coverage:{gaps:['宿主加载证据待确认。']}};
inventory.resources.push(...['AGENTS.md','用户规则'].map((name,i)=>({kind:'rule', resourceId:'rule-'+i, name, description:'当前会话的工作约定和项目说明。', sourceKind:i?'user':'project', path:'C:/项目/'+name, contentRevision:'v1', configuredMode:'always', observedLoaded:'unknown', controllable:false, reason:'当前项目规则。'})));
const frame = view => ({sessions:[{id:sid, platform:'chatgpt', title:'技能与规则布局检查', messages:[], lastTs:1}], viewSessionId:view,
  activeSession:view?{id:sid, platform:'chatgpt', title:'技能与规则布局检查', messages:[], lastTs:1}:null,
  bridgeConnected:true, chatgptPortUp:true, waitSnapshot:{pendingWaits:[], sessionRuntimeStatuses:{[sid]:{status:'waitingUser',since:1}}},
  busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]}, composerLive:{}, ts:Date.now()});
let files, browser, compactInventory = false;
const server = http.createServer(async (req,res)=>{
  const url = new URL(req.url,'http://fixture');
  const json = value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value));};
  if(url.pathname==='/api/events') {
    res.writeHead(200,{'content-type':'text/event-stream'}); streams.add(res); res.on('close',()=>streams.delete(res));
    return res.write('event: state\ndata: '+JSON.stringify(frame(null))+'\n\n');
  }
  let raw=''; for await(const chunk of req) raw+=chunk;
  const body=raw?JSON.parse(raw):{};
  if(url.pathname==='/api/connection') return json({ok:true, workspaceId:'layout-fixture', userId:null, generation:1, capabilities:['workspace-guard-v1']});
  if(url.pathname==='/api/state') return json(frame(url.searchParams.get('view')));
  if(url.pathname==='/api/view') return json({ok:true,frame:frame(body.sessionId)});
  if(url.pathname==='/api/instructions') {
    if(body.action==='content') return json({text:'Fixture original content'});
    return json(compactInventory ? {...inventory,resources:inventory.resources.filter(row=>row.kind==='rule' || row.resourceId==='skill-0')} : inventory);
  }
  if(url.pathname==='/api/session-autonomy') return json({available:true, concurrency:2, goals:[]});
  if(url.pathname.startsWith('/api/')) return json({ok:true, commands:[], models:[], steps:[], order:[]});
  const file=files.get(url.pathname==='/'?'/index.html':url.pathname);
  if(!file){res.statusCode=404;return res.end();}
  res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':file.endsWith('.woff2')?'font/woff2':file.endsWith('.png')?'image/png':'text/html');
  res.end(fs.readFileSync(file));
});
(async()=>{
  files=(await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve)); fs.mkdirSync(out,{recursive:true});
  browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const page=await browser.newPage(); page.setDefaultTimeout(10000); page.on('pageerror',e=>errors.push(e.message));
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,null,'layout-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt'));
  await page.goto('http://127.0.0.1:'+server.address().port+'/#k=fixture',{waitUntil:'networkidle2'});
  await page.waitForSelector('.session-item[data-session-id="'+sid+'"]');
  await page.click('.session-item[data-session-id="'+sid+'"]');
  await page.waitForSelector('.chat-more-entry'); await page.click('.chat-more-entry'); await page.click('.instructions-menu-entry');
  await page.waitForSelector('.instructions-resource'); await page.evaluate(()=>document.fonts.ready);
  await page.$eval('.linger-instructions',async n=>Promise.all(n.getAnimations().map(a=>a.finished.catch(()=>{}))));
  const motion = await page.$eval('.instructions-resource',async card=>{
    const from=card.getBoundingClientRect().height;
    card.querySelector('summary').click();
    const animation=card.getAnimations().find(a=>a.effect.target===card&&a.effect.getKeyframes()[0].height);
    if(!animation) throw Error('Disclosure should animate in normal motion mode');
    animation.playbackRate=.1; animation.currentTime=100;
    await new Promise(requestAnimationFrame);
    return {from,to:parseFloat(animation.effect.getKeyframes().at(-1).height),mid:card.getBoundingClientRect().height};
  });
  assert.ok(motion.mid>motion.from&&motion.mid<motion.to,JSON.stringify(motion));
  await page.screenshot({path:path.join(out,'disclosure-midpoint.png')});
  await page.$eval('.instructions-resource',async card=>{
    card.querySelector('summary').click();
    const closing = card.getAnimations().find(a=>a.effect.target===card&&a.effect.getKeyframes()[0].height);
    if (!(closing && card.dataset.revealing==='closing' && card.querySelector('details').open &&
      card.querySelector('.instructions-detail-body').inert)) throw Error('The outgoing detail should stay painted and inert while closing');
    await Promise.all(card.getAnimations({subtree:true}).map(a=>a.finished.catch(()=>{})));
  });
  assert.ok(await page.$eval('.instructions-resource',(n,height)=>!n.querySelector('details').open&&!n.dataset.revealing&&Math.abs(n.getBoundingClientRect().height-height)<1,motion.from),'Reversing disclosure settles to the original layout');
  const reopened = await page.$eval('.instructions-resource',async card=>{
    const summary=card.querySelector('summary'), details=card.querySelector('details');
    const settled=()=>Promise.all(card.getAnimations({subtree:true}).map(a=>a.finished.catch(()=>{})));
    summary.click(); await settled();
    summary.click();
    const exit=card.getAnimations().find(a=>a.effect.target===card&&a.effect.getKeyframes()[0].height);
    exit.pause(); exit.currentTime=115;
    summary.click(); await settled();
    const ready=details.open&&!card.dataset.revealing&&!card.querySelector('.instructions-detail-body').inert;
    summary.click(); await settled();
    return ready;
  });
  assert.equal(reopened,true,'An interrupted close settles open and restores the controls');
  await page.evaluate(()=>{
    document.querySelector('[data-kind="rule"]').click();
    document.querySelector('[data-kind="skill"]').click();
  });
  assert.equal((await page.$$('.instructions-resource')).length,14,'Rapid tab reversal retains the latest inventory');
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  const measurements=[];
  for(const theme of ['light','dark']) for(const width of [320,390,430]) {
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    await page.evaluate(theme=>lingerMobileApplyTheme(theme),theme);
    const layout=await page.evaluate(()=>{
      const shell=document.querySelector('.linger-instructions'), content=shell.querySelector('.instructions-content');
      const controls=[...shell.querySelectorAll('.instructions-toolbar button')].map(n=>({top:n.getBoundingClientRect().top,height:n.getBoundingClientRect().height}));
      const card=content.firstElementChild, rect=card.getBoundingClientRect();
      return {width:innerWidth,scroll:shell.scrollWidth,client:shell.clientWidth,listTop:content.getBoundingClientRect().top, compact:shell.dataset.compact,
        cardHeight:rect.height,secondBottom:content.children[1].getBoundingClientRect().bottom, listBottom:content.getBoundingClientRect().bottom,
        fifthBottom:content.children[4].getBoundingClientRect().bottom,
        controls,descriptionHeight:card.querySelector('.instructions-description').getBoundingClientRect().height,
        descriptionLine:parseFloat(getComputedStyle(card.querySelector('.instructions-description')).lineHeight),
        hiddenPath:!card.querySelector('.instructions-path').checkVisibility(),hiddenToggle:!card.querySelector('.instructions-toggle').checkVisibility(),
        hiddenMetadata:[...card.querySelectorAll('.instructions-meta,.instructions-evidence,.instructions-readonly')].every(n=>!n.checkVisibility()),
        hiddenContext:!shell.querySelector('.instructions-target').checkVisibility(),
        hiddenFeedback:!shell.querySelector('.instructions-feedback').checkVisibility(),
        source:card.querySelector('.instructions-resource-source').textContent,
        verifyWidth:shell.querySelector('.instructions-observe').getBoundingClientRect().width,
        namedSummary:document.getElementById(card.querySelector('summary').getAttribute('aria-labelledby'))?.textContent==='canvas-design',
        inputSize:parseFloat(getComputedStyle(shell.querySelector('input')).fontSize),cards:content.children.length};
    });
    assert.equal(layout.cards,14); assert.equal(layout.compact,'false'); assert.ok(layout.scroll<=layout.client+1,JSON.stringify(layout));
    assert.ok(layout.listTop<210&&layout.cardHeight<120,JSON.stringify(layout));
    assert.ok(layout.descriptionHeight<=layout.descriptionLine+1&&layout.hiddenPath&&layout.hiddenToggle);
    assert.ok(layout.hiddenMetadata&&layout.hiddenContext&&layout.hiddenFeedback&&layout.namedSummary,JSON.stringify(layout));
    assert.ok(layout.controls.every(c=>c.height>=44&&Math.abs(c.top-layout.controls[0].top)<5),JSON.stringify(layout));
    assert.equal(layout.source,'用户'); assert.ok(layout.verifyWidth>=64,JSON.stringify(layout));
    assert.ok(layout.inputSize>=16); assert.ok(layout.fifthBottom<=layout.listBottom,JSON.stringify(layout));
    await page.screenshot({path:path.join(out,theme+'-'+width+'.png')}); measurements.push({theme,...layout});
  }
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true}); await page.evaluate(()=>lingerMobileApplyTheme('light'));
  await page.click('.instructions-details > summary');
  assert.ok(await page.$eval('.instructions-full-description',n=>n.checkVisibility()&&n.textContent.includes('copyright violations')));
  assert.ok(await page.$eval('.instructions-toggle',n=>n.checkVisibility()));
  assert.ok(await page.$eval('.instructions-evidence',n=>n.checkVisibility()),'Loading evidence remains accessible in details');
  assert.equal(await page.$eval('.instructions-resource',n=>n.getAnimations().length),0,'Reduced motion skips disclosure animation');
  await page.screenshot({path:path.join(out,'light-details.png')});
  await page.tap('.instructions-toggle');
  assert.ok(await page.$eval('.instructions-confirmation',n=>n.checkVisibility() && n.textContent.includes('所有项目')));
  assert.ok(await page.$eval('.instructions-confirm-apply',n=>n.getBoundingClientRect().height>=44));
  await page.screenshot({path:path.join(out,'light-user-source-confirmation.png')});
  await page.tap('.instructions-confirm-buttons button:first-child');
  await page.focus('.instructions-details > summary'); await page.$eval('.instructions-refresh',n=>n.click());
  await page.waitForFunction(()=>document.querySelector('.instructions-content').getAttribute('aria-busy')==='false');
  assert.ok(await page.$eval('.instructions-details > summary',n=>document.activeElement===n),'Refresh retains disclosure focus');
  await page.click('.instructions-details > summary');
  await page.click('.instructions-coverage > summary');
  assert.ok(await page.$eval('.instructions-target',n=>n.checkVisibility()&&n.textContent.includes('linger')),'Context remains accessible in source information');
  await page.click('.instructions-coverage > summary');
  await page.click('[data-kind="rule"]'); assert.equal((await page.$$('.instructions-resource')).length,2);
  assert.ok(await page.$eval('.instructions-observe', n=>n.hidden));
  await page.screenshot({path:path.join(out,'light-rules.png')});
  const palette = async () => page.$eval('.linger-instructions',shell=>{
    const canvas = document.createElement('canvas'); canvas.width = canvas.height = 1;
    const ctx = canvas.getContext('2d',{willReadFrequently:true});
    const read = (selector, key) => getComputedStyle(shell.querySelector(selector))[key];
    const luminance = color => {
      ctx.clearRect(0,0,1,1); ctx.fillStyle = color; ctx.fillRect(0,0,1,1);
      const [red,green,blue] = [...ctx.getImageData(0,0,1,1).data].slice(0,3).map(value=>{
        value /= 255; return value <= .04045 ? value / 12.92 : Math.pow((value + .055) / 1.055, 2.4);
      });
      return .2126*red+.7152*green+.0722*blue;
    };
    const contrast = (a,b) => {
      const fg = luminance(a), bg = luminance(b); return (Math.max(fg,bg)+.05)/(Math.min(fg,bg)+.05);
    };
    const headers = read('.instructions-chrome','backgroundColor');
    return { headers, list:read('.instructions-content','backgroundColor'),
      tabs:contrast(read('[role="tab"][aria-selected="true"]','color'),read('.instructions-tab-indicator','backgroundColor')),
      project:contrast(read('.instructions-project','color'),headers),
    };
  });
  compactInventory = true; await page.click('.instructions-refresh');
  await page.waitForFunction(()=>document.querySelector('.linger-instructions').dataset.compact==='true');
  const palettes = [];
  for (const theme of ['light','dark']) {
    await page.evaluate(value=>lingerMobileApplyTheme(value),theme);
    await page.click('[data-kind="skill"]'); const skill = await palette();
    await page.screenshot({path:path.join(out,theme+'-compact-skills.png')});
    await page.click('[data-kind="rule"]'); const rule = await palette();
    await page.screenshot({path:path.join(out,theme+'-compact-rules.png')});
    assert.notEqual(skill.headers,rule.headers); assert.notEqual(skill.list,rule.list);
    for (const colors of [skill,rule]) assert.ok(colors.tabs>=4.5&&colors.project>=4.5,JSON.stringify({theme,...colors}));
    palettes.push({theme,skill,rule});
  }
  fs.writeFileSync(path.join(out,'palettes.json'), JSON.stringify(palettes,null,2));
  assert.deepEqual(errors,[]); fs.writeFileSync(path.join(out,'measurements.json'),JSON.stringify(measurements,null,2));
  console.log('PASS: real mobile shell, 14 skills/2 rules, single-line summaries, five visible items, secondary text in details, named disclosures, 44px toolbar, 320/390/430 light/dark, reversible motion and retained focus. Screenshots: '+out);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  if(browser) await browser.close(); for(const stream of streams) stream.end(); server.closeAllConnections();
  await new Promise(resolve=>server.close(resolve));
});
