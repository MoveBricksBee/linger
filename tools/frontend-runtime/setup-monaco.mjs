const workerFiles = {
  editor: 'editor.worker-Dpt_xPrs.js',
  json: 'json.worker-c4h5s80L.js',
  css: 'css.worker-DyDu5ynT.js',
  html: 'html.worker-IWNXhnIC.js',
  typescript: 'ts.worker-BwM5Ha3L.js',
};
let configured;

export function ensureMonacoConfigured() {
  if (!configured) {
    globalThis.MonacoEnvironment = {
      ...globalThis.MonacoEnvironment,
      getWorker(_moduleId, label) {
        const kind = ['scss', 'less'].includes(label) ? 'css'
          : ['handlebars', 'razor'].includes(label) ? 'html'
          : label === 'javascript' ? 'typescript' : label;
        const file = workerFiles[kind] || workerFiles.editor;
        return new Worker(new URL(file, import.meta.url), { type: 'module', name: label });
      },
    };
    configured = (async () => {
      const link = document.createElement('link');
      link.rel = 'stylesheet';
      link.href = new URL('monaco-editor-D3yOdVLr.css', import.meta.url).href;
      const ready = new Promise((resolve, reject) => {
        link.onload = resolve;
        link.onerror = () => { link.remove(); reject(new Error('Unable to load Monaco stylesheet')); };
      });
      document.head.append(link);
      const [monaco] = await Promise.all([import('./editor.main-B7eWfbW1.js'), ready]);
      return monaco;
    })().catch(error => { configured = undefined; throw error; });
  }
  return configured;
}
