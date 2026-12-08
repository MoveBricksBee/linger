#!/usr/bin/env node
/**
 * 步 0：对本机 `grok agent stdio` 做 ACP 握手探针。
 *
 * 不改 Linger。失败则 Grok 驱动不能开工。
 *
 * 跑法：`node tools/grok-acp-probe.cjs`
 */
"use strict";

const { spawn } = require("child_process");
const path = require("path");
const readline = require("readline");

const CWD = path.resolve(__dirname, "..");
const GROK = process.env.GROK_BIN || "grok";
const OVERALL_MS = Number(process.env.GROK_ACP_PROBE_MS || 180000);

function fail(msg, extra) {
  console.error("FAILED", msg);
  if (extra) console.error(extra);
  process.exitCode = 1;
}

function pass(msg) {
  console.log("PASS", msg);
}

function rpc(id, method, params) {
  return JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n";
}

function parseLine(line) {
  const t = line.trim();
  if (!t || t[0] !== "{") return null;
  try {
    return JSON.parse(t);
  } catch (_) {
    return null;
  }
}

async function main() {
  const started = Date.now();
  const child = spawn(GROK, ["agent", "--always-approve", "--no-leader", "stdio"], {
    windowsHide: true,
    cwd: CWD,
    stdio: ["pipe", "pipe", "pipe"],
    env: { ...process.env, NO_COLOR: "1" },
  });

  const pending = new Map();
  const updates = [];
  let nextId = 1;
  let stderrTail = "";

  const rl = readline.createInterface({ input: child.stdout });
  rl.on("line", (line) => {
    const msg = parseLine(line);
    if (!msg) {
      console.error("[stdout-nonjson]", line.slice(0, 200));
      return;
    }
    if (msg.method === "session/update") {
      updates.push(msg);
      const kind =
        (msg.params && (msg.params.sessionUpdate || (msg.params.update && msg.params.update.sessionUpdate))) ||
        "?";
      console.log("[update]", kind);
      return;
    }
    if (msg.method && pending.size >= 0 && msg.id == null) {
      console.log("[notify]", msg.method);
      return;
    }
    if (msg.id != null && pending.has(msg.id)) {
      const { resolve } = pending.get(msg.id);
      pending.delete(msg.id);
      resolve(msg);
      return;
    }
    if (msg.method && msg.id != null) {
      const method = msg.method;
      let result = {};
      if (method === "fs/read_text_file" || method === "fs/readTextFile") {
        result = { content: "" };
      } else if (method === "session/request_permission") {
        result = { outcome: { outcome: "selected", optionId: "allow-once" } };
      }
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result }) + "\n");
      console.log("[client-req]", method);
      return;
    }
    console.log("[other]", JSON.stringify(msg).slice(0, 300));
  });

  child.stderr.on("data", (buf) => {
    const s = buf.toString("utf8");
    stderrTail = (stderrTail + s).slice(-4000);
    process.stderr.write(s);
  });

  const request = (method, params, timeoutMs) => {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`timeout ${timeoutMs}ms waiting for ${method}`));
      }, timeoutMs);
      pending.set(id, {
        resolve: (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
      });
      child.stdin.write(rpc(id, method, params));
    });
  };

  const killer = setTimeout(() => {
    fail(`overall timeout ${OVERALL_MS}ms`);
    child.kill("SIGTERM");
  }, OVERALL_MS);

  const shutdown = () => {
    clearTimeout(killer);
    try {
      child.stdin.end();
    } catch (_) {}
    setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch (_) {}
    }, 2000);
  };

  try {
    const init = await request(
      "initialize",
      {
        protocolVersion: 1,
        clientInfo: { name: "linger-acp-probe", version: "0.3.1" },
        clientCapabilities: {
          fs: { readTextFile: true, writeTextFile: true },
          terminal: true,
        },
      },
      45000
    );
    if (init.error) {
      fail("initialize error", JSON.stringify(init.error));
      return;
    }
    pass(`initialize ${JSON.stringify(init.result && Object.keys(init.result)).slice(0, 200)}`);

    const created = await request(
      "session/new",
      { cwd: CWD, mcpServers: [], _meta: { yoloMode: true } },
      30000
    );
    if (created.error) {
      fail("session/new error", JSON.stringify(created.error));
      return;
    }
    const sessionId = created.result && created.result.sessionId;
    if (!sessionId) {
      fail("session/new missing sessionId", JSON.stringify(created));
      return;
    }
    pass(`session/new ${sessionId}`);

    const beforePong = updates.length;
    const pong = await request(
      "session/prompt",
      {
        sessionId,
        prompt: [{ type: "text", text: "Reply with only the single word pong. No tools." }],
      },
      90000
    );
    if (pong.error) {
      fail("session/prompt pong error", JSON.stringify(pong.error));
      return;
    }
    const pongUpdates = updates.slice(beforePong);
    const kinds = pongUpdates.map((u) => {
      const p = u.params || {};
      const upd = p.update || p;
      return upd.sessionUpdate || p.sessionUpdate || "?";
    });
    const hasMsg = kinds.includes("agent_message_chunk") || kinds.includes("agent_message");
    if (!hasMsg) {
      fail("pong prompt got no agent_message_chunk", kinds.join(",") || "(no updates)");
      return;
    }
    pass(`pong prompt updates=${kinds.join(",") || "none"}`);

    const beforeRead = updates.length;
    const read = await request(
      "session/prompt",
      {
        sessionId,
        prompt: [
          {
            type: "text",
            text: "Call the read_file tool on README.md and then reply with only the first heading line.",
          },
        ],
      },
      90000
    );
    if (read.error) {
      fail("session/prompt read_file error", JSON.stringify(read.error));
      return;
    }
    const readKinds = updates.slice(beforeRead).map((u) => {
      const p = u.params || {};
      const upd = p.update || p;
      return upd.sessionUpdate || p.sessionUpdate || "?";
    });
    const hasTool = readKinds.includes("tool_call") || readKinds.includes("tool_call_update");
    if (!hasTool) {
      fail("read prompt got no tool_call", readKinds.join(",") || "(no updates)");
      return;
    }
    pass(`read_file prompt updates=${readKinds.join(",")}`);

    // 实测：session/cancel 作为 JSON-RPC *请求* 回 -32601 Method not found；
    // 要发无 id 的通知。
    try {
      child.stdin.write(
        JSON.stringify({ jsonrpc: "2.0", method: "session/cancel", params: { sessionId } }) + "\n"
      );
      pass("session/cancel notification");
    } catch (err) {
      fail("session/cancel notification write failed", err.message);
      return;
    }

    console.log(`DONE elapsed_ms=${Date.now() - started}`);
  } catch (err) {
    fail(err.message, stderrTail.slice(-1500));
  } finally {
    shutdown();
  }
}

main();
