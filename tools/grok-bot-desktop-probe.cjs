#!/usr/bin/env node
/**
 * Grok Bot desktop probe — read-only status / process / asar / protocol / persistence facts.
 * Usage: node tools/grok-bot-desktop-probe.cjs
 * Optional: node tools/grok-bot-desktop-probe.cjs --open   (fires grokbot://app/v1/open)
 */
const fs = require("fs");
const path = require("path");
const os = require("os");
const { spawnSync } = require("child_process");

function exists(p) {
  try {
    return fs.existsSync(p);
  } catch {
    return false;
  }
}

function readJson(p) {
  try {
    return JSON.parse(fs.readFileSync(p, "utf8"));
  } catch (e) {
    return { error: String(e && e.message ? e.message : e) };
  }
}

function tasklist(filter) {
  const r = spawnSync(
    "tasklist",
    ["/FI", filter, "/NH", "/FO", "CSV"],
    { encoding: "utf8", windowsHide: true }
  );
  if (r.error) return { error: String(r.error) };
  const lines = String(r.stdout || "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l && !/^INFO:/i.test(l));
  return { ok: r.status === 0, lines };
}

function netstatListen() {
  const r = spawnSync("netstat", ["-ano"], { encoding: "utf8", windowsHide: true });
  if (r.error) return { error: String(r.error) };
  const interesting = [];
  for (const line of String(r.stdout || "").split(/\r?\n/)) {
    if (!/LISTENING/i.test(line)) continue;
    if (!/\s(1337|1338|1339|1340|6080|7801|8787|8790|8791|9222|9333)\s/.test(line)) continue;
    interesting.push(line.trim());
  }
  return interesting;
}

function listenPortsForPids(pids) {
  if (!pids.length) return [];
  const r = spawnSync("netstat", ["-ano"], { encoding: "utf8", windowsHide: true });
  if (r.error) return [{ error: String(r.error) }];
  const set = new Set(pids.map(String));
  const out = [];
  for (const line of String(r.stdout || "").split(/\r?\n/)) {
    if (!/LISTENING/i.test(line)) continue;
    const m = line.trim().match(/(\d+)\s*$/);
    if (m && set.has(m[1])) out.push(line.trim());
  }
  return out;
}

function processCmdlines() {
  const r = spawnSync(
    "powershell",
    [
      "-NoProfile",
      "-Command",
      "Get-CimInstance Win32_Process -Filter \"Name = 'Grok Bot.exe'\" | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress",
    ],
    { encoding: "utf8", windowsHide: true }
  );
  if (r.error) return { error: String(r.error) };
  try {
    const raw = JSON.parse(String(r.stdout || "").trim() || "null");
    const arr = Array.isArray(raw) ? raw : raw ? [raw] : [];
    return arr.map((p) => ({
      pid: p.ProcessId,
      hasRemoteDebugging: /remote-debugging-port/i.test(String(p.CommandLine || "")),
      cmdHead: String(p.CommandLine || "").slice(0, 160),
    }));
  } catch (e) {
    return { error: String(e), stdoutHead: String(r.stdout || "").slice(0, 300) };
  }
}

function asarHits(asarPath) {
  if (!exists(asarPath)) return { missing: true };
  const buf = fs.readFileSync(asarPath);
  const text = buf.toString("latin1");
  const pats = [
    "desktop-status",
    "sand-session-marker",
    "grokbot://",
    "setAsDefaultProtocolClient",
    "primaryExecDaemon",
    "hostGateway",
    "composer.create",
    "linger-bridge",
    "7801",
    "session/new",
    "createComposer",
    "sendPrompt",
    "sendGrokBotUserMessage",
    "createAgent",
    "sand:coordinator-port",
    "remote-debugging-port",
    "/v1/open",
    "/v1/agent",
    "/v1/sidebar",
    "mcp/oauth/callback",
  ];
  const counts = {};
  for (const p of pats) {
    let n = 0;
    let idx = 0;
    while ((idx = text.indexOf(p, idx)) >= 0) {
      n++;
      idx += p.length;
    }
    counts[p] = n;
  }
  return { size: buf.length, counts };
}

function protocolReg() {
  const r = spawnSync(
    "reg",
    ["query", "HKCU\\Software\\Classes\\grokbot", "/s"],
    { encoding: "utf8", windowsHide: true }
  );
  return {
    ok: r.status === 0,
    stdout: String(r.stdout || "").trim().slice(0, 1500),
    stderr: String(r.stderr || "").trim().slice(0, 400),
  };
}

function b32decode(s) {
  const alphabet = "abcdefghijklmnopqrstuvwxyz234567";
  let bits = 0;
  let value = 0;
  const out = [];
  for (const c of String(s).toLowerCase()) {
    const idx = alphabet.indexOf(c);
    if (idx < 0) continue;
    value = (value << 5) | idx;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      out.push((value >> bits) & 0xff);
    }
  }
  return Buffer.from(out).toString("utf8");
}

function persistenceSummary(userData) {
  const dir = path.join(userData, "sand-client-persistence");
  if (!exists(dir)) return { missing: true };
  const files = fs.readdirSync(dir).filter((f) => f.endsWith(".blob"));
  const rows = [];
  for (const f of files) {
    const full = path.join(dir, f);
    let st;
    try {
      st = fs.statSync(full);
    } catch {
      continue;
    }
    let key = "";
    try {
      key = b32decode(f.replace(/\.blob$/, ""));
    } catch {
      key = "(decode-failed)";
    }
    // redact account slot middle
    const redacted = key.replace(
      /account\.[^.]+\./,
      "account.<slot>."
    );
    rows.push({
      key: redacted.slice(0, 160),
      size: st.size,
      mtimeMs: st.mtimeMs,
    });
  }
  rows.sort((a, b) => b.mtimeMs - a.mtimeMs);
  const kinds = {
    transcriptReplicas: rows.filter((r) => /transcript\.replicas/.test(r.key)).length,
    roster: rows.filter((r) => /roster/.test(r.key)).length,
    sendJournal: rows.filter((r) => /send-journal/.test(r.key)).length,
    selection: rows.filter((r) => /selection\.last-agent/.test(r.key)).length,
  };
  return { blobCount: files.length, kinds, newest: rows.slice(0, 12) };
}

function openDeepLink() {
  const url = "grokbot://app/v1/open";
  const r = spawnSync("cmd", ["/c", "start", "", url], {
    encoding: "utf8",
    windowsHide: true,
  });
  return {
    url,
    status: r.status,
    error: r.error ? String(r.error) : null,
    stderr: String(r.stderr || "").slice(0, 200),
  };
}

const localApp = process.env.LOCALAPPDATA || "";
const appData = process.env.APPDATA || "";
const exe = path.join(localApp, "Programs", "Grok Bot", "Grok Bot.exe");
const userData = path.join(appData, "Grok Bot");
const statusPath = path.join(userData, "desktop-status.json");
const markerPath = path.join(userData, "sand-session-marker.json");
const asar = path.join(localApp, "Programs", "Grok Bot", "resources", "app.asar");

const status = exists(statusPath) ? readJson(statusPath) : null;
const marker = exists(markerPath) ? readJson(markerPath) : null;
const processes = tasklist("IMAGENAME eq Grok Bot.exe");
const pidAlive =
  status && status.pid ? tasklist(`PID eq ${status.pid}`) : { lines: [] };
const cmdlines = processCmdlines();
const grokPids = Array.isArray(cmdlines)
  ? cmdlines.map((c) => c.pid).filter(Boolean)
  : [];

const wantOpen = process.argv.includes("--open");
const openResult = wantOpen ? openDeepLink() : null;

const out = {
  probedAt: new Date().toISOString(),
  host: os.hostname(),
  paths: {
    exe,
    exeExists: exists(exe),
    userData,
    statusPath,
    statusExists: exists(statusPath),
    asar,
    asarExists: exists(asar),
  },
  desktopStatus: status,
  sandSessionMarker: marker,
  process: {
    tasklistGrokBot: processes,
    statusPidTasklist: pidAlive,
    cmdlines,
  },
  listenPortsInteresting: netstatListen(),
  listenPortsOwnedByGrokBot: listenPortsForPids(grokPids),
  protocol: protocolReg(),
  asarStringCounts: asarHits(asar),
  persistence: persistenceSummary(userData),
  deepLinks: {
    open: "grokbot://app/v1/open",
    agent: "grokbot://app/v1/agent?id=<agentId>",
    sidebar: "grokbot://app/v1/sidebar?agent=<agentId>&tab=overview",
    mcpOauth: "grokbot://mcp/oauth/callback",
    note: "No prompt/prefill/send deep-link route in asar route table.",
  },
  openAttempt: openResult,
  conclusions: {
    controlChannel: "none-discovered",
    internalSendPath:
      "MessagePort RPC sendPrompt → ConnectRPC sendGrokBotUserMessage (not a local HTTP API)",
    cdp:
      "Primary not started with --remote-debugging-port; second instance exits under single-instance lock and does not open CDP",
    persistence:
      "sand-client-persistence holds transcript replicas / roster; read-only observe possible; write is not a send path",
    note:
      "No local composer.create / linger-bridge / ACP session/new control surface. Deep links can open/focus/agent/sidebar only.",
  },
};

process.stdout.write(JSON.stringify(out, null, 2) + "\n");