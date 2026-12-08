// Read-only DOM diagnostics: no navigation, clicks, input, emulation or viewport changes.
'use strict';
const fs = require('node:fs');
const {evaluate} = require('./chatgpt-desktop-probe.cjs');
const target = process.argv[2] || '';
const destination = process.argv[3];
if (target && !/^[a-zA-Z0-9-]+$/.test(target)) throw Error('Invalid test thread ID');
(async()=>{
  const result = await evaluate(`(async()=>{
    const target=${JSON.stringify(target)};
    const digest=async text=>{
      const bytes=new TextEncoder().encode(text);
      return [...new Uint8Array(await crypto.subtle.digest('SHA-256',bytes))].map(v=>v.toString(16).padStart(2,'0')).join('');
    };
    const selected=document.querySelector('[data-app-action-sidebar-thread-selected="true"]');
    const visible=node=>!!node && node.getBoundingClientRect().width>0 && !node.closest('[inert],[aria-hidden="true"]');
    const editors=[...document.querySelectorAll('[data-codex-composer]')].filter(visible);
    const targetNodes=target ? [...document.querySelectorAll('[data-app-action-sidebar-thread-id],[data-thread-id],a[href]')].filter(node=>
      ['data-app-action-sidebar-thread-id','data-thread-id','href'].some(a=>String(node.getAttribute(a)||'').includes(target))) : [];
    return {url:location.href,selectedAttributes:selected?[...selected.attributes].filter(a=>a.name.includes('thread')&&!a.name.includes('label')&&!a.name.includes('title')).map(a=>[a.name,a.value]):[],
      viewport:{innerWidth,innerHeight,outerWidth,outerHeight,devicePixelRatio},
      editorHashes:await Promise.all(editors.map(n=>digest(n.innerHTML))),
      projectIds:[...document.querySelectorAll('[data-app-action-sidebar-project-id]')].map(n=>n.getAttribute('data-app-action-sidebar-project-id')),
      targetThreadId:target,targetNodeCount:targetNodes.length,targetVisible:targetNodes.some(visible),
      promptSubmissions:0,navigations:0,inputMutations:0};
  })()`);
  if(destination)fs.writeFileSync(destination,JSON.stringify(result,null,2));
  console.log(JSON.stringify(result));
})().catch(error=>{console.error(error.message);process.exitCode=1});
