"""Desktop WebKit executing real phone assets; never counts as iPhone hardware."""
import json,os,subprocess,shutil,uuid,urllib.request
from pathlib import Path
from playwright.sync_api import sync_playwright

root=Path(__file__).resolve().parent.parent
out=root/'.linger-recon/decision-webkit'/uuid.uuid4().hex[:12];out.mkdir(parents=True)
fixture=subprocess.Popen([shutil.which('node'),str(root/'tools/chatgpt-decisions-ui-smoke.cjs')],env=dict(os.environ,LINGER_DECISION_FIXTURE_ONLY='1',LINGER_DECISION_ENGINE='chatgpt'),stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,encoding='utf-8',creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
report={'passed':False,'engine':'desktop-webkit','physicalDevice':'skipped; no hardware','hostOS':os.name,'productionConnections':0}
try:
 metadata=json.loads(fixture.stdout.readline());origin=metadata['origin'];sid=metadata['sid']
 def control(**values):
  return json.load(urllib.request.urlopen(urllib.request.Request(origin+'/fixture-control',data=json.dumps(values).encode(),headers={'Content-Type':'application/json'}),timeout=10))
 with sync_playwright()as pw:
  browser=pw.webkit.launch(headless=True);report['browserVersion']=browser.version
  context=browser.new_context(viewport={'width':390,'height':844},is_mobile=True,has_touch=True)
  context.add_init_script("localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt')")
  page=context.new_page();errors=[];page.on('pageerror',lambda error:errors.append(str(error)));page.set_default_timeout(15000)
  page.goto(origin+'/phone#k=fixture')
  control(phonePhase='replying');page.locator('.session-item.is-replying[data-session-id="'+sid+'"]').wait_for()
  page.locator('#status-filter [data-status="replying"]').click();page.locator('.session-item[data-session-id="'+sid+'"]').click()
  prompt={'source':'chatgpt','bubbleId':'webkit-during-execution','kind':'ask_question','title':'执行中的问题','questions':[{'id':'q','prompt':'选择执行分支','allowCustomText':True,'options':[{'id':'a','label':'甲'}]}]}
  control(decision=prompt,phonePhase='waitingUser',resumeAfterDecision=False);page.locator('#decision-card:not([hidden])').wait_for()
  assert page.locator('#chat-screen').is_visible(),'Native request must not trigger completed-reply navigation'
  assert page.evaluate("lingerMobileTurnedSessions({s:{status:'replying'}},{s:{status:'waitingUser',interactionKind:'decision'}}).length") == 0
  page.locator('#decision-card .decision-option-copy').click();page.locator('.decision-button--accept').click();page.locator('#decision-card').wait_for(state='hidden')
  assert page.locator('#chat-screen').is_visible()
  assert control()['calls'][-1]['bubbleId']=='webkit-during-execution'
  assert page.evaluate("lingerMobileTurnedSessions({s:{status:'waitingUser',interactionKind:'decision'}},{s:{status:'waitingUser'}}).length") == 0
  control(phonePhase='replying')
  control(phonePhase='waitingUser',resumeAfterDecision=False);page.locator('#list-screen').wait_for(state='visible')
  assert page.locator('#decision-card').is_hidden(),'Ordinary completed reply is not a decision'
  page.locator('#status-filter [data-status="all"]').click();page.locator('.session-item[data-session-id="'+sid+'"]').click()
  decision={'source':'mcp','bubbleId':'webkit-one','kind':'ask_question','title':'WebKit 中文决策','allowReject':True,'questions':[{'id':'q','prompt':'选择多个','selectionMode':'multiple','allowCustomText':True,'options':[{'id':'a','label':'甲'},{'id':'b','label':'乙'}]},{'id':'secret','prompt':'私密补充','secret':True,'required':False,'options':[]}]}
  control(decision=decision);page.locator('#decision-card:not([hidden])').wait_for()
  for checkbox in page.locator('#decision-card input[type=checkbox]').all():checkbox.check()
  page.locator('#decision-card textarea').fill('中文输入 fixture')
  control(fail=True);page.locator('.decision-button--accept').click();page.locator('.decision-error:not([hidden])').wait_for()
  assert page.locator('#decision-card textarea').input_value()=='中文输入 fixture'
  control(fail=False);page.locator('.decision-button--accept').click();page.locator('#decision-card').wait_for(state='hidden')
  answer=control()['calls'][-1];assert answer['answers'][0]['selectedOptionIds']==['a','b'];assert answer['answers'][0]['text']=='中文输入 fixture'
  first={**decision,'bubbleId':'webkit-head'};second={**decision,'bubbleId':'webkit-later'}
  control(decisions=[first,second]);page.locator('.decision-queue-select').wait_for();page.locator('#decision-card textarea').fill('保留草稿')
  page.select_option('.decision-queue-select','webkit-later');page.select_option('.decision-queue-select','webkit-head')
  assert page.locator('#decision-card textarea').input_value()=='保留草稿'
  page.set_viewport_size({'width':320,'height':420})
  page.wait_for_function("innerWidth===320&&document.getElementById('app').clientHeight<=420")
  layout=page.evaluate("""()=>{const card=document.querySelector('#decision-card').getBoundingClientRect(),actions=document.querySelector('.decision-actions').getBoundingClientRect();return{width:innerWidth,page:document.documentElement.scrollWidth,bottom:card.bottom,height:visualViewport.height,actions:actions.bottom}}""")
  assert layout['page']<=layout['width'] and layout['bottom']<=layout['height']+1 and layout['actions']<=layout['height']+1,layout
  page.screenshot(path=str(out/'phone-webkit-decision.png'))
  control(holdState=True);page.evaluate("const event=new Event('pageshow');Object.defineProperty(event,'persisted',{value:true});dispatchEvent(event)")
  page.wait_for_function("document.querySelector('.decision-button--accept')?.disabled")
  control(decisions=None,decision=None,holdState=False);page.locator('#decision-card').wait_for(state='hidden')
  assert not errors,errors
  page.screenshot(path=str(out/'phone-webkit.png'));browser.close()
  report.update(passed=True,inExecutionDecision=True,completedReplyIsNotDecision=True,multiSelect=True,optionalSecret=True,queueDraft=True,retry=True,bfcacheBarrier=True,compactLayout=layout)
finally:
 fixture.terminate();fixture.wait(timeout=10);(out/'result.json').write_text(json.dumps(report,indent=2),encoding='utf-8');print(json.dumps({'out':str(out),**report}))
