/* Shared presentation contracts. No script evaluation or filesystem access. */
(function (root) {
  'use strict';
  const aliases={js:'javascript',jsx:'javascript',mjs:'javascript',cjs:'javascript',ts:'typescript',tsx:'typescript',jsonc:'json',json5:'json',
    ps1:'powershell',psm1:'powershell',psd1:'powershell',pwsh:'powershell',bat:'dos',cmd:'dos',batch:'dos',sh:'bash',shell:'bash',zsh:'bash',
    py:'python',pyw:'python',md:'markdown',mdx:'markdown',mdown:'markdown',mkd:'markdown',yml:'yaml',rs:'rust',rb:'ruby',kt:'kotlin',kts:'kotlin',
    cc:'cpp',cxx:'cpp',hpp:'cpp',hh:'cpp',hxx:'cpp',h:'c',cs:'csharp',vue:'xml',svg:'xml',html:'xml',htm:'xml',xhtml:'xml',
    scss:'css',sass:'css',less:'css',toml:'ini',cfg:'ini',conf:'ini',properties:'ini',env:'ini',nu:'nushell',mak:'makefile',mk:'makefile',text:'plaintext',txt:'plaintext',log:'plaintext'};
  const media={image:/^(png|jpe?g|gif|webp|svg|avif|bmp|ico)$/,audio:/^(mp3|wav|m4a|ogg|flac|aac)$/,video:/^(mp4|webm|mov|m4v|avi)$/,
    office:/^(docx?|xlsx?|pptx?|odt|ods|odp|rtf)$/,archive:/^(zip|7z|rar|gz|br|tar)$/,binary:/^(exe|dll|so|dylib|wasm|bin|dat|pyc|o|obj|woff2?|ttf|otf|eot)$/};
  function fileFormat(path) {
    const name=String(path||'').split(/[\\/]/).pop().toLowerCase(),ext=name.includes('.')?name.split('.').pop():'';
    let language=aliases[ext]||ext||'plaintext';
    if (/^(?:dockerfile|containerfile)(?:\.|$)/.test(name)||ext==='dockerfile') language='dockerfile';
    if (/^(?:gnu)?makefile(?:\.|$)/.test(name)) language='makefile';
    if (/^\.(?:bashrc|bash_profile|bash_login|profile|zshrc|zshenv|zprofile)$/.test(name)) language='bash';
    if (/^\.env(?:\.|$)/.test(name)) language='ini';
    let kind='text';
    for(const key of ['image','audio','video','office','archive','binary'])if(media[key].test(ext)){kind=key;break;}
    if(ext==='pdf')kind='pdf';
    if(ext==='csv'||ext==='tsv')kind='table';
    if(language==='markdown')kind='markdown';
    if(language==='json')kind='json';
    if(/^(html?|xhtml)$/.test(ext))kind='html';
    return {name,ext,language,kind,preview:!['text','markdown','json'].includes(kind),
      binary:['image','audio','video','office','archive','binary','pdf'].includes(kind),
      editorLanguage:({bash:'shell',dos:'bat',xml:'xml'}[language]||language)};
  }
  function shellFormat(command,shell) {
    const source=String(command||''), first=source.trim().match(/^(?:&\s*)?(?:"([^"]+)"|'([^']+)'|(\S+))/);
    const name=value=>String(value||'').trim().replace(/^["']|["']$/g,'').split(/[\\/]/).pop().replace(/\.exe$/i,'').toLowerCase();
    const known=value=>{
      if(/^(pwsh|powershell|ps1|psm1|psd1)$/.test(value)||/\.ps[md]?1$/.test(value))return {language:'powershell',label:'PowerShell (.ps1)',prompt:'PS> '};
      if(/^(cmd|dos|batch|bat)$/.test(value)||/\.(bat|cmd)$/.test(value))return {language:'dos',label:/bat$/.test(value)?'Batch (.bat)':'CMD (.cmd)',prompt:'> '};
      if(value==='fish'||/\.fish$/.test(value))return {language:'fish',label:'Fish (.fish)',prompt:'> '};
      if(/^(nu|nushell)$/.test(value)||/\.nu$/.test(value))return {language:'nushell',label:'Nushell (.nu)',prompt:'> '};
      if(value==='zsh'||/\.zsh$/.test(value))return {language:'bash',label:'Zsh (.zsh)',prompt:'$ '};
      if(value==='bash'||/\.bash$/.test(value))return {language:'bash',label:'Bash (.sh)',prompt:'$ '};
      if(/^(sh|shell|dash|ksh)$/.test(value)||/\.sh$/.test(value))return {language:'bash',label:'Shell (.sh)',prompt:'$ '};
      return null;
    };
    const explicit=known(name(shell)); if(explicit)return explicit;
    // An explicitly unknown interpreter must never be mislabeled as Bash.
    const hint=name(shell);
    if(hint&&!/^(run_terminal_command_v2|execute|exec|run_command)$/.test(hint))return {language:'plaintext',label:hint,prompt:'> '};
    const invoked=known(name(first&&(first[1]||first[2]||first[3])));if(invoked)return invoked;
    const shebang=source.match(/^#!\s*(?:\S*\/)?(?:env\s+)?(bash|zsh|sh|dash|ksh|pwsh|powershell|fish|nu)\b/i);
    if(shebang)return known(shebang[1].toLowerCase());
    if(/\$(?:env:|PS\w*\b)|\b(?:Get|Set|Write|Select|Where|ForEach|Test|New|Remove|Invoke|ConvertTo|ConvertFrom|Join|Resolve)-[A-Z][\w-]*\b|^\s*param\s*\(/im.test(source))return known('powershell');
    if(/^\s*@?echo\s+off\b|^\s*(setlocal|endlocal)\b|%[\w()]+%|%%[A-Za-z]/im.test(source))return known('cmd');
    return {language:'plaintext',label:'Shell',prompt:'$ '};
  }
  const escape=text=>String(text??'').replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');
  let highlighter, markdownRenderer;
  const codeSources=new WeakMap();
  function configure(providers) {
    if(providers.highlight)highlighter=providers.highlight;
    if(providers.markdown)markdownRenderer=providers.markdown;
    if(root.document)for(const code of document.querySelectorAll('code[data-linger-language]'))paintCode(code);
  }
  function highlight(text,language) {
    try{return highlighter?highlighter(String(text??''),aliases[language]||language||'plaintext'):escape(text);}catch{return escape(text);}
  }
  function node(tag,cls,text){const el=document.createElement(tag);if(cls)el.className=cls;if(text!==undefined)el.textContent=text;return el;}
  function paintCode(code){const src=codeSources.get(code);if(src!==undefined)code.innerHTML=highlight(src,code.dataset.lingerLanguage).replace(/\r/g,'&#13;');}
  async function copyText(text) {
    if(root.navigator?.clipboard?.writeText){try{await navigator.clipboard.writeText(text);return;}catch{}}
    const field=node('textarea');field.value=text;field.style.cssText='position:fixed;opacity:0;pointer-events:none';document.body.append(field);field.select();field.setSelectionRange(0,text.length);
    let copied=false;try{copied=document.execCommand('copy');}finally{field.remove();}if(!copied)throw Error('复制失败');
  }
  function codeBlock(text,language,label) {
    const box=node('div','linger-format-code'),head=node('div','linger-format-code-head'),copy=node('button','', '复制');copy.type='button';
    copy.onclick=async event=>{event.stopPropagation();if(copy.getAttribute('aria-busy')==='true')return;const ui=root.lingerInteractions;const reset=ui?.feedback(copy,'pending');try{await copyText(String(text??''));reset?.();ui?.feedback(copy,'success',{message:'代码已复制'});}catch{reset?.();ui?.notify('复制失败，请重试或选中代码复制','error',{target:copy});}};
    head.append(node('span','',label||language||'文本'),copy);
    const pre=node('pre'),code=node('code','hljs language-'+(language||'plaintext'));code.dataset.lingerLanguage=language||'plaintext';codeSources.set(code,String(text??''));paintCode(code);pre.append(code);box.append(head,pre);return box;
  }
  function markdown(text,options) {
    const box=node('div','linger-format-markdown linger-format-content');
    const renderer=options?.markdown||markdownRenderer;
    if(renderer)box.innerHTML=renderer(String(text??''));
    else if(root.markdownit){const md=new root.markdownit({html:false,linkify:true,breaks:true});box.innerHTML=md.render(String(text??''));}
    else {box.textContent=text;box.classList.add('linger-format-plain');}
    for(const link of box.querySelectorAll('a')){link.target='_blank';link.rel='noopener noreferrer';}
    for(const code of box.querySelectorAll('pre > code')){
      const language=code.className.match(/language-([\w+-]+)/)?.[1]||'plaintext';codeSources.set(code,code.textContent);code.dataset.lingerLanguage=language;paintCode(code);
    }
    return box;
  }
  function body(full,step) {
    if(full?.kind&&full.kind!=='chatgpt-full')return full;
    const text=String(full?.text??''),meta=full?.terminal;
    if(meta){const chars=Array.from(text),{commandStart:start,commandChars:count,outputStart:out,outputChars:length}=meta;
      if(![start,count,out,length].every(n=>Number.isSafeInteger(n)&&n>=0)||start+count>out||out+length>chars.length)throw Error('命令格式信息无效');
      return {kind:'term',command:chars.slice(start,start+count).join(''),output:chars.slice(out,out+length).join(''),shell:meta.shell,exitCode:meta.exitCode};}
    const view=full?.presentation;
    if(view){const chars=Array.from(text),start=view.outputStart,count=view.inputChars;
      if(![start,count].every(n=>Number.isSafeInteger(n)&&n>=0)||count>start||start>chars.length)throw Error('工具格式信息无效');
      return {kind:'tool',input:chars.slice(0,count).join(''),output:chars.slice(start).join(''),language:view.language,view:view.view,path:view.path};}
    const facet=step?.facet||{},raw=step?.preview?.command||facet.command;
    if(raw&&!step?.preview?.commandTruncated&&text.startsWith(raw+'\n\n'))return facet.activity==='command'||facet.type==='term'
      ?{kind:'term',command:facet.command||raw,output:text.slice(raw.length+2),shell:facet.shell}
      :{kind:'tool',input:raw,output:text.slice(raw.length+2)};
    return {kind:'tool',input:'',output:text,view:facet.view,path:facet.fullPath||facet.path};
  }
  function safeUrl(value){try{const url=new URL(value);return /^https?:$/.test(url.protocol)?url.href:null;}catch{return null;}}
  function prettyJson(source) {
    try{JSON.parse(source);}catch{return source;}
    let out='',depth=0,string=false,escaped=false,previous='';
    const indent=()=> '  '.repeat(depth);
    for(let i=0;i<source.length;i++){const char=source[i];
      if(string){out+=char;if(escaped)escaped=false;else if(char==='\\')escaped=true;else if(char==='"')string=false;continue;}
      if(/\s/.test(char))continue;
      if(char==='"'){string=true;out+=char;}
      else if(char==='{'||char==='['){out+=char;depth++;if(depth>100)return source;if(!/^[\s]*[}\]]/.test(source.slice(i+1)))out+='\n'+indent();}
      else if(char==='}'||char===']'){depth--;if(previous!=='{'&&previous!=='[')out+='\n'+indent();out+=char;}
      else if(char===',')out+=',\n'+indent();
      else if(char===':')out+=': ';
      else out+=char;
      previous=char;
      if(out.length>source.length*8+65536)return source;
    }
    return out;
  }
  function resultContent(text,options) {
    const source=String(text??''),box=node('div','linger-format-result');
    let parsed;try{parsed=JSON.parse(source);}catch{}
    if(parsed!==undefined){
      const links=[],seen=new Set();
      function collect(value,depth=0){if(!value||typeof value!=='object'||depth>12)return;
        if(safeUrl(value.url)&&!seen.has(value.url)){seen.add(value.url);links.push(value);}
        for(const child of Object.values(value))if(typeof child==='object')collect(child,depth+1);}
      collect(parsed);
      for(const value of links.slice(0,100)){const card=node('div','linger-format-web'),link=node('a','',String(value.title||value.url));link.href=safeUrl(value.url);link.target='_blank';link.rel='noopener noreferrer';card.append(link);if(value.snippet||value.text)card.append(node('p','',String(value.snippet||value.text)));box.append(card);}
      const code=codeBlock(prettyJson(source),'json','JSON');
      if(links.length){const raw=node('details','linger-format-raw');raw.append(node('summary','','完整 JSON'),code);box.append(raw);}else box.append(code);
    }else box.append(markdown(source,options));
    return box;
  }
  function fileButton(file,step,options) {
    const box=node('div','linger-format-file'),path=file.fullPath||file.path||'',format=fileFormat(path);
    const button=node('button','linger-format-file-open',file.path||path||'查看文件');button.type='button';
    const typeLabel=format.kind==='text'?(format.language==='plaintext'?'文本':format.language):({image:'图片',audio:'音频',video:'视频',office:'文档',archive:'压缩包',binary:'二进制',pdf:'PDF',table:'表格',markdown:'Markdown',json:'JSON',html:'网页'}[format.kind]||format.kind);
    const status=node('span','linger-format-status',typeLabel);
    let previewRef;
    button.onclick=async event=>{event.stopPropagation();button.disabled=true;status.textContent='正在加载…';
      try{
        if(previewRef&&root.lingerArtifacts)await root.lingerArtifacts.preview(previewRef,button);
        else if(options?.openFile)await options.openFile(path,file);
        else if(options?.request&&root.lingerArtifacts){const ref=await options.request({kind:'preview',bubbleId:file.sourceBubbleId||step.bubbleId,path:file.changePath||path});await root.lingerArtifacts.preview(ref,button);}
        else throw Error('文件预览尚未就绪');
        status.textContent=typeLabel;
      }catch(error){status.textContent=String(error.message||error);}finally{button.disabled=false;}};
    box.append(button,status);
    if(format.kind==='image'&&options?.request&&root.lingerArtifacts?.thumbnail&&root.IntersectionObserver){
      const image=node('img','linger-format-image');image.alt=file.path||path;image.loading='lazy';image.hidden=true;image.onclick=()=>button.click();box.append(image);
      const observer=new IntersectionObserver(async entries=>{if(!entries.some(entry=>entry.isIntersecting))return;observer.disconnect();
        try{previewRef=await options.request({kind:'preview',bubbleId:file.sourceBubbleId||step.bubbleId,path:file.changePath||path});image.src=await root.lingerArtifacts.thumbnail(previewRef);image.hidden=false;}
        catch{status.textContent='图片预览暂不可用，点击文件可重试';}});observer.observe(box);
    }
    return box;
  }
  function infer(step) {
    if(step?.kind==='tool'&&!step.facet&&/^(run_terminal_command_v2|execute|shell|bash|run_command)$/i.test(step.label||'')){
      const parts=String(step.detail||'').split(/\n→\s*/);
      return {...step,facet:{type:'term',command:step.preview?.command||parts[0],output:step.preview?.output||parts.slice(1).join('\n'),shell:step.shell||step.label}};
    }
    return step;
  }
  function content(step,expanded,options={}) {
    step=infer(step);
    const facet=step?.facet||{},box=node('div','linger-format-content');
    let value=expanded;
    if(value&&(!value.kind||value.kind==='chatgpt-full'))value=body(value,step);
    if(step?.kind==='text'&&!expanded)return markdown(step.detail||'',options);
    if(['error','missing','none','note'].includes(value?.kind)){box.append(node('div','linger-format-status',value.message||value.text||'这一步没有更多内容'));return box;}
    if(value?.kind==='diff'){
      const diff=node('div','linger-format-diff'),language=value.lang||fileFormat(facet.fullPath||facet.path).language;
      for(const line of value.lines||[]){const row=node('div','linger-format-diff-line '+(line.t==='+'?'is-add':line.t==='-'?'is-delete':''));
        row.append(node('span','linger-format-diff-number',line.n==null?'':String(line.n)),node('span','linger-format-diff-sign',line.t||' '));
        const code=node('code','hljs');code.dataset.lingerLanguage=language;codeSources.set(code,String(line.s||''));paintCode(code);row.append(code);diff.append(row);}
      box.append(diff);if(value.truncated)box.append(node('p','linger-format-status','显示内容已截断'));return box;
    }
    const command=value?.kind==='term'?value.command:facet.type==='term'||facet.activity==='command'?facet.command:null;
    if(command!=null){const format=shellFormat(command,value?.shell||facet.shell||step.label);box.append(codeBlock(command,format.language,format.label));
      const output=value?.kind==='term'?value.output:facet.output;if(output)box.append(node('pre','linger-format-output',output));
      const outcome=root.lingerChatgptMirror?.commandOutcome(step,value),exit=value?.exitCode??facet.exitCode;
      if(outcome)box.append(node('div',outcome.kind==='error'?'linger-format-error':'linger-format-status',outcome.label));
      else if(typeof exit==='number'&&exit!==0)box.append(node('div','linger-format-error','退出码 '+exit));return box;}
    if(facet.type==='search'){box.append(codeBlock(facet.pattern||step.detail||'','plaintext','搜索'));if(facet.scope)box.append(node('p','linger-format-status',facet.scope));if(typeof facet.hits==='number')box.append(node('p','linger-format-status',facet.hits+' 处命中'));return box;}
    if(facet.files?.length){for(const file of facet.files){
      box.append(fileButton(file,step,options));
      if(options.request){const details=node('details','linger-format-file-diff'),summary=node('summary','','查看改动'),host=node('div');details.append(summary,host);
        let loading=false;details.ontoggle=async()=>{if(!details.open||loading||host.childNodes.length)return;loading=true;host.textContent='正在读取改动…';
          try{const diff=await options.request({kind:'file',bubbleId:step.bubbleId,path:file.changePath||file.path,revision:step.revision});host.replaceChildren(content({...step,facet:{...file,type:'file'}},diff,options));}
          catch(error){host.textContent=String(error.message||error);host.onclick=()=>{host.replaceChildren();details.open=false;};}finally{loading=false;}};box.append(details);}
    }return box;}
    if(facet.type==='file'||facet.view==='image'||value?.view==='image'){
      const file={...facet,fullPath:facet.fullPath||value?.path||facet.path||facet.command};
      if(file.fullPath)box.append(fileButton(file,step,options));
      if(!expanded)return box;
    }
    if(value?.kind==='snippet'||value?.kind==='markdown'||value?.kind==='think'){
      const text=value.text||'',format=fileFormat(facet.fullPath||facet.path||'');
      box.append(value.kind==='markdown'||format.language==='markdown'?markdown(text,options):value.kind==='think'?markdown(text,options):codeBlock(text,value.lang||format.language,format.language));return box;}
    if(value?.kind==='tool'){
      if(value.input){let language=value.language, input=value.input;try{JSON.parse(value.input);input=prettyJson(value.input);language='json';}catch{}
        if(!language&&/^(?:exec|wait)$/.test(step.label))language='javascript';
        box.append(codeBlock(input,language||'plaintext',language==='json'?'参数 · JSON':'参数'));}
      if(value.output)box.append(resultContent(value.output,options));return box;}
    const raw=facet.command||step?.detail||'';
    if(raw)box.append(resultContent(raw,options));
    return box;
  }
  const openStates=new Map(),bodies=new Map(),stepViews=new WeakMap();
  function updateText(element,text) {
    text=String(text??'');
    if(element.textContent===text)return;
    const leaf=element.firstChild;
    if(leaf?.nodeType===3&&element.childNodes.length===1){
      if(text.startsWith(leaf.data)){leaf.appendData(text.slice(leaf.length));return;}
      if(leaf.data.startsWith(text)){leaf.deleteData(text.length,leaf.length-text.length);return;}
      let prefix=0;while(prefix<leaf.length&&prefix<text.length&&leaf.data[prefix]===text[prefix])prefix++;
      leaf.replaceData(prefix,leaf.length-prefix,text.slice(prefix));
    }else element.textContent=text;
  }
  function renderStep(initial,initialOptions={}) {
    let step=infer(initial),options=initialOptions;
    if(step.kind==='text')return markdown(step.detail||'',options);
    let key=(options.cacheScope||options.composerId||'')+'/'+step.bubbleId;
    const revisionOf=value=>JSON.stringify([value.revision,value.status,value.detail,value.facet]);
    let revision=revisionOf(step),epoch=0,loadingRevision='',rendered='',renderedCommand='',shown=null,deferred=false,warming=false;
    let command=step.facet?.activity==='command'||step.facet?.type==='term';
    const bodySource=value=>JSON.stringify([value.kind,value.facet?.type,value.facet?.activity,value.facet?.command,
      value.facet?.path,value.facet?.fullPath,value.facet?.sourceBubbleId,value.facet?.changePath,value.facet?.files,
      value.facet?.activity==='command'||value.facet?.type==='term'?null:value.detail]);
    const title=value=>{const outcome=command?root.lingerChatgptMirror?.commandOutcome(step,value):null;
      return command?(outcome?outcome.label+' · ':'查看命令 · ')+shellFormat(step.facet.command,step.facet.shell||step.label).label:step.facet?.path||'查看内容';};
    const details=node('details','linger-format-step'),summary=node('summary','',title(null));
    if(command)details.dataset.command='true';
    details.open=openStates.get(key)??!!(step.status==='loading');
    const host=node('div'),status=node('p','linger-format-status','正在读取完整内容…');
    status.hidden=true;status.setAttribute('role','status');details.append(summary,host,status);
    function updateTitle(value){
      if(options.compactSummary&&command){
        details.dataset.summary='compact';
        let preview=summary.querySelector('.linger-format-summary-command'),meta=summary.querySelector('.linger-format-summary-meta');
        if(!preview){preview=node('span','linger-format-summary-command');meta=node('span','linger-format-summary-meta');summary.replaceChildren(preview,meta);}
        const script=value?.kind==='term'?value.command:step.facet.command;
        const lines=String(script||'').trim().split(/\r?\n/);
        updateText(preview,lines[0]+(lines.length>1?' …':''));updateText(meta,' '+title(value));
      }else{delete details.dataset.summary;updateText(summary,title(value));}
    }
    function setStatus(text,visible){
      if(status.hidden===!visible&&(text===undefined||status.textContent===text))return;
      const restore=options.beforePaint?.(host);
      if(text!==undefined)updateText(status,text);
      status.hidden=!visible;
      restore?.();
    }
    function paint(value){
      const signature=JSON.stringify([step.kind,step.label,step.status,step.detail,step.facet,value]);
      if(signature===rendered&&(!deferred||!details.open&&!warming))return;
      const restore=options.beforePaint?.(host);
      shown=value;updateTitle(value);
      if(command){details.dataset.command='true';details.dataset.commandOutcome=root.lingerChatgptMirror?.commandOutcome(step,value)?.kind||'';}
      else {delete details.dataset.command;delete details.dataset.commandOutcome;}
      // Phone histories can contain hundreds of closed tools. Materialize a
      // never-opened body on demand; retain visited bodies and their selection.
      if(options.deferCollapsed&&!details.open&&!warming&&!host.firstElementChild){
        deferred=true;rendered=signature;restore?.();return;
      }
      deferred=false;
      const current=host.firstElementChild;
      const commandKey=JSON.stringify([value?.kind==='term'?value.command:step.facet?.command,value?.kind==='term'?value.shell:step.facet?.shell,step.label]);
      if(command&&(!value||value.kind==='term')&&renderedCommand===commandKey&&current?.firstElementChild?.classList.contains('linger-format-code')){
        const output=value?.kind==='term'?value.output:step.facet?.output,outcome=root.lingerChatgptMirror?.commandOutcome(step,value),exit=value?.exitCode??step.facet?.exitCode;
        const error=outcome?.kind==='error'?outcome.label:!outcome&&typeof exit==='number'&&exit!==0?'退出码 '+exit:null;
        for(const [cls,text] of [['linger-format-output',output||null],['linger-format-status',outcome&&outcome.kind!=='error'?outcome.label:null],['linger-format-error',error]]){
          const old=Array.from(current.children).find(child=>child.className===cls);
          if(text===null){old?.remove();continue;}
          if(old)updateText(old,text);else current.append(node(cls==='linger-format-output'?'pre':'div',cls,text));
        }
        rendered=signature;restore?.();return;
      }
      const next=content(step,value,options);
      // Keep the command, copy control and output text node while logs append.
      // Replacing a whole row on every revision resets focus and selection.
      if(command&&renderedCommand&&current?.firstElementChild?.classList.contains('linger-format-code')&&next.firstElementChild?.classList.contains('linger-format-code')){
        const code=current.firstElementChild,fresh=next.firstElementChild;
        if(code.outerHTML!==fresh.outerHTML)code.replaceWith(fresh);
        for(const cls of ['linger-format-output','linger-format-status','linger-format-error']){
          const old=Array.from(current.children).find(child=>child.className===cls),added=Array.from(next.children).find(child=>child.className===cls);
          if(old&&added)updateText(old,added.textContent);
          else if(old)old.remove();else if(added)current.append(added);
        }
      }else if(current?.outerHTML!==next.outerHTML)host.replaceChildren(next);
      rendered=signature;renderedCommand=command&&host.firstElementChild?.firstElementChild?.classList.contains('linger-format-code')?commandKey:'';
      restore?.();
    }
    paint(bodies.get(key)?.revision===revision?bodies.get(key).body:null);
    async function load(){if(!details.open||loadingRevision||!options.request||step._sourceId)return;
      const previous=bodies.get(key);if(previous?.revision===revision){paint(previous.body);return;}
      const requested=step,request=options.request,composerId=options.composerId,requestedRevision=revision,requestedKey=key,ticket=++epoch;
      loadingRevision=requestedRevision;setStatus('正在读取完整内容…',!host.textContent.trim());
      try{
        const facet=requested.facet||{};let result;
        if(facet.sourceBubbleId)result=await request({kind:'file',bubbleId:facet.sourceBubbleId,path:facet.changePath||facet.path,revision:requested.revision});
        else if(/^codex-(item|call|output)-/.test(requested.bubbleId||'')){
          if(!root.lingerChatgptMirror)throw Error('执行记录读取器尚未就绪');
          const full=await root.lingerChatgptMirror.fullBody(q=>request(q),composerId,requested.bubbleId);result=body(full,requested);
        }else {const response=await request({kind:'step',bubbleId:requested.bubbleId});result=response.body||response;}
        if(ticket!==epoch||requestedRevision!==revision)return;
        if(result?.kind==='none')result=null;
        bodies.set(key,{revision,body:result});if(bodies.size>400)bodies.delete(bodies.keys().next().value);
        paint(result);setStatus(undefined,false);
      }catch(error){if(ticket===epoch)setStatus(String(error.message||error)+' · 重新展开可重试',true);}
      finally{if(loadingRevision===requestedRevision)loadingRevision='';if((requestedRevision!==revision||requestedKey!==key)&&details.open)queueMicrotask(load);}}
    let motionReset=0;
    function finishMotion(){if(motionReset)root.clearTimeout(motionReset);motionReset=0;details.style.removeProperty('--linger-disclosure-height');}
    function warm(){if(!deferred)return;warming=true;try{paint(shown);}finally{warming=false;}}
    // Warm before the native disclosure opens, so it expands with real content.
    summary.addEventListener('click',()=>{
      if(!details.open)warm();
      if(!options.animateDisclosure||!root.CSS?.supports('selector(details::details-content)')
        ||root.CSS.supports('interpolate-size','allow-keywords')||root.matchMedia?.('(prefers-reduced-motion: reduce)').matches)return;
      // WebKit supports ::details-content but not intrinsic-size interpolation.
      // A measured endpoint keeps the native open/closed semantics and reversal.
      const height=[host,status].filter(element=>!element.hidden).reduce((total,element)=>{
        const style=root.getComputedStyle(element);
        return total+element.scrollHeight+(parseFloat(style.marginTop)||0)+(parseFloat(style.marginBottom)||0);
      },0);
      details.style.setProperty('--linger-disclosure-height',Math.ceil(height)+'px');
      void details.offsetHeight;
      if(motionReset)root.clearTimeout(motionReset);
      motionReset=root.setTimeout(finishMotion,500);
    });
    details.addEventListener('transitionend',event=>{
      if(event.target===details&&['block-size','height'].includes(event.propertyName))finishMotion();
    });
    stepViews.set(details,{get key(){return key;},composerId:options.composerId,bubbleId:step.bubbleId,update(next,nextOptions){
      const nextStep=infer(next),nextRevision=revisionOf(nextStep);
      const nextKey=(nextOptions.cacheScope||nextOptions.composerId||'')+'/'+nextStep.bubbleId;
      const rebound=nextKey!==key;
      options=nextOptions;
      if(nextRevision===revision&&!rebound){if(!options.deferCollapsed)warm();return;}
      const sameSource=!rebound&&bodySource(step)===bodySource(nextStep);
      step=nextStep;revision=nextRevision;key=nextKey;epoch++;setStatus(undefined,false);
      if(rebound){openStates.set(key,details.open);if(openStates.size>1000)openStates.delete(openStates.keys().next().value);}
      command=step.facet?.activity==='command'||step.facet?.type==='term';
      // Cached full content remains visible during revalidation. A changed
      // preview takes precedence so a growing output is never frozen in cache.
      paint(sameSource&&shown&&typeof step.facet?.output!=='string'?{...shown,exitCode:step.facet?.exitCode??shown.exitCode}:null);
      if(details.open)queueMicrotask(load);
    }});
    details.ontoggle=()=>{openStates.set(key,details.open);if(openStates.size>1000)openStates.delete(openStates.keys().next().value);if(details.open)warm();load();};
    if(details.open)queueMicrotask(load);return details;
  }
  function updateStep(element,step,options={}) {
    // Plain replies have no disclosure. Let the caller replace the shell when
    // an upstream record changes presentation kind under the same bubble id.
    if(step.kind==='text')return false;
    const view=stepViews.get(element);
    if(!view||view.composerId!==options.composerId||view.bubbleId!==step.bubbleId)return false;
    view.update(step,options);return true;
  }
  function installMonaco(monaco){
    if(!monaco?.languages)return;
    for(const id of ['fish','nushell','makefile'])if(!monaco.languages.getLanguages().some(row=>row.id===id)){
      const rules=id==='makefile'?[[/\$\([^)]+\)|\$[@%<^+?*]/,'variable'],[/^[\w./%+-]+(?=\s*:)/,'type.identifier'],[/^\s*(?:include|ifdef|ifndef|ifeq|ifneq|else|endif|define|endef|export)\b/,'keyword']]:[[/\$[\w.]+/,'variable'],[/\b(?:def|let|mut|const|function|end|if|else|for|in|return|set)\b/,'keyword']];
      monaco.languages.register({id});monaco.languages.setMonarchTokensProvider(id,{tokenizer:{root:[[/#.*$/,'comment'],[/"(?:[^"\\]|\\.)*"/,'string'],[/'[^']*'/,'string'],...rules,[/\b\d+(?:\.\d+)?\b/,'number']]}});
    }
  }
  root.lingerFormat={fileFormat,shellFormat,configure,highlight,codeBlock,markdown,body,content,renderStep,updateStep,installMonaco,prettyJson,copyText};
})(typeof window==='object'?window:globalThis);
