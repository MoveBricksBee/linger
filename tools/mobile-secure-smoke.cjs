'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm'),crypto=require('node:crypto');
const secret='a'.repeat(64),workspaceId='workspace-fixture',challenge='c'.repeat(64),key=crypto.createHash('sha256').update('linger-e2ee-v1\0'+secret).digest();
const metadata={workspaceId,generation:7,e2ee:{version:1,challenge,required:true,serverNowMs:Date.now()}};
const aad=(purpose,e)=>Buffer.from(JSON.stringify([1,purpose,workspaceId,challenge,e.requestId,e.issuedAt]));
function encrypt(purpose,value,request,iv=crypto.randomBytes(12)){
 const e={version:1,workspaceId,challenge,requestId:request.requestId,issuedAt:request.issuedAt,iv:iv.toString('base64')};
 const cipher=crypto.createCipheriv('aes-256-gcm',key,iv);cipher.setAAD(aad(purpose,e));e.ciphertext=Buffer.concat([cipher.update(JSON.stringify(value),'utf8'),cipher.final(),cipher.getAuthTag()]).toString('base64');return e;
}
function decrypt(purpose,e){const bytes=Buffer.from(e.ciphertext,'base64'),cipher=crypto.createDecipheriv('aes-256-gcm',key,Buffer.from(e.iv,'base64'));cipher.setAAD(aad(purpose,e));cipher.setAuthTag(bytes.subarray(-16));return JSON.parse(Buffer.concat([cipher.update(bytes.subarray(0,-16)),cipher.final()]).toString());}
const vector={secret,envelope:encrypt('request',{method:'POST',path:'/api/reply',query:'client=fixture',body:'private fixture'}, {requestId:'interop-request',issuedAt:123},Buffer.alloc(12,4))};
if(process.argv.includes('--write-vector')){fs.mkdirSync('tools/fixtures',{recursive:true});fs.writeFileSync('tools/fixtures/mobile-secure-envelope.json',JSON.stringify(vector,null,2)+'\n');}
let mode='response',calls=[];
async function transport(url,options){
 calls.push({url,body:options.body});assert(!options.body.includes('private goal text'));assert(!url.includes(secret));
 const envelope=JSON.parse(options.body),request=decrypt('request',envelope);assert(!request.query.includes('s=phone-token'));assert(request.query.includes('workspaceId='+workspaceId));
 if(mode==='stream'){
  assert.equal(request.path,'/api/events');const packet=encrypt('frame',{sequence:1,frames:['event: state\ndata: {"phase":"ready"}\n\n']},envelope);
  const packet2=encrypt('frame',{sequence:2,frames:['event: mirror\ndata: {"text":"private goal text"}\n\n']},envelope);
  const text=[packet,packet,packet2].map(e=>'event: encrypted\ndata: '+JSON.stringify(e)+'\n\n').join('');
  return new Response(new ReadableStream({start(controller){for(let i=0;i<text.length;i+=19)controller.enqueue(new TextEncoder().encode(text.slice(i,i+19)));controller.close();}}),{headers:{'Content-Type':'text/event-stream'}});
 }
 assert.equal(request.path,'/api/reply');assert.equal(JSON.parse(request.body).text,'private goal text');
 const response=encrypt('response',{status:200,contentType:'application/json',bodyB64:Buffer.from('{"ok":true}').toString('base64')},envelope);
 if(mode==='tamper')response.ciphertext=response.ciphertext.slice(0,-4)+'AAAA';
 return new Response(JSON.stringify(response),{headers:{'Content-Type':'application/json'}});
}
const context=vm.createContext({window:{},crypto:crypto.webcrypto,TextEncoder,TextDecoder,URL,Response,ReadableStream,EventTarget,Event,MessageEvent,AbortController,btoa,atob,location:{origin:'https://fixture.example'},Date,Uint8Array,JSON,Error});
vm.runInContext(fs.readFileSync('src-tauri/src/mobile/web/secure-channel.js','utf8'),context);
(async()=>{
 const channel=await context.window.LingerSecure.create(secret,metadata,{token:'phone-token',deviceId:'machine-aaaaaaaa'},transport);
 const interop=await channel.open('request',vector.envelope,vector.envelope);assert.equal(interop.body,'private fixture');
 assert.equal((await channel.fetch('/api/reply?s=phone-token&client=fixture',{method:'POST',body:JSON.stringify({text:'private goal text'})})).status,200);
 mode='tamper';await assert.rejects(channel.fetch('/api/reply',{method:'POST',body:JSON.stringify({text:'private goal text'})}));
 mode='stream';const source=new channel.Source('/api/events?s=phone-token&client=fixture'),received=[];
 source.addEventListener('state',event=>received.push(['state',JSON.parse(event.data)]));source.addEventListener('mirror',event=>received.push(['mirror',JSON.parse(event.data)]));
 await new Promise((resolve,reject)=>{const timer=setTimeout(()=>{source.close();reject(Error('stream timeout'));},3000);source.onerror=()=>{clearTimeout(timer);resolve();};});
 assert.deepEqual(received,[['state',{phase:'ready'}],['mirror',{text:'private goal text'}]]);assert.equal(source.readyState,2);
 assert(calls.every(c=>c.url.startsWith('/api/secure?')));assert(calls.every(c=>!c.body.includes(secret)));console.log('PASS secure requests, WebCrypto interoperability, tamper rejection, fragmented SSE and duplicate suppression');
})().catch(error=>{console.error(error);process.exitCode=1;});
