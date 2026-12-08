'use strict';
async function connect(url) {
  const socket=new WebSocket(url),pending=new Map();let serial=0;
  await new Promise((resolve,reject)=>{
    const timer=setTimeout(()=>{socket.close();reject(Error('CDP connection timeout'));},5000);
    socket.onopen=()=>{clearTimeout(timer);resolve();};
    socket.onerror=()=>{clearTimeout(timer);reject(Error('CDP connection failed'));};
  });
  socket.onmessage=event=>{
    const message=JSON.parse(event.data),item=pending.get(message.id);if(!item)return;
    pending.delete(message.id);clearTimeout(item.timer);
    message.error?item.reject(Error(message.error.message)):item.resolve(message.result);
  };
  socket.onclose=()=>{for(const item of pending.values()){clearTimeout(item.timer);item.reject(Error('CDP closed'));}pending.clear();};
  return {close:()=>socket.close(),call:(method,params={})=>new Promise((resolve,reject)=>{
    const id=++serial,timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timeout'));},20000);
    pending.set(id,{resolve,reject,timer});socket.send(JSON.stringify({id,method,params}));
  })};
}
async function mainPage(port=process.env.LINGER_CDP_PORT||'9336') {
  const version=await(await fetch('http://127.0.0.1:'+port+'/json/version',{signal:AbortSignal.timeout(5000)})).json();
  const browser=await connect(version.webSocketDebuggerUrl);let target;
  try{target=(await browser.call('Target.getTargets')).targetInfos.find(row=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(row.url));}
  finally{browser.close();}
  if(!target)throw Error('Linger main WebView unavailable');
  const page=await connect('ws://127.0.0.1:'+port+'/devtools/page/'+target.targetId);
  return {...page,evaluate:async expression=>{
    const result=await page.call('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});
    if(result.exceptionDetails)throw Error(result.exceptionDetails.exception?.description||result.exceptionDetails.text);
    return result.result.value;
  }};
}
module.exports={mainPage};
