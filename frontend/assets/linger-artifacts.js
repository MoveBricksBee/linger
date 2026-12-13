/* Shared output component for every client, on PC and phone. Bytes load on demand. */
(() => {
  'use strict';
  const PREFIX = '/__linger_artifacts/';
  const files = new Map();
  const imageFiles = new Map();
  let imageGeneration = 0;
  const suffix = name => String(name).split('.').pop().toLowerCase();
  const kind = name => {
    const ext = suffix(name);
    if (/^(png|jpe?g|gif|webp|svg|avif|bmp|ico)$/.test(ext)) return 'image';
    if (/^(mp3|wav|m4a|ogg|flac|aac)$/.test(ext)) return 'audio';
    if (/^(mp4|webm|mov|m4v|avi)$/.test(ext)) return 'video';
    if (ext === 'pdf') return 'pdf';
    if (/^(md|markdown|mdown|mkd|mdx)$/.test(ext)) return 'markdown';
    if (/^(csv|tsv)$/.test(ext)) return 'table';
    if (ext === 'json') return 'json';
    if (/^(html?|svg)$/.test(ext)) return 'html';
    if (/^(docx?|xlsx?|pptx?|odt|ods|odp|rtf|zip)$/.test(ext)) return ext;
    return 'text';
  };
  const labels = { image: '图片', audio: '音频', video: '视频', pdf: 'PDF', markdown: 'Markdown', table: '表格', json: 'JSON', html: '网页', doc:'文档',docx: '文档', xls:'表格',xlsx: '表格',ppt:'演示文稿',pptx: '演示文稿',odt:'文档',ods:'表格',odp:'演示文稿',rtf:'文档',zip: '压缩包', text: '文件' };
  const size = n => n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : (n / 1048576).toFixed(1) + ' MB';
  function node(tag, cls, text) {
    const el = document.createElement(tag); if (cls) el.className = cls;
    if (text !== undefined) el.textContent = text; return el;
  }
  function reference(href) {
    try {
      const url = new URL(href, location.href);
      if (url.origin !== location.origin || !url.pathname.startsWith(PREFIX)) return null;
      const [id, name] = url.pathname.slice(PREFIX.length).split('/');
      return /^[a-f0-9]{64}$/.test(id) ? { id, name: decodeURIComponent(name || 'output.bin') } : null;
    } catch { return null; }
  }
  const loadTimeoutMs = 30_000;
  async function load(ref) {
    if (files.has(ref.id)) return files.get(ref.id).promise;
    const controller = new AbortController();
    const promise = (async () => {
      const timer = setTimeout(() => controller.abort(new Error('产物加载超时，请重试。')), loadTimeoutMs);
      let value;
      try {
        const abort = new Promise((_, reject) => {
          controller.signal.addEventListener('abort', () => reject(controller.signal.reason), { once: true });
        });
        const read = Promise.resolve().then(() => window.lingerReadArtifact
          ? window.lingerReadArtifact(ref.id, { signal: controller.signal })
          : window.__TAURI_INTERNALS__.invoke('read_artifact', { id: ref.id }));
        value = await Promise.race([read, abort]);
      } finally { clearTimeout(timer); }
      const raw = atob(value.data), bytes = new Uint8Array(raw.length);
      for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
      const blob = new Blob([bytes], { type: value.mime });
      return { ...value, data: undefined, bytes, blob, url: URL.createObjectURL(blob) };
    })();
    files.set(ref.id, { promise, controller });
    try { return await promise; } catch (error) {
      if (files.get(ref.id)?.promise === promise) files.delete(ref.id);
      throw error;
    }
  }
  async function loadImage(ref) {
    if (imageFiles.has(ref.id)) return imageFiles.get(ref.id);
    const promise = (async () => {
      const file = await load(ref);
      const image = new Image(); image.decoding = 'async';
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => finish(new Error('图片解码超时')), 10000);
        const finish = error => {
          clearTimeout(timer); image.onload = image.onerror = null;
          error ? reject(error) : resolve();
        };
        image.onload = () => image.naturalWidth ? finish() : finish(new Error('图片内容不可用'));
        image.onerror = () => finish(new Error('图片内容不可用'));
        image.src = file.url;
      });
      return file;
    })();
    imageFiles.set(ref.id, promise);
    try { return await promise; }
    catch (error) {
      if (imageFiles.get(ref.id) === promise) {
        imageFiles.delete(ref.id);
        const failed = files.get(ref.id); files.delete(ref.id);
        failed?.promise.then(file => URL.revokeObjectURL(file.url)).catch(() => {});
      }
      throw error;
    }
  }
  // A single observer preloads nearby cards, including inside the scrolling turn.
  // Observe the sized placeholder, rather than an empty/lazy <img>.
  const pendingImages = new Map();
  const imageObserver = typeof IntersectionObserver === 'function' ? new IntersectionObserver(entries => {
    for (const entry of entries) if (entry.isIntersecting) {
      const start = pendingImages.get(entry.target);
      pendingImages.delete(entry.target); imageObserver.unobserve(entry.target); start?.();
    }
  }, { rootMargin: '240px 0px' }) : null;
  function imageCard(ref, className, { eager = false, onReady, onState } = {}) {
    const card = node('span', 'linger-artifact-image');
    const image = node('img', className), placeholder = node('span', 'linger-artifact-image-placeholder');
    const icon = node('span', 'linger-artifact-image-icon'), status = node('span', 'linger-artifact-image-status', '正在加载图片…');
    const name = node('span', 'linger-artifact-image-filename', ref.name);
    icon.setAttribute('aria-hidden', 'true'); status.setAttribute('role', 'status');
    image.alt = ref.name; image.decoding = 'async'; image.draggable = false;
    placeholder.append(icon, status, name); card.append(image, placeholder);
    const state = value => {
      card.dataset.state = value; card.setAttribute('aria-busy', String(value === 'loading')); onState?.(value);
    };
    state('loading');
    const generation = imageGeneration;
    const current = () => card.isConnected && generation === imageGeneration && card.closest('dialog')?.open !== false;
    let loading = false;
    const start = async () => {
      if (loading || !current()) return;
      loading = true;
      pendingImages.delete(card); imageObserver?.unobserve(card);
      state('loading');
      placeholder.hidden = false; status.textContent = '正在加载图片…';
      try {
        const file = await loadImage(ref);
        if (!current()) return;
        // The shared eager loader has already checked the bytes. Wait for this
        // element's decode too, so no broken icon or alt text is ever revealed.
        image.src = file.url;
        if (image.decode) await image.decode();
        if (!current()) return;
        state('ready'); placeholder.hidden = true;
        onReady?.(file);
      } catch {
        if (!current()) return;
        image.removeAttribute('src'); state('error');
        status.textContent = '图片加载失败，点按重试';
      } finally { loading = false; }
    };
    card.retry = start;
    if (eager || !imageObserver) queueMicrotask(start);
    else { pendingImages.set(card, start); imageObserver.observe(card); }
    return card;
  }
  function download(file) {
    const a = node('a'); a.href = file.url; a.download = file.name; document.body.append(a); a.click(); a.remove();
  }
  // Read only ZIP's central directory and selected parts. No extraction paths,
  // scripts, macros, or external document relationships are executed.
  async function unzip(bytes) {
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    let end = bytes.length - 22;
    for (; end >= Math.max(0, bytes.length - 65557); end--) if (dv.getUint32(end, true) === 0x06054b50) break;
    if (end < 0 || dv.getUint32(end, true) !== 0x06054b50) throw new Error('无法读取压缩文件目录');
    const count = dv.getUint16(end + 10, true); if (count > 6000) throw new Error('文件条目过多，请下载查看');
    let pos = dv.getUint32(end + 16, true); const parts = new Map();
    for (let i = 0; i < count; i++) {
      if (pos + 46 > bytes.length || dv.getUint32(pos, true) !== 0x02014b50) throw new Error('压缩文件目录不完整');
      const method = dv.getUint16(pos + 10, true), length = dv.getUint32(pos + 20, true), expanded = dv.getUint32(pos + 24, true);
      const n = dv.getUint16(pos + 28, true), extra = dv.getUint16(pos + 30, true), comment = dv.getUint16(pos + 32, true);
      const offset = dv.getUint32(pos + 42, true), name = new TextDecoder().decode(bytes.slice(pos + 46, pos + 46 + n));
      parts.set(name, { size: expanded, read: async () => {
        if (expanded > 16 * 1048576 || length > 16 * 1048576) throw new Error('预览内容过大，请下载原文件');
        if (offset + 30 > bytes.length || dv.getUint32(offset, true) !== 0x04034b50) throw new Error('文件条目损坏');
        const start = offset + 30 + dv.getUint16(offset + 26, true) + dv.getUint16(offset + 28, true);
        if (start + length > bytes.length) throw new Error('文件条目不完整');
        const compressed = bytes.slice(start, start + length);
        if (method === 0) return compressed;
        if (method !== 8) throw new Error('压缩方式暂不支持，请下载查看');
        const reader = new Blob([compressed]).stream().pipeThrough(new DecompressionStream('deflate-raw')).getReader();
        const chunks = []; let total = 0;
        while (true) { const { done, value } = await reader.read(); if (done) break; total += value.length;
          if (total > 16 * 1048576) { await reader.cancel(); throw new Error('预览解压内容过大'); } chunks.push(value); }
        return new Uint8Array(await new Blob(chunks).arrayBuffer());
      } });
      pos += 46 + n + extra + comment;
    }
    return parts;
  }
  async function xml(parts, path) {
    const part = parts.get(path); if (!part) return null;
    return new DOMParser().parseFromString(new TextDecoder().decode(await part.read()), 'application/xml');
  }
  const tags = (el, tag) => [...el.getElementsByTagNameNS('*', tag)];
  const runs = el => tags(el, 't').map(t => t.textContent).join('');
  let markdownEngine;
  async function renderMarkdown(source) {
    if (!markdownEngine) {
      // Reuse the bundled parser on PC and the already loaded parser on phone.
      // Raw HTML stays text; the parser also rejects script/file URL protocols.
      const Parser = window.markdownit || (await import('./vendor-D1eonqu4.js')).t;
      markdownEngine = new Parser({ html: false, linkify: true, breaks: false });
      const link = markdownEngine.renderer.rules.link_open;
      markdownEngine.renderer.rules.link_open = (tokens, i, opts, env, self) => {
        tokens[i].attrSet('target', '_blank'); tokens[i].attrSet('rel', 'noopener noreferrer');
        return link ? link(tokens, i, opts, env, self) : self.renderToken(tokens, i, opts);
      };
    }
    return markdownEngine.render(source);
  }
  function separatedRows(source, separator) {
    const rows = []; let row = [], field = '', quoted = false;
    source = source.replace(/^\uFEFF/, '');
    for (let i = 0; i < source.length; i++) {
      const c = source[i];
      if (c === '"') {
        if (quoted && source[i + 1] === '"') { field += '"'; i++; }
        else if (quoted || !field) quoted = !quoted;
        else field += c;
      } else if (!quoted && c === separator) { row.push(field); field = ''; }
      else if (!quoted && (c === '\r' || c === '\n')) {
        if (c === '\r' && source[i + 1] === '\n') i++;
        row.push(field); rows.push(row); row = []; field = '';
        if (rows.length === 1001) return { rows: rows.slice(0, 1000), truncated: true };
      } else field += c;
    }
    if (quoted) throw Error('表格引号没有闭合');
    if (field || row.length) { row.push(field); rows.push(row); }
    return { rows: rows.slice(0, 1000), truncated: rows.length > 1000 };
  }
  function formattedJson(source) {
    JSON.parse(source); // Validate; format the original tokens to preserve large integers.
    const tokens = source.match(/"(?:\\.|[^"\\])*"|[{}\[\],:]|[^\s{}\[\],:]+/g) || [];
    let result = '', depth = 0;
    const newline = () => { result += '\n' + '  '.repeat(depth); };
    for (let i = 0; i < tokens.length; i++) {
      const token = tokens[i];
      if (token === '{' || token === '[') {
        result += token; depth++;
        if (depth > 64) throw Error('嵌套层级过深');
        if (!['}', ']'].includes(tokens[i + 1])) newline();
      } else if (token === '}' || token === ']') {
        depth--; if (!['{', '['].includes(tokens[i - 1])) newline(); result += token;
      } else if (token === ',') { result += ','; newline(); }
      else if (token === ':') result += ': ';
      else result += token;
      if (result.length > 2 * 1024 * 1024) throw Error('格式化内容过大');
    }
    return result;
  }
  async function textPreview(file, container, type) {
    const cap = (type === 'html' ? 8 : 1) * 1024 * 1024, clipped = file.bytes.length > cap;
    const source = new TextDecoder().decode(file.bytes.slice(0, cap));
    const rendered = node('div', 'linger-artifact-rendered');
    container.append(rendered);
    if (clipped) container.append(node('p', 'linger-artifact-note', '预览显示前 ' + (cap / 1048576) + ' MB，完整内容请下载原文件。'));
    try {
      if (type === 'markdown') {
        rendered.classList.add('linger-artifact-markdown');
        // YAML front matter is document metadata, not a Setext heading.
        const frontmatter = source.match(/^(?:\uFEFF)?---[ \t]*\r?\n([\s\S]*?)\r?\n(?:---|\.\.\.)[ \t]*(?:\r?\n|$)/);
        if (frontmatter) {
          const metadata = node('details', 'linger-artifact-metadata');
          metadata.append(node('summary', '', '文档信息'), node('pre', '', frontmatter[1]));
          rendered.append(metadata);
        }
        const article = node('div', 'linger-artifact-article');
        article.innerHTML = await renderMarkdown(frontmatter ? source.slice(frontmatter[0].length) : source);
        rendered.append(article);
      } else if (type === 'table') {
        const { rows, truncated } = separatedRows(source, suffix(file.name) === 'tsv' ? '\t' : ',');
        const box = node('div', 'linger-artifact-table'), table = node('table');
        for (const [i, row] of rows.entries()) {
          const tr = node('tr');
          for (const value of row.slice(0, 100)) { const cell = node(i === 0 ? 'th' : 'td', '', value); if (i === 0) cell.scope = 'col'; tr.append(cell); }
          table.append(tr);
        }
        box.append(table); rendered.append(box);
        if (truncated || rows.some(row => row.length > 100)) rendered.append(node('p', 'linger-artifact-note', '预览最多显示 1000 行、100 列，完整内容请下载。'));
      } else if (type === 'json') {
        rendered.append(node('pre', 'linger-artifact-json', formattedJson(source)));
      } else if (type === 'html') {
        const frame = node('iframe'); frame.title = file.name;
        frame.setAttribute('sandbox', 'allow-scripts'); frame.referrerPolicy = 'no-referrer';
        frame.srcdoc = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\' \'unsafe-eval\' blob:; style-src \'unsafe-inline\'; img-src data: blob:; media-src data: blob:; font-src data:">' + source;
        rendered.classList.add('linger-artifact-web'); rendered.append(frame);
      }
    } catch (error) {
      rendered.append(node('p', 'linger-artifact-error', '预览失败：' + error.message + '。请下载原文件查看。'));
    }
  }
  async function office(file, container, type) {
    const parts = await unzip(file.bytes);
    container.append(node('p', 'linger-artifact-note', type === 'zip' ? '文件目录预览' : '内容预览 · 原始排版、图表和动画请下载查看'));
    if (type === 'docx') {
      const doc = await xml(parts, 'word/document.xml'); if (!doc) throw new Error('未找到文档内容');
      for (const p of tags(doc, 'p').slice(0, 3000)) container.append(node('p', '', runs(p)));
    } else if (type === 'xlsx') {
      const shared = await xml(parts, 'xl/sharedStrings.xml'); const strings = shared ? tags(shared, 'si').map(runs) : [];
      const book = await xml(parts, 'xl/workbook.xml'), rels = await xml(parts, 'xl/_rels/workbook.xml.rels');
      const targets = new Map(rels ? tags(rels, 'Relationship').map(r => [r.getAttribute('Id'), r.getAttribute('Target')]) : []);
      const sheets = book ? tags(book, 'sheet') : [];
      const tabs = node('div', 'linger-artifact-tabs'), tableBox = node('div', 'linger-artifact-table'); container.append(tabs, tableBox);
      for (const [i, sheet] of sheets.entries()) {
        const button = node('button', '', sheet.getAttribute('name') || 'Sheet ' + (i + 1)); button.type = 'button';
        button.onclick = async () => {
          tableBox.textContent = '加载工作表…';
          try {
            const target = targets.get(sheet.getAttribute('r:id')) || 'worksheets/sheet' + (i + 1) + '.xml';
            const doc = await xml(parts, target.startsWith('/') ? target.slice(1) : 'xl/' + target.replace(/^\.\//, ''));
            if (!doc) throw new Error('未找到工作表');
            const table = node('table'); const rows = tags(doc, 'row');
            for (const row of rows.slice(0, 1000)) {
              const tr = node('tr'); let col = 0;
              for (const cell of tags(row, 'c')) {
                const address = (cell.getAttribute('r') || '').match(/^[A-Z]+/)?.[0] || '';
                let index = 0; for (const c of address) index = index * 26 + c.charCodeAt(0) - 64;
                index = Math.min(index || col + 1, 100);
                while (col < index - 1) { tr.append(node('td')); col++; }
                if (col >= 100) break;
                let value = tags(cell, 'v')[0]?.textContent || '';
                if (cell.getAttribute('t') === 's') value = strings[Number(value)] || '';
                else if (cell.getAttribute('t') === 'inlineStr') value = runs(cell);
                tr.append(node('td', '', value)); col++;
              }
              table.append(tr);
            }
            tableBox.replaceChildren(table);
            if (rows.length > 1000) tableBox.append(node('p', 'linger-artifact-note', '显示前 1000 行，完整内容请下载'));
            for (const b of tabs.children) b.setAttribute('aria-pressed', String(b === button));
          } catch (error) { tableBox.textContent = error.message; }
        };
        tabs.append(button);
      }
      if (tabs.firstChild) await tabs.firstChild.onclick();
    } else if (type === 'pptx') {
      const names = [...parts.keys()].filter(n => /^ppt\/slides\/slide\d+\.xml$/.test(n)).sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
      for (const [i, name] of names.entries()) {
        const slide = node('section', 'linger-artifact-slide'); slide.append(node('h3', '', '第 ' + (i + 1) + ' 页'));
        const doc = await xml(parts, name);
        for (const p of tags(doc, 'p')) slide.append(node('p', '', runs(p)));
        container.append(slide);
      }
    } else {
      const list = node('ul'); for (const [name, part] of parts) list.append(node('li', '', name + ' · ' + size(part.size))); container.append(list);
    }
  }
  async function preview(ref, trigger) {
    const nativeWord = !window.lingerReadArtifact && window.__TAURI_INTERNALS__?.invoke;
    const dialog = node('dialog', 'linger-artifact-dialog'); dialog.setAttribute('aria-label', '产物预览');
    // Focus the reading surface on entry; action outlines appear on keyboard navigation.
    dialog.tabIndex = -1; dialog.setAttribute('autofocus', '');
    const head = node('div', 'linger-artifact-head'), info = node('div', 'linger-artifact-info'), title = node('strong', '', ref.name), meta = node('span', 'linger-artifact-file-meta', labels[kind(ref.name)] || '文件');
    const save = node('button', nativeWord ? '' : 'linger-artifact-download', nativeWord ? '打开文件所在位置' : '下载原文件'), close = node('button', 'linger-artifact-close', '关闭');
    for (const button of [save, close]) {
      button.setAttribute('aria-label', button.textContent); button.title = button.textContent;
      const label = node('span', 'linger-artifact-button-label', button.textContent); button.replaceChildren(label);
    }
    save.type = close.type = 'button'; save.disabled = true;
    info.append(title, meta); head.append(info, save, close); const body = node('div', 'linger-artifact-content', '正在加载产物…');
    dialog.append(head, body); document.body.append(dialog); dialog.showModal(); dialog.focus({ preventScroll: true });
    close.onclick = () => dialog.close(); dialog.onclick = e => { if (e.target === dialog) dialog.close(); };
    dialog.onclose = () => { dialog.remove(); trigger?.focus(); };
    let openWord;
    if (nativeWord) {
      const open = node('button', '', '用默认程序打开'); open.type = 'button'; head.insertBefore(open, save);
      openWord = async () => {
        open.disabled = true;
        try {
          await window.__TAURI_INTERNALS__.invoke('open_artifact', { id: ref.id });
          body.append(node('p', 'linger-artifact-note', '已请求使用本机默认程序打开文件。'));
        } catch (error) { body.append(node('p', 'linger-artifact-error', String(error.message || error))); }
        finally { open.disabled = false; }
      };
      open.onclick = openWord;
    }
    const showFile = file => {
      save.disabled = false;
      save.onclick = async () => {
        if (!nativeWord) { download(file); return; }
        save.disabled = true;
        try { await window.__TAURI_INTERNALS__.invoke('reveal_artifact', { id: ref.id }); }
        catch (error) { body.append(node('p', 'linger-artifact-error', String(error.message || error))); }
        finally { save.disabled = false; }
      };
      title.textContent = file.name; title.title = file.name;
      meta.textContent = (labels[kind(file.name)] || '文件') + ' · ' + size(file.size);
    };
    if (kind(ref.name) === 'image') {
      const card = imageCard(ref, 'linger-artifact-full-image', { eager: true, onReady: showFile });
      const retry = node('button', 'linger-artifact-image-retry', '重新加载图片'); retry.type = 'button';
      retry.onclick = () => card.retry(); card.querySelector('.linger-artifact-image-placeholder').append(retry);
      const image = card.querySelector('img'); image.title = '点击图片关闭预览'; image.onclick = () => dialog.close();
      body.replaceChildren(card);
      return;
    }
    try {
      const file = await load(ref); if (!dialog.open) return;
      showFile(file);
      body.replaceChildren(); const type = kind(file.name);
      if (type === 'image') {
        const img = node('img', 'linger-artifact-full-image'); img.src = file.url; img.alt = file.name;
        img.title = '点击图片关闭预览'; img.onclick = () => dialog.close(); body.append(img);
      } else if (type === 'audio' || type === 'video') {
        const media = node(type); media.controls = true; media.src = file.url; body.append(media);
        media.onerror=()=>{if(!body.querySelector('.linger-artifact-media-error'))body.append(node('p','linger-artifact-media-error',nativeWord?'此媒体编码无法在内置播放器中播放，可用默认程序打开。':'此媒体编码无法在浏览器中播放，可下载后打开。'));};
      } else if (type === 'pdf') {
        const frame = node('iframe'); frame.title = file.name; frame.src = file.url; body.append(frame);
        body.append(node('p', 'linger-artifact-note', nativeWord ? '显示效果不满足时，可点击「用默认程序打开」。' : '浏览器未显示 PDF 时，可下载原文件查看。'));
      } else if (['markdown', 'table', 'json', 'html'].includes(type)) {
        await textPreview(file, body, type);
      } else if (/^(doc|xls|ppt|odt|ods|odp|rtf)$/.test(type)) {
        body.append(node('p', 'linger-artifact-note', nativeWord ? '此文档格式可通过上方按钮使用默认程序打开。' : '此文档格式请下载后使用相应应用打开。'));
        if (type === 'doc' && openWord) await openWord();
      } else if (/^(docx|xlsx|pptx|zip)$/.test(type)) {
        try { await office(file, body, type); }
        catch (error) {
          if (type !== 'docx') throw error;
          body.replaceChildren(node('p', 'linger-artifact-error', '无法预览 Word 文档，请使用默认程序打开或下载原文件。'));
          if (openWord) await openWord();
        }
      } else {
        const bytes = file.bytes.slice(0, 256 * 1024);
        const binary = bytes.slice(0, 1024).some(b => b === 0);
        const text = binary ? [...bytes.slice(0, 4096)].map(b => b.toString(16).padStart(2, '0')).join(' ') : new TextDecoder().decode(bytes);
        body.append(node('p', 'linger-artifact-note', binary ? '二进制内容预览 · 完整文件可下载' : '文本内容预览'));
        if (!binary && window.lingerFormat) body.append(window.lingerFormat.codeBlock(text, window.lingerFormat.fileFormat(file.name).language, file.name));
        else body.append(node('pre', '', text));
        if (file.bytes.length > bytes.length) body.append(node('p', 'linger-artifact-note', '预览已截断，完整内容请下载'));
      }
    } catch (error) {
      if (!dialog.open) return;
      const alert = node('p', 'linger-artifact-error', '无法预览：' + error.message);
      alert.setAttribute('role', 'status');
      const retry = node('button', 'linger-artifact-retry', '重试'); retry.type = 'button';
      retry.onclick = () => { dialog.onclose = () => dialog.remove(); dialog.close(); void preview(ref, trigger); };
      body.replaceChildren(alert, retry);
    }
  }
  let dismissPathHint;
  window.addEventListener('scroll', event => {
    if (!event.target.closest?.('.linger-artifact-path-popup')) dismissPathHint?.();
  }, { capture: true, passive: true });
  window.addEventListener('resize', () => dismissPathHint?.());
  function pathHint(anchor, ref) {
    if (window.lingerReadArtifact || !window.__TAURI_INTERNALS__?.invoke) return;
    let popup, pending, timer, restoringFocus = false;
    const hide = () => { timer = setTimeout(() => { popup?.remove(); popup = null; }, 180); };
    const show = async () => {
      clearTimeout(timer);
      if (popup) return;
      dismissPathHint?.();
      dismissPathHint = () => { popup?.remove(); popup = null; };
      popup = node('div', 'linger-artifact-path-popup');
      popup.setAttribute('role', 'group'); popup.setAttribute('aria-label', '产物文件路径');
      const current = popup, path = node('span', 'linger-artifact-path', '正在读取路径…');
      const copy = node('button', 'linger-artifact-path-copy'); copy.type = 'button'; copy.disabled = true;
      copy.title = '复制路径'; copy.setAttribute('aria-label', '复制路径');
      const status = node('span', 'linger-artifact-path-status'); status.setAttribute('role', 'status');
      const content = node('div', 'linger-artifact-path-content'); content.append(path, status);
      popup.append(content, copy); document.body.append(popup);
      const position = () => {
        const rect = anchor.getBoundingClientRect();
        const container = (anchor.closest('.linger-ui-bubble-body, .linger-ui-bubble-wrap, .message-content, .message-bubble') || anchor.parentElement).getBoundingClientRect();
        const left = Math.max(8, container.left), right = Math.min(innerWidth - 8, container.right);
        current.style.maxWidth = Math.max(0, Math.min(400, right - left)) + 'px';
        current.style.left = Math.max(left, Math.min(rect.left, right - current.offsetWidth)) + 'px';
        const below = rect.bottom + 6;
        current.style.top = Math.max(8, Math.min(below + current.offsetHeight <= innerHeight - 8 ? below : rect.top - current.offsetHeight - 6, innerHeight - current.offsetHeight - 8)) + 'px';
      };
      position();
      popup.onmouseenter = () => clearTimeout(timer); popup.onmouseleave = hide;
      popup.addEventListener('focusin', () => clearTimeout(timer)); popup.addEventListener('focusout', hide);
      popup.onkeydown = e => {
        if (e.key === 'Escape') {
          e.preventDefault(); e.stopPropagation(); clearTimeout(timer);
          popup?.remove(); popup = null; restoringFocus = true;
          anchor.focus({ preventScroll: true }); restoringFocus = false;
        }
      };
      try {
        pending ||= window.__TAURI_INTERNALS__.invoke('artifact_file_path', { id: ref.id }).catch(error => { pending = null; throw error; });
        const value = await pending;
        if (popup !== current) return;
        path.textContent = value; copy.disabled = false;
        position();
        copy.onclick = async () => {
          try {
            await navigator.clipboard.writeText(value);
            window.lingerInteractions?.feedback(copy, 'success', { message: '路径已复制' });
            status.textContent = ''; delete status.dataset.error;
          } catch {
            copy.dataset.state = 'error'; copy.title = '复制失败，点击重试'; copy.setAttribute('aria-label', copy.title);
            status.textContent = '复制失败，请重试或选中路径复制'; status.dataset.error = 'true';
          }
          if (popup === current) position();
        };
      } catch { if (popup === current) { path.textContent = '文件路径暂不可用'; position(); } }
    };
    anchor.addEventListener('mouseenter', show); anchor.addEventListener('mouseleave', hide);
    anchor.addEventListener('focus', () => { if (!restoringFocus) show(); }); anchor.addEventListener('blur', hide);
    anchor.addEventListener('click', () => { popup?.remove(); popup = null; });
  }
  function fileIcon(type) {
    const outline = 'M14 3H5v18h14V8z M14 3v5h5';
    const icons = {
      zip: ['M4 3h16v18H4z M10 3v3h4v3h-4v3h4v3h-4v3h4'],
      table: ['M3 4h18v16H3z M3 9h18 M9 9v11 M15 9v11 M3 14h18'],
      presentation: ['M3 4h18v13H3z M12 17v4 M8 21h8 M7 12l3-3 3 2 4-4'],
      audio: ['M9 18V5l11-2v13 M9 8l11-2', 'M9 18a3 2 0 1 1-3-2 3 2 0 0 1 3 2 M20 16a3 2 0 1 1-3-2 3 2 0 0 1 3 2'],
      video: ['M3 5h18v14H3z M10 9l5 3-5 3z'],
      code: [outline, 'm9 12-2 2 2 2 m5-4 2 2-2 2'],
      json: [outline, 'M10 11H9v2l-1 1 1 1v2h1 M14 11h1v2l1 1-1 1v2h-1'],
      pdf: [outline, 'M9 18v-7h2a2 2 0 0 1 0 4H9'],
      text: [outline, 'M8 12h8 M8 15h8 M8 18h5'],
    };
    const group = /^(xls|xlsx|ods|table)$/.test(type) ? 'table'
      : /^(ppt|pptx|odp)$/.test(type) ? 'presentation' : type === 'html' ? 'code' : type;
    const icon = node('span', 'linger-artifact-kind'); icon.title = labels[type] || '文件'; icon.setAttribute('aria-hidden', 'true');
    const svg = window.document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    for (const [key, value] of Object.entries({ viewBox: '0 0 24 24', width: '16', height: '16', fill: 'none', stroke: 'currentColor', 'stroke-width': '1.7', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', focusable: 'false' })) svg.setAttribute(key, value);
    for (const data of icons[group] || icons.text) {
      const path = window.document.createElementNS('http://www.w3.org/2000/svg', 'path'); path.setAttribute('d', data); svg.append(path);
    }
    icon.append(svg); return icon;
  }
  function enhance(anchor, ref) {
    if (anchor.dataset.lingerArtifact) return;
    anchor.dataset.lingerArtifact = '1'; anchor.classList.add('linger-artifact-link');
    const type = kind(ref.name);
    anchor.replaceChildren();
    if (type !== 'image') anchor.append(fileIcon(type), node('span', 'linger-artifact-name', ref.name));
    anchor.setAttribute('aria-label', '查看产物：' + ref.name);
    let card;
    anchor.onclick = event => {
      event.preventDefault(); event.stopPropagation();
      if (card?.dataset.state === 'error') card.retry();
      else preview(ref, anchor);
    };
    pathHint(anchor, ref);
    if (type === 'image') {
      anchor.classList.add('linger-artifact-image-link');
      card = imageCard(ref, 'linger-artifact-thumb', {
        onState: state => anchor.setAttribute('aria-label', (state === 'error' ? '重新加载图片：' : '查看产物：') + ref.name),
      }); anchor.append(card);
    }
  }
  function scan(root) {
    if (!root || (root.nodeType !== 1 && root.nodeType !== 9)) return;
    const anchors = [...root.querySelectorAll('a[href*="' + PREFIX + '"]')];
    if (root.matches?.('a[href*="' + PREFIX + '"]')) anchors.unshift(root);
    for (const anchor of anchors) { const ref = reference(anchor.getAttribute('href')); if (ref) enhance(anchor, ref); }
  }
  const observer = new MutationObserver(records => { for (const r of records) {
    if (r.type === 'attributes') { delete r.target.dataset.lingerArtifact; scan(r.target); }
    else {
      for (const n of r.addedNodes) scan(n);
      if (r.removedNodes.length) for (const card of pendingImages.keys()) if (!card.isConnected) {
        imageObserver?.unobserve(card); pendingImages.delete(card);
      }
    }
  } });
  observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ['href'] }); scan(document);
  function resetFiles() {
    imageGeneration++;
    for (const { promise, controller } of files.values()) {
      controller.abort(new Error('产物预览已关闭'));
      promise.then(f => URL.revokeObjectURL(f.url)).catch(() => {});
    }
    files.clear(); imageFiles.clear(); pendingImages.clear(); imageObserver?.disconnect();
  }
  window.addEventListener('pagehide', event => { if (!event.persisted) resetFiles(); });
  // Client adapters can mount the same component explicitly; the observer also
  // handles streamed messages and lazy history without per-client UI branches.
  async function openLocal(path) {
    const ref = await window.__TAURI_INTERNALS__.invoke('preview_local_file', { path });
    if (!ref || !/^[a-f0-9]{64}$/.test(ref.id || '')) throw Error('文件预览信息无效');
    return preview(ref);
  }
  window.lingerArtifacts = { kind, reference, preview, openLocal, renderMarkdown,
    resetAccount(){resetFiles();document.querySelectorAll('.linger-artifact-dialog').forEach(dialog=>{dialog.close();dialog.remove();});}, thumbnail: async ref => (await loadImage(ref)).url, unzip, enhance: scan };
})();
