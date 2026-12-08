'use strict';
// Exercise shipped desktop/phone routing with legacy transport IDs, without a native window.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const desktop=fs.readFileSync(path.join(__dirname,'../frontend/assets/AppShell-BD2qs8dX.js'),'utf8');
const mobile=fs.readFileSync(path.join(__dirname,'../src-tauri/src/mobile/web/app.js'),'utf8');
function extract(source,name){
 const start=source.indexOf('function '+name+'(');assert.ok(start>=0,name);
 const body=source.indexOf('{',start);let depth=0;
 for(let i=body;i<source.length;i++){if(source[i]==='{')depth++;if(source[i]==='}'&&--depth===0)return source.slice(start,i+1);}
 throw Error('Unclosed function '+name);
}
const platform=s=>s?.platform||s?.extra?.platform||s?.payload?.platform;
const frame={sessions:[{id:'mcp-123-1',platform:'antigravity'},{id:'mcp-123-2',extra:{platform:'antigravity'}},{id:'mcp-123-3',platform:'cursor'}]};
const pc=new Function('lingerSessionIsAntigravity','lingerSessionIsChatgpt','lingerSessionIsGrok','lingerSessionIsAcpCli',extract(desktop,'lingerComposerOfSession')+'\n'+extract(desktop,'lingerMirrorComposerOf')+'\nreturn lingerMirrorComposerOf;')(s=>platform(s)==='antigravity',s=>platform(s)==='chatgpt',s=>platform(s)==='grok',s=>['claude','kiro'].includes(platform(s)));
const phone=new Function('frame','composerOf','lingerMobileLooksLikeComposerId','lingerMobileSessionIsChatgpt','lingerMobileSessionIsAntigravity','lingerMobileSessionIsGrok','lingerMobileSessionIsClaude','lingerMobileSessionIsKiro',extract(mobile,'composerFor')+'\nreturn composerFor;')(frame,new Map(),()=>false,s=>platform(s)==='chatgpt',s=>platform(s)==='antigravity',s=>platform(s)==='grok',s=>platform(s)==='claude',s=>platform(s)==='kiro');
for(const row of frame.sessions.slice(0,2)){assert.equal(pc(row),row.id);assert.equal(phone(row.id),row.id);}
assert.equal(pc(frame.sessions[2]),'');assert.equal(phone('mcp-123-3'),null);
assert.equal(pc({id:'antigravity-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'}),'antigravity-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee');
for(const engine of ['grok','chatgpt','claude','kiro','antigravity'])for(const field of ['platform','extra','payload']){
 const row={id:'mcp-123-'+(frame.sessions.length+1),[field]:field==='platform'?engine:{platform:engine}};frame.sessions.push(row);
 assert.equal(pc(row),row.id,engine+' desktop '+field);assert.equal(phone(row.id),row.id,engine+' phone '+field);
 assert.equal(pc({id:engine+'-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'}),engine+'-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee');
}
for(const row of [{id:'mcp-999-1'},{id:'mcp-999-2',platform:'grok-bot'},{id:'grokbot-owned',platform:'grok-bot'}]){frame.sessions.push(row);assert.equal(pc(row),'');assert.equal(phone(row.id),null);}
console.log('Cross-client desktop/phone MCP routing passed: Grok, ChatGPT, Claude, Kiro, Antigravity; Cursor and Grok Bot keep their separate sources.');
