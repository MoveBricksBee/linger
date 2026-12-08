// Public API only: the old language chunks are superseded by Monaco's own ESM graph.
export * from 'monaco-editor';

// The three existing application bundles import Vite's preload helper as `Ti`.
// They currently pass empty dependency lists; keep CSS/error handling for future ones.
const preloads = new Map();
export async function Ti(load, dependencies = []) {
  try {
    await Promise.all(dependencies.map(dependency => {
      const url = new URL(dependency, document.baseURI).href;
      if (!preloads.has(url)) {
        const link = document.createElement('link');
        const css = new URL(url).pathname.endsWith('.css');
        link.rel = css ? 'stylesheet' : 'modulepreload';
        link.href = url;
        link.crossOrigin = '';
        const meta = document.querySelector('meta[property="csp-nonce"]');
        const nonce = meta?.nonce || meta?.getAttribute('nonce');
        if (nonce) link.nonce = nonce;
        const ready = css ? new Promise((resolve, reject) => {
          link.onload = resolve;
          link.onerror = () => { preloads.delete(url); link.remove(); reject(new Error(`Unable to preload CSS: ${url}`)); };
        }) : Promise.resolve();
        preloads.set(url, ready);
        document.head.append(link);
      }
      return preloads.get(url);
    }));
    return await load();
  } catch (error) {
    const event = new Event('vite:preloadError', { cancelable: true });
    event.payload = error;
    window.dispatchEvent(event);
    if (!event.defaultPrevented) throw error;
  }
}
