#!/usr/bin/env node
/** Linger 单测用的假 ACP agent：stdio 一行一条 JSON-RPC。 */
"use strict";
const readline = require("readline");

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const t = String(line || "").trim();
  if (!t) return;
  let msg;
  try {
    msg = JSON.parse(t);
  } catch (_) {
    return;
  }
  const { id, method, params } = msg;
  if (method === "initialize") {
    send({ jsonrpc: "2.0", id, result: { protocolVersion: 1, agentCapabilities: {} } });
    return;
  }
  if (method === "session/new") {
    send({
      jsonrpc: "2.0",
      id,
      result: { sessionId: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" },
    });
    return;
  }
  if (method === "session/load") {
    const sessionId = (params && params.sessionId) || "";
    if (!sessionId) {
      send({ jsonrpc: "2.0", id, error: { code: -32602, message: "missing sessionId" } });
      return;
    }
    send({ jsonrpc: "2.0", id, result: { sessionId } });
    return;
  }
  if (method === "session/prompt") {
    const sessionId = (params && params.sessionId) || "";
    const text = JSON.stringify((params && params.prompt) || "");
    if (text.includes("FORCE_INVALID")) {
      send({ jsonrpc: "2.0", id, error: { code: -32602, message: "Invalid params" } });
      return;
    }
    send({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId,
        sessionUpdate: "agent_thought_chunk",
        content: { type: "text", text: "先看一眼" },
      },
    });
    send({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        sessionId,
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: "pong" },
      },
    });
    if (text.includes("README") || text.includes("read_file")) {
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId,
          sessionUpdate: "tool_call",
          title: "read_file README.md",
          status: "completed",
          toolCallId: "t1",
        },
      });
    }
    send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
    return;
  }
  if (method === "session/cancel") {
    if (id != null) send({ jsonrpc: "2.0", id, result: {} });
    return;
  }
  if (id != null) send({ jsonrpc: "2.0", id, result: {} });
});
