/* AES-GCM peer channel. Pairing keys never enter account or relay requests. */
(() => {
  'use strict';
  const encoder=new TextEncoder(),decoder=new TextDecoder();
  const b64=bytes=>{let text='';for(let i=0;i<bytes.length;i+=8192)text+=String.fromCharCode(...bytes.subarray(i,i+8192));return btoa(text);};
  const bytes=text=>Uint8Array.from(atob(text),c=>c.charCodeAt(0));
  function parseEvents(text,emit){let tail=text,index;while((index=tail.indexOf('\n\n'))>=0){const block=tail.slice(0,index);tail=tail.slice(index+2);let type='message',data=[];for(const line of block.split('\n')){if(line.startsWith('event:'))type=line.slice(6).trim();if(line.startsWith('data:'))data.push(line.slice(5).trimStart());}if(data.length)emit(type,data.join('\n'));}return tail;}
  async function create(secret,metadata,identity,nativeFetch){
    if(!crypto.subtle||!/^[a-fA-F0-9]{64}$/.test(secret)||metadata.e2ee?.version!==1||!metadata.e2ee.challenge)throw Error('端到端配对不可用，请重新扫码');
    const key=await crypto.subtle.importKey('raw',await crypto.subtle.digest('SHA-256',encoder.encode('linger-e2ee-v1\0'+secret)),'AES-GCM',false,['encrypt','decrypt']);
    const workspaceId=metadata.workspaceId,challenge=metadata.e2ee.challenge,clockOffset=(metadata.e2ee.serverNowMs||Date.now())-Date.now();
    const aad=(direction,envelope)=>encoder.encode(JSON.stringify([1,direction,workspaceId,challenge,envelope.requestId,envelope.issuedAt]));
    async function seal(direction,value,request){const plain=encoder.encode(JSON.stringify(value));if(direction==='request'&&plain.length>24*1024*1024){const error=Error('加密请求超过 24 MiB，尚未发送，请减少附件后重试');error.deliveryRejected=true;throw error;}const iv=crypto.getRandomValues(new Uint8Array(12));const envelope={version:1,workspaceId,challenge,requestId:request.requestId,issuedAt:request.issuedAt,iv:b64(iv)};try{envelope.ciphertext=b64(new Uint8Array(await crypto.subtle.encrypt({name:'AES-GCM',iv,additionalData:aad(direction,envelope)},key,plain)));}catch(cause){const error=Error('本机加密失败，尚未发送');error.deliveryRejected=true;throw error;}return envelope;}
    async function open(direction,envelope,request){
      if(envelope.version!==1||envelope.workspaceId!==workspaceId||envelope.challenge!==challenge||envelope.requestId!==request.requestId||envelope.issuedAt!==request.issuedAt)throw Error('secure_context_mismatch');
      const plain=await crypto.subtle.decrypt({name:'AES-GCM',iv:bytes(envelope.iv),additionalData:aad(direction,envelope)},key,bytes(envelope.ciphertext));return JSON.parse(decoder.decode(plain));
    }
    async function start(input,options={}){
      const url=new URL(input,location.origin);if(url.origin!==location.origin)throw Error('cross_origin_auth_refused');
      url.searchParams.delete('s');url.searchParams.delete('k');url.searchParams.delete('relayAuth');url.searchParams.set('workspaceId',workspaceId);url.searchParams.set('generation',metadata.generation);
      const request={requestId:crypto.randomUUID(),issuedAt:Date.now()+clockOffset};
      const envelope=await seal('request',{method:options.method||'GET',path:url.pathname,query:url.search.slice(1),body:options.body||''},request);
      const target=new URL('/api/secure',location.origin);target.searchParams.set('s',identity.token);if(identity.deviceId)target.searchParams.set('device',identity.deviceId);if(url.searchParams.has('client'))target.searchParams.set('client',url.searchParams.get('client'));
      const response=await nativeFetch(target.pathname+target.search,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(envelope),signal:options.signal,cache:'no-store'});
      if(!response.ok)throw Error('加密通道未建立，请检查配对、电脑连接或中继版本');return{response,request};
    }
    const fetch=async(input,options={})=>{const {response,request}=await start(input,options);const result=await open('response',await response.json(),request);return new Response([204,205,304].includes(result.status)?null:bytes(result.bodyB64),{status:result.status,headers:{'Content-Type':result.contentType}});};
    class Source extends EventTarget{
      static CONNECTING=0;static OPEN=1;static CLOSED=2;
      constructor(url){super();this.readyState=0;this.controller=new AbortController();this.run(url);}
      close(){this.readyState=2;this.controller.abort();}
      emit(type,data){const event=data===undefined?new Event(type):new MessageEvent(type,{data});this.dispatchEvent(event);this['on'+type]?.(event);}
      async run(url){
        try{
          const {response,request}=await start(url,{signal:this.controller.signal});if(!response.headers.get('Content-Type')?.includes('text/event-stream'))throw Error('secure_stream_required');
          this.readyState=1;this.emit('open');const reader=response.body.getReader(),decode=new TextDecoder();let pending='',original='',sequence=0;
          try{while(this.readyState!==2){const {done,value}=await reader.read();if(done)break;pending+=decode.decode(value,{stream:true});if(pending.length>48*1024*1024)throw Error('secure_frame_limit');const frames=[];pending=parseEvents(pending,(type,data)=>{if(type!=='encrypted')throw Error('unencrypted_frame_refused');frames.push(data);});for(const data of frames){const packet=await open('frame',JSON.parse(data),request);if(packet.sequence<=sequence)continue;if(packet.sequence!==sequence+1||!Array.isArray(packet.frames))throw Error('secure_frame_sequence');sequence=packet.sequence;for(const frame of packet.frames)original=parseEvents(original+frame,(type,text)=>this.emit(type,text));}}}
          finally{await reader.cancel().catch(()=>{});}if(this.readyState!==2)throw Error('secure_stream_closed');
        }catch(error){if(this.readyState!==2){this.readyState=2;this.emit('error');}}
      }
    }
    return{fetch,Source,seal,open};
  }
  window.LingerSecure={create};
})();
