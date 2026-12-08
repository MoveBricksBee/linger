// Read through the signed-in desktop HTTP client; never export its credentials.
(async () => {
  const scripts = Array.from(document.scripts, script => script.src);
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 8000);
  async function clientsInWindow() {
    const entry = scripts.find(src => /^app:\/\/-\/assets\/index-[\w-]+\.js$/.test(src));
    if (!entry) {
      const entries = scripts.filter(src => /^app:\/\/-\/assets\/\d+\.[a-f\d]+\.js$/.test(src));
      const modules = await Promise.all([...new Set(entries)].map(url => import(url)));
      const runtimes = [...new Set(modules.map(module => module.__webpack_require__).filter(runtime => runtime?.c))];
      if (runtimes.length !== 1) throw new Error("ChatGPT 主窗口入口不可用");
      // This is the named client the desktop's quota panel uses for /wham/usage.
      return Object.values(runtimes[0].c).map(module => module.exports?.CodexRequest);
    }
    const source = await (await fetch(entry, { signal: controller.signal })).text();
    // Newer desktop builds put app-initial behind an app-main bootstrap.
    // Follow only these local bootstrap assets, never unrelated lazy modules.
    const initial = /["'`](\.\/app-initial-[\w-]+\.js)["'`]/;
    let chunk = source.match(initial);
    let base = entry;
    if (!chunk) {
      const main = source.match(/["'`](\.\/app-main-[\w-]+\.js)["'`]/);
      if (main) {
        base = new URL(main[1], entry).href;
        const bootstrap = await (await fetch(base, { signal: controller.signal })).text();
        chunk = bootstrap.match(initial);
      }
    }
    if (!chunk) throw new Error("ChatGPT 额度适配器需要更新：未找到主模块");
    const module = await import(new URL(chunk[1], base).href);
    return Object.values(module);
  }
  try {
    const clients = [...new Set((await clientsInWindow()).filter(value => value &&
      typeof value === "object" && typeof value.safeGet === "function" &&
      typeof value.defaults?.getAdditionalHeaders === "function"))];
    if (clients.length !== 1) throw new Error("ChatGPT 额度适配器需要更新：账户接口不唯一");
    const usage = await clients[0].safeGet("/wham/usage", {
      signal: controller.signal,
      additionalHeaders: { "OAI-App-Brand": "codex", "x-openai-codex-pricing-chooser": "1" }
    });
    if (!usage?.account_id) throw new Error("ChatGPT 未登录或账户额度不可用");
    return {
      account_id: usage.account_id,
      user_id: usage.user_id,
      email: usage.email,
      plan_type: usage.plan_type,
      rate_limit: usage.rate_limit
    };
  } catch (error) {
    // Only expose a fixed error classification, never request headers or bodies.
    const status = error?.status ?? error?.responseStatus;
    if (status === 401 || status === 403) throw new Error("ChatGPT 登录已失效，请重新登录");
    if (error?.name === "AbortError") throw new Error("ChatGPT 额度读取超时");
    throw new Error(/^ChatGPT /.test(error?.message || "") ? error.message : "ChatGPT 额度读取失败");
  } finally {
    clearTimeout(timeout);
  }
})()
