// Delayed durable preparation must never consume another conversation's draft.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const source=fs.readFileSync(path.join(__dirname,'../src-tauri/src/mobile/web/app.js'),'utf8');
function extract(name,optional=false){
  const re=new RegExp('(?:async )?function '+name+'\\('),match=re.exec(source);
  if(!match){if(optional)return '';throw Error('Missing '+name);}
  const at=match.index,start=source.indexOf('{',at);let depth=0;
  for(let i=start;i<source.length;i++){if(source[i]==='{')depth++;if(source[i]==='}'&&--depth===0)return source.slice(at,i+1);}
  throw Error('Unclosed '+name);
}
const functions=['messageKey','latestUserKey','rememberedOutboxItems','shouldPreviewOutbox','currentComposerDraft','sameComposerDraft','consumeSubmittedComposer','beginPendingSend','sendingInView','modelSavingInView','sendBlockedInView','beginChatSnap','releaseOpenSnap','sendText'].map(name=>extract(name,['sameComposerDraft','consumeSubmittedComposer'].includes(name))).join('\n');
(async()=>{
  const failures=[],passed=[];
  for(const mode of ['switch-view','edit-current','background-new-draft','stop-context','same-draft','scroll-before-prepare','replace-review']){
    let release;
    const oldImage={name:'old.png',mimeType:'image/png',data:'b2xk'},newImage={name:'new.png',mimeType:'image/png',data:'bmV3'};
    const input={value:'old question',getBoundingClientRect:()=>({width:100})},button={disabled:false};
    const posted=[],appended=[],positioned=[];
    const originalReview=mode==='replace-review'?{id:'review-1',body:'Original review evidence'}:null;
    const g={view:'A',sending:false,firstRepliesInFlight:new Set(),frame:{},outboxSnapshots:new Map(),preparingOutboxItem:null,composerImages:[oldImage],composerReview:originalReview,composerDrafts:new Map([['A',{text:'old question',images:[oldImage],review:originalReview}]]),
      pendingSends:[],replyDeliveries:new Map(),trackReply:()=>({draft:{}}),settleReplyNotice(){},followupHides:new Set(),chatgptModelSaves:new Set(),sessionModelBusy:false,sessionModelSavingId:'',
      context:{stopped:false,frozen:false,prepareSubmission:()=>new Promise(resolve=>{release=()=>resolve('same-request-id');}),scheduleSave(){}},
      $:id=>id==='input'?input:id==='send-btn'?button:{},window:{lingerInteractions:{send:()=>()=>{}}},
      anchorEpoch:0,chatJumps:null,chatSnapSessionId:'',snapReleaseFor:'',snapReleaseToken:0,
      anchorLatestMessage:()=>positioned.push(g.view),settleChatSnap:()=>positioned.push(g.chatSnapSessionId),rememberChatPosition(){},
      lifecycleBlocked:()=>false,lingerMobileComposerLiveOf:()=>({}),sessionListUi:null,setSending:value=>{g.sending=value;},showToast(){},renderAttachStrip(){},fitComposerInput(){},
      dropComposerDraft:id=>g.composerDrafts.delete(id),reportBusyDraft(){},
      pendingImageBody:(text,images)=>text+'\n![image](data:image/png;base64,'+images[0].data+')',
      waitOf:()=>null,runtimeStatusOf:()=>null,knownUserMessageIds:()=>[],appendPendingNode:(_box,item)=>appended.push(item.sessionId),
      rememberFollowupHide:id=>g.followupHides.add(id),clearFollowupHide(){},
      sessionForView:()=>({id:g.view,messages:[{id:'previous-'+g.view,role:'user'}]}),lingerMobileSessionIsGrok:()=>false,lingerMobileSessionIsGrokBot:()=>false,
      lingerMobileSessionIsChatgpt:()=>false,lingerMobileSessionIsClaude:()=>false,lingerMobileSessionIsKiro:()=>false,
      armOutgoingReply:()=>'',disarmOutgoingReply(){},markSessionReplying(){},requestViewFrame:async()=>{},renderOutbox(){},
      sendReplyRequest:async body=>{posted.push(body);return {ok:true,accepted:true};},
    };
    vm.createContext(g);vm.runInContext(functions+'\nthis.submit=sendText;',g);
    const pending=g.submit('old question',{clearInput:true,fromComposer:true,images:[oldImage]});
    if(mode==='switch-view'||mode==='background-new-draft'){
      g.view='B';input.value='B draft';g.composerImages=[newImage];g.composerDrafts.set('B',{text:input.value,images:[newImage]});
      if(mode==='background-new-draft')g.composerDrafts.set('A',{text:'new A draft',images:[newImage]});
    }
    if(mode==='edit-current'){input.value='new A draft';g.composerImages=[newImage];g.composerDrafts.set('A',{text:input.value,images:[newImage]});}
    if(mode==='replace-review'){
      g.composerReview={id:'review-2',body:'New review evidence'};
      g.composerDrafts.set('A',{text:input.value,images:[oldImage],review:g.composerReview});
    }
    if(mode==='stop-context')g.context.stopped=true;
    if(mode==='scroll-before-prepare')vm.runInContext('releaseOpenSnap()',g);
    release();await pending;
    try{
      assert.deepEqual(positioned,['same-draft','edit-current','replace-review'].includes(mode)?['A','A']:['A'],'Only the original reading intent positions the sent question');
      assert.equal(posted.length,mode==='stop-context'?0:1);
      if(posted.length){assert.equal(posted[0].sessionId,'A');assert.equal(posted[0].requestId,'same-request-id');assert.equal(posted[0].images[0].data,oldImage.data);}
      if(posted.length)assert.equal(g.pendingSends[0].previousUserKey,'previous-A','Delayed submission retains its original question boundary');
      if(mode==='same-draft'||mode==='scroll-before-prepare'){assert.equal(input.value,'');assert.equal(g.composerImages.length,0);assert.equal(g.composerDrafts.has('A'),false);}
      else if(mode==='stop-context'){assert.equal(input.value,'old question');assert.equal(g.composerImages[0],oldImage);}
      else if(mode==='replace-review'){
        assert.equal(posted[0].text,'old question\n\n'+originalReview.body);
        assert.equal(input.value,'old question');
        assert.equal(g.composerDrafts.get('A').review.id,'review-2');
      }
      else{assert.equal(input.value,mode==='edit-current'?'new A draft':'B draft');assert.equal(g.composerImages[0],newImage);}
      if(mode==='switch-view'){assert.deepEqual(appended,[]);assert.equal(g.composerDrafts.has('A'),false);}
      if(mode==='background-new-draft')assert.equal(g.composerDrafts.get('A').text,'new A draft');
      passed.push(mode);
    }catch(error){failures.push({mode,error:error.message});}
  }
  console.log(JSON.stringify({passed,failures}));assert.equal(failures.length,0);
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
