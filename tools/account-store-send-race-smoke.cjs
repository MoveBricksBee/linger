// Real IndexedDB, including WebKit's binary attachment fallback and draft ownership.
'use strict';
const assert=require('node:assert/strict'),http=require('node:http'),path=require('node:path'),fs=require('node:fs');
const childProcess=require('node:child_process'), spawn=childProcess.spawn;
childProcess.spawn=(command,args,options)=>spawn(command,args,{...options,windowsHide:true});
require('node:module').syncBuiltinESMExports();
const {chromium,webkit}=require(process.env.LINGER_PLAYWRIGHT_MODULE||(process.platform==='win32'?'D:/Python/Lib/site-packages/playwright/driver/package':'playwright'));
(async()=>{
  const server=http.createServer((_req,res)=>{res.setHeader('content-type','text/html');res.end('<!doctype html><title>Private storage fixture</title>');});
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));const reports=[];
  try{
    for(const [engine,type]of [['chromium',chromium],['webkit',webkit]]){
      const executablePath=process.env.CHROME_PATH||(process.platform==='win32'?'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe':null);
      const browser=await type.launch({headless:true,...(engine==='chromium'&&executablePath?{executablePath}:{})});
      try{
        const page=await browser.newPage();await page.goto('http://127.0.0.1:'+server.address().port);
        await page.addScriptTag({path:path.resolve(__dirname,'../src-tauri/src/mobile/web/account-store.js')});
        const result=await page.evaluate(async()=>{
          const {AccountStore,recordKey}=LingerAccountStore,store=await AccountStore.open();
          await store.identity(null,(meta,accounts)=>{accounts.push({id:'a',userId:'fixture-user',token:'private-fixture'});meta.activeAccountId='a';});
          const scope=JSON.stringify([location.origin,'fixture-user','fixture-workspace']);const cases=[];
          const unchangedImage={name:'unchanged.png',mimeType:'image/png',data:btoa('previously saved image')};
          const draft=[['background-image',{text:'retained',images:[unchangedImage]}]],imageVersions=new Map();
          await store.saveDrafts(scope,draft,imageVersions,'tab');
          const decode=window.atob;let unchangedDecodes=0;
          window.atob=value=>{if(value===unchangedImage.data)unchangedDecodes++;return decode(value);};
          try { await store.saveDrafts(scope,draft,imageVersions,'tab'); }
          finally { window.atob=decode; }
          const savedImage=(await store.images(scope,[unchangedImage.attachmentId]))[0];
          if(savedImage.data!==unchangedImage.data)throw Error('unchanged attachment bytes differ');
          for(const mode of ['unchanged','new-text','new-image']){
            const versions=new Map(),id='session-'+mode;
            const image={name:'old.png',mimeType:'image/png',data:btoa('original exact bytes')};
            await store.saveDrafts(scope,[[id,{text:'original',images:[image]}]],versions,'tab');
            const save=store.saveDrafts.bind(store);let injected=false;
            store.saveDrafts=async(...args)=>{
              const result=await save(...args);
              if(mode!=='unchanged'&&!injected&&args[1].some(([id])=>id.startsWith('__submission__'))){
                injected=true;
                await save(scope,[[id,{text:mode==='new-text'?'new draft':'original',images:mode==='new-image'?[{name:'new.png',mimeType:'image/png',data:btoa('new exact bytes')}]:[image]}]],versions,'tab');
              }
              return result;
            };
            const requestId=await store.prepareSubmission(scope,{sessionId:id,text:'original',images:[image],expectedLifecycleRevision:4},'tab',versions);
            store.saveDrafts=save;
            const draft=await store.get('drafts',recordKey(scope,id)),submission=await store.get('submissions',recordKey(scope,requestId));
            if (submission.expectedLifecycleRevision !== 4) throw Error('original lifecycle revision was not persisted');
            const originalImages=await store.images(scope,submission.attachmentIds);
            const newImages=await store.images(scope,draft.attachmentIds);
            cases.push({mode,deleted:!!draft.deleted,text:draft.text,images:newImages.map(i=>i.data),originalText:submission.text,originalImage:originalImages[0].data});
          }
          const quotaStore=new AccountStore(store.db);let attempts=0;
          quotaStore.tx=async()=>{attempts++;throw new DOMException('Blob storage quota exceeded','QuotaExceededError');};
          let quotaError;try{await quotaStore.saveDrafts(scope,[['quota',{text:'retained',images:[{name:'a',data:btoa('bytes')}]}]],new Map(),'tab');}catch(e){quotaError=e.name;}
          const attachments=await store.partition('attachments',scope),validId=attachments[0].attachmentId;
          const reads={empty:(await store.images(scope,[])).length,valid:(await store.images(scope,[validId])).length};
          const urls=new Set();
          for(const [mode,readScope,ids]of [['missing',scope,[validId,'missing-image']],['other-scope',scope+'-other',[validId]]]){
            try{await store.images(readScope,ids,urls);reads[mode]='silently accepted';}catch(e){reads[mode]=e.message;}
          }
          reads.previewUrlsAfterFailure=urls.size;
          await store.put('attachments',{id:recordKey(scope,'empty-content'),scope,attachmentId:'empty-content',mimeType:'image/png'});
          try{await store.images(scope,['empty-content']);reads.corrupt='silently accepted';}catch(e){reads.corrupt=e.message;}
          await store.prepareSubmission(scope,{sessionId:'late-ack',requestId:'late-ack-recovery',text:'one original',images:[{name:'old.png',data:btoa('original bytes')}]},'tab',new Map());
          await store.submissionResult(scope,'late-ack-recovery','rejected');
          await store.submissionResult(scope,'late-ack-recovery','accepted',{accepted:true});
          await store.submissionResult(scope,'late-ack-recovery','unknown');
          const retained=await store.get('submissions',recordKey(scope,'late-ack-recovery'));
          await store.confirmReplyEcho(scope,'late-ack-recovery','late-ack');
          const receipt=await store.get('submissions',recordKey(scope,'late-ack-recovery'));
          const other=await AccountStore.open(), sessionId='concurrent', versions=new Map(), body={sessionId,text:'one intent',images:[]};
          const id=await store.prepareSubmission(scope,body,'tab',versions);
          let offset=0;const now=Date.now;Date.now=()=>now()+offset;
          const claims=()=>Promise.all([store,other].map(db=>db.claimReplyRetry(scope,id,sessionId)));
          let counts, manual;
          try {
            counts=[];for(let i=0;i<3;i++){counts.push((await claims()).filter(Boolean).length);offset+=6000;}
            await store.submissionResult(scope,id,'unknown');
            const saved=await store.failReply(scope,id,sessionId,'未收到桌面确认',true);
            versions.set(sessionId,saved.revision);
            manual=await store.prepareSubmission(scope,body,'tab',versions);
          } finally {Date.now=now;other.db.close();}
          const reopened=await store.get('submissions',recordKey(scope,manual));
          await store.failReply(scope,id,sessionId,'未收到桌面确认',true);
          await store.submissionResult(scope,id,'accepted',{accepted:true});
          const raced=await store.prepareSubmission(scope,{...body,replyOriginId:id},'tab',versions);
          const retrySession = 'rejected-race', retryBody = { sessionId: retrySession, text: 'retry this message' };
          const oldId = await store.prepareSubmission(scope, retryBody, 'tab', new Map());
          await store.submissionResult(scope, oldId, 'rejected', { error: 'desktop disconnected' });
          const restored = await store.failReply(scope, oldId, retrySession, 'desktop disconnected', true);
          const retryVersions = () => new Map([[retrySession, restored.revision]]);
          const peer = await AccountStore.open();
          const retries = await Promise.allSettled([
            store.prepareSubmission(scope, { ...retryBody, replyOriginId: oldId, retryRejected: true }, 'tab', retryVersions()),
            peer.prepareSubmission(scope, { ...retryBody, replyOriginId: oldId }, 'peer', retryVersions()),
          ]);
          peer.db.close();
          await store.failReply(scope, oldId, retrySession, 'late original rejection', true);
          const replaced = await store.get('submissions', recordKey(scope, oldId));
          const retriedDraft = await store.get('drafts', recordKey(scope, retrySession));
          const winners = retries.filter(result => result.status === 'fulfilled').map(result => result.value);
          return {cases,unchangedDecodes,binaryFallback:!!store.binaryAttachments,quotaError,quotaAttempts:attempts,quotaFallback:!!quotaStore.binaryAttachments,reads,
            lateAck:{state:receipt.state,text:receipt.text,attachments:receipt.attachmentIds.length,retainedBeforeHistory:retained.attachmentIds.length},
            counts,manualReusesId:manual===id&&reopened.readFirst,lateReceiptTap:raced===id,
            rejectedRace: { newSubmissions: winners.length, replaced: replaced.noticeDismissed && replaced.retryRequestId === winners[0], draftCleared: retriedDraft.deleted }};
        });
        for(const item of result.cases){
          assert.equal(item.originalText,'original');assert.equal(item.originalImage,Buffer.from('original exact bytes').toString('base64'));
          assert.equal(item.deleted,item.mode==='unchanged');
          if(item.mode==='new-text')assert.equal(item.text,'new draft');
          if(item.mode==='new-image')assert.deepEqual(item.images,[Buffer.from('new exact bytes').toString('base64')]);
        }
        assert.equal(result.unchangedDecodes,0,'Saving other drafts must not decode unchanged images again');
        assert.equal(result.quotaError,'QuotaExceededError');assert.equal(result.quotaAttempts,1);assert.equal(result.quotaFallback,false);
        assert.equal(result.reads.empty,0);assert.equal(result.reads.valid,1);
        for(const mode of ['missing','other-scope','corrupt'])assert.equal(result.reads[mode],'attachment_content_missing',mode+' must preserve the full draft instead of dropping an attachment');
        assert.equal(result.reads.previewUrlsAfterFailure,0,'A failed read must not allocate partial image previews');
        assert.deepEqual(result.lateAck,{state:'accepted',text:'',attachments:0,retainedBeforeHistory:1},'Retain accepted original until the history echo and never downgrade');
        assert.deepEqual(result.counts,[1,1,0],'Competing tabs share one two-retry limit');
        assert.equal(result.manualReusesId,true,'An unchanged uncertain draft only resumes its original ID');
        assert.equal(result.lateReceiptTap,true,'Acceptance between a tap and durable preparation cannot create a second submission');
        assert.deepEqual(result.rejectedRace, { newSubmissions: 1, replaced: true, draftCleared: true },
          'A retry and a concurrent composer send replace the rejected notice once without restoring it again');
        reports.push({engine,...result});
      }finally{await browser.close();}
    }
    const out=path.join(process.env.LINGER_TEST_OUTPUT || path.resolve(__dirname,'../.linger-recon/cross-platform-send-20261104'),'account-store-result.json');fs.mkdirSync(path.dirname(out),{recursive:true});
    fs.writeFileSync(out,JSON.stringify({passed:true,reports},null,2));console.log(JSON.stringify({passed:true,reports}));
  }finally{await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
