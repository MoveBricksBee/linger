// Shipped bridge with virtual sockets/timers. No production connection or model.
'use strict';
const fs=require('node:fs'),vm=require('node:vm'),assert=require('node:assert/strict'),{EventEmitter}=require('node:events');
function fixture(structured=true){
 const socket=()=>{const s=new EventEmitter();s.frames=[];s.writable=true;for(const method of ['setTimeout','setEncoding','setKeepAlive','unref','destroy','removeAllListeners'])if(!s[method])s[method]=()=>s;s.write=s.end=line=>s.frames.push(JSON.parse(line));return s;};
 const stdin=new EventEmitter();stdin.resume=()=>{};
 const context={Buffer,require(name){if(name==='fs')return {readFileSync:()=> '1',statSync:()=>({isDirectory:()=>true})};if(name==='net')return {connect:socket};return require(name);},process:{env:{},pid:1,cwd:()=>'/fixture',stdin,stdout:{write(){}},stderr:{write(){}}},setTimeout(callback,ms){return {callback,ms,unref(){}}},clearTimeout(){},setInterval(){return {unref(){}}},clearInterval(){}};
 vm.runInNewContext(fs.readFileSync('src-tauri/resources/mcp/linger_mcp_bridge.js','utf8')+'\nglobalThis.fixtureClass=WaitLink;',context);
 const decision=structured?{schemaVersion:1,decisionId:'q',questions:[]}:null;
 const link=new context.fixtureClass({requestId:'r',sessionId:'s',hello:{type:'bridgeHello',payload:{requestId:'r',decisionProtocolVersion:1}},waitFrame:{type:'waitRequest',payload:{decision}}});
 const s=socket();link.attachSocket(s,{first:true,port:1});const reply=link.attach({});s.emit('connect');
 return {link,s,reply,ack:()=>link.onFrame({type:'bridgeHelloAck',payload:{requestId:'r',decisionProtocolVersion:1}})};
}
(async()=>{
 const old=fixture();assert.equal(old.s.frames.length,1,'Only hello is sent before capability confirmation');old.link.protocolTimer.callback();await assert.rejects(old.reply,/尚未确认/);assert.equal(old.s.frames.filter(f=>f.type==='waitRequest').length,0);
 const incompatible=fixture();incompatible.link.onFrame({type:'bridgeHelloAck',payload:{requestId:'r',decisionProtocolVersion:0}});await assert.rejects(incompatible.reply,/不支持/);assert.equal(incompatible.s.frames.length,1);
 const supported=fixture();supported.link.onFrame({type:'bridgeHelloAck',payload:{requestId:'other',decisionProtocolVersion:1}});assert.equal(supported.s.frames.length,1);supported.ack();supported.ack();assert.equal(supported.s.frames.filter(f=>f.type==='waitRequest').length,1);
 supported.link.onFrame({type:'resolve',payload:{requestId:'r',sessionId:'s',decisionResponse:{decisionId:'q',action:'reject'},text:'typed'}});assert.equal((await supported.reply).decisionResponse.action,'reject');
 const bad=fixture();bad.ack();bad.link.onFrame({type:'resolve',payload:{requestId:'r',text:'ordinary text'}});await assert.rejects(bad.reply,/不能把普通文字/);
 const checked=fixture();checked.ack();checked.link.onFrame({type:'resolveChecked',payload:{requestId:'r',receiptId:'receipt',text:'ordinary text'}});await assert.rejects(checked.reply,/不能由普通文字/);assert.equal(checked.s.frames.at(-1).payload.accepted,false,'A plain-chat delivery receipt cannot consume a structured decision');
 const text=fixture(false);assert.equal(text.s.frames.filter(f=>f.type==='waitRequest').length,1,'Legacy text waits work without a new backend handshake');text.link.onFrame({type:'resolve',payload:{requestId:'r',text:'legacy reply'}});assert.equal((await text.reply).text,'legacy reply');
 console.log('PASS: old backend receives no structured wait; exact version/request handshake, one send, typed receipt required and legacy text compatibility.');
})().catch(e=>{console.error(e);process.exitCode=1});
