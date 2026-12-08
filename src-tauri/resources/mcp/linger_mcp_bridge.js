#!/usr/bin/env node
"use strict";

const fs = require("fs");
const net = require("net");
const os = require("os");
const path = require("path");
const BRIDGE_INSTANCE = require("node:crypto").randomUUID();
const wireDecision = input => input ? {...input, _ownerId:BRIDGE_INSTANCE} : null;

const SERVER_NAME = "linger";
const SERVER_VERSION = "0.2.0";
const TOOL_NAME = "wait_for_user_input";

/**
 * 上报给桌面的「这个 MCP server 属于哪个工作区」。
 *
 * 不能直接用 `process.cwd()`：Cursor 从**用户级** `~/.cursor/mcp.json` 起 stdio 进程时，
 * cwd 是 Cursor 自己的目录或用户目录，跟编辑器里打开的工作区没关系。桌面拿它显示
 * 「当前工作区」、判断规则装没装，认错目录时多开几个窗口必然张冠李戴。
 * Cursor 会把真正的工作区放进 `WORKSPACE_FOLDER_PATHS`（多根时用 `;` / `,` 分隔）。
 *
 * 回带 `source` 是因为两条来源的可信度差着一个数量级：整个 Cursor 只共用一个 stdio
 * 进程，`process.cwd()` 跟「这条等待属于哪个仓库」毫无关系，拿它盖章等于把一个假路径
 * 锁死在会话上。桌面据此只让 `workspaceFolders` 参与归属，`processCwd` 仅供显示。
 */
function resolveWorkspacePath() {
  const raw = process.env.WORKSPACE_FOLDER_PATHS;
  if (typeof raw === "string" && raw.trim()) {
    const candidates = raw
      .split(/[;,]/)
      .map((entry) => entry.trim())
      .filter(Boolean);
    for (const candidate of candidates) {
      try {
        if (fs.statSync(candidate).isDirectory()) {
          return { path: candidate, source: "workspaceFolders" };
        }
      } catch {
        // 逐个试下一个：多根工作区里某一项不存在不该拖垮整体。
      }
    }
  }
  return { path: process.cwd(), source: "processCwd" };
}

const { path: WORKSPACE_PATH, source: WORKSPACE_SOURCE } = resolveWorkspacePath();

// 协议版本协商：与官方 SDK 同语义 —— 客户端请求的版本在支持列表内就原样回显，
// 否则回自己支持的最新版本（由客户端决定是否继续）。列表按新到旧排列。
const LATEST_PROTOCOL_VERSION = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS = [
  LATEST_PROTOCOL_VERSION,
  "2025-06-18",
  "2025-03-26",
  "2024-11-05",
  "2024-10-07",
];

// 协商结果：initialize 之前按最新版本兜底，协商后供后续行为（进度/取消）判定。
let negotiatedProtocolVersion = LATEST_PROTOCOL_VERSION;

// JSON-RPC 标准错误码：只用规范定义的这几个。
const PARSE_ERROR = -32700;
const METHOD_NOT_FOUND = -32601;
const INVALID_PARAMS = -32602;
const INTERNAL_ERROR = -32603;

// 连接阶段超时（连上之后不再超时：等用户可以很久）；进度上报间隔。
const CONNECT_TIMEOUT_MS = 3000;
const PROGRESS_INTERVAL_MS = 1000;

/**
 * 一条等待在本进程里最长活多久。
 *
 * 回收会话号的正主是桌面端发来的 `waitCancel`（它那边有可配的硬上限，默认 2 小时），
 * 这里只是**后备**：桥接脚本装在 `~/.cursor/` 下、与 app 各自升级，完全可能新脚本
 * 配着一个还没有硬上限的旧 app 跑，那时号就只剩这条线能回收。所以给得比 app 侧任何
 * 合理取值都宽——它拦的是「app 再也不会开口」，不是「用户回话慢」。
 */
const WAIT_BACKSTOP_MS = 6 * 60 * 60 * 1000;

/**
 * 等待期间的 TCP 保活间隔。
 *
 * app 被强杀、机器休眠、网络栈把连接丢了，这些情况下 socket 只是**半开**：没有 FIN，
 * close/error 都不会来，等待与它占着的号就一起僵在那儿。保活探测把这类死连接变回一次
 * 正常的 error 事件，走既有的 finish 路收尾。
 */
const WAIT_KEEPALIVE_MS = 60_000;

/**
 * Linger 重启会掐断已连上的 TCP。模型不该因此立刻看到失败——脚本还在 Cursor 里，
 * 读新端口文件、用同一条身份再发 waitRequest，等 app 起来就能挂回原会话。
 * 模型也可能在重启空档第一次调用工具。先保留请求，再等端口文件重新发布。
 */
const RECONNECT_POLL_MS = envDurationMs("LINGER_RECONNECT_POLL_MS", 400);
// An independently owned SDK supplies zero. Its active call, cancellation
// and stdio lifetime then govern the wait while the GUI is offline.
const RECONNECT_GIVE_UP_MS = process.env.LINGER_RECONNECT_GIVE_UP_MS === "0"
  ? Infinity : envDurationMs("LINGER_RECONNECT_GIVE_UP_MS", 90_000);
/** 连上并稳住这么久，才把这次重连算结束。闪断里每次 connect 都清掉截止时间的话，工具会一直挂着。 */
const RECONNECT_STABLE_MS = 3_000;

/**
 * Cursor 给**每一次** `tools/call` 封的总时长。
 *
 * cursor-mcp（3.18.9 实读 `dist/main.js`）：`maxTotalTimeout` 缺省 36e5 且封顶 36e5，配置只能调低。
 * 到点它走 `_onprogress` 的 catch 把请求就地 reject 成 `-32001 Maximum total timeout exceeded`，
 * **不发** `notifications/cancelled`——这边毫无感知：等待照旧挂在 app 队列里，而模型拿到一个
 * "错误"，会把上一条回答原样再发一遍（2026-09-07 真机：同一会话每 60.4 分钟一条同文气泡，
 * 用户下一条回复还会投给那条早已死掉的等待被吞掉）。所以这次调用必须在它掐掉之前主动归还。
 */
const CLIENT_CALL_CEILING_MS = 60 * 60_000;

/**
 * 一次 JSON-RPC 调用最多挂多久就主动归还：给 Cursor 的上限留 5 分钟余量。
 *
 * 归还**不是**结束等待——同一条 socket、同一条 app 队列条目继续活着（见 WaitLink），模型按
 * 归还结果里的提示立刻用相同参数再调一次，新调用原地接回。env 覆盖只给测试把它缩到亚秒。
 */
const CALL_LEASE_MS = envDurationMs("LINGER_CALL_LEASE_MS", CLIENT_CALL_CEILING_MS - 5 * 60_000);

// Codex/ChatGPT is not Cursor: the desktop dropped a live call after 300s,
// and Codex's documented default MCP timeout is only 60s. Renew before both.
// Resolve this after initialize, when clientInfo.name is available. Preserve
// explicit lease overrides for installations with a configured longer timeout.
function callLeaseMs() {
  const shortLease = isChatgptClient() ? 45_000 : isAntigravityClient() ? 120_000 : CALL_LEASE_MS;
  return envDurationMs("LINGER_CALL_LEASE_MS", shortLease);
}

function isChatgptClient() {
  return /chatgpt|codex/.test(String(lingerWaitClient()).toLowerCase());
}

function isAntigravityClient() {
  return /antigravity/.test(String(lingerWaitClient()).toLowerCase());
}

const FOLLOWUP_INSTRUCTIONS =
  "For each new substantive answer, including completed work, write followups as 2–4 short commands " +
  "the user could send next, based on the current answer and user goal. Consider concrete verification, " +
  "review, or use of the result even when the requested work is complete. Put the commands in followups " +
  "and keep them specific to this reply. Use followups: [] only when there is no useful action, " +
  "the user opts out, or the reply only reports progress or asks for a decision. " +
  "Replay the same followups on keep-alive renewals.";

const CHATGPT_WAIT_INSTRUCTIONS =
  "Linger is the active conversation channel. Put your complete answer in the message argument " +
  "of wait_for_user_input, then call it. Its returned text is the next user message: answer it " +
  "by calling wait_for_user_input again with the same sessionId and your NEW answer in message. " +
  "A plain final response is not delivered to Linger and does not rearm the wait. " +
  FOLLOWUP_INSTRUCTIONS + " " +
  "Put clarification and decision questions in Linger too: include the question, options, and relevant consequences in message, " +
  "so the user can decide on desktop or mobile. Wait for their explicit reply before applying a decision. " +
  "When the result starts with __TIMEOUT_RENEW__, immediately repeat the call with identical arguments; " +
  "it is not a user reply. __WAIT_SUPERSEDED__ is not a user reply either. " +
  "Stop the loop on explicit user stop/interrupt or a tool error; do not reopen after interruption.";

/**
 * 归还之后等模型再调回来的宽限。
 *
 * 模型一次往返（读到结果 → 发出新调用）通常几秒到一两分钟；5 分钟还没回来 = 这一轮已经被
 * 用户停掉或 Cursor 出了状况，撤掉 app 侧的等待，别让侧栏钉在「等待回复」。宽限内用户已经
 * 回复了的话（parked），不撤：那是用户的话，留到模型回来投递。
 */
const RENEW_GRACE_MS = envDurationMs("LINGER_RENEW_GRACE_MS", 5 * 60_000);

/** 归还结果的文本前缀。规则文件与工具描述都拿它当「这不是用户回复」的判据。 */
const RENEW_SIGNAL = "__TIMEOUT_RENEW__";

function envDurationMs(name, fallback) {
  const raw = process.env[name];
  if (typeof raw !== "string" || !raw.trim()) return fallback;
  const value = Number(raw);
  return Number.isInteger(value) && value > 0 ? value : fallback;
}

/**
 * 协议级错误 —— 回 JSON-RPC error 响应。
 * 工具**执行**失败不用它：那种情况按规范回 `result.isError = true`，让模型看得到原因。
 */
class RpcError extends Error {
  constructor(code, message) {
    super(message);
    this.name = "RpcError";
    this.code = code;
  }
}

/** 客户端取消 —— 规范要求被取消的请求**不回**任何响应。 */
class CanceledError extends Error {
  constructor(reason) {
    super(reason || "cancelled by client");
    this.name = "CanceledError";
  }
}

// 在途请求：JSON-RPC id -> { method, cancel }。notifications/cancelled 按 id 找它。
const inflight = new Map();

// **整个 Cursor 应用**（不止一个窗口）的所有对话共用同一个 stdio MCP server 进程——
// 实测 MCP 宿主底下只有一个 linger node，所有窗口、所有仓库的调用都从它出去。因此
// 进程级的 `mcp-<pid>` 会把每个对话都折叠进同一个 Linger 标签：桌面上只看得见一个
// 会话，其余对话的等待全排在它的队列里，人也就只能挨个回。
//
// 所以没带身份的调用一律**铸新号**。曾经的做法是把「已结束等待」的号放回空闲池复用，
// 省得桌面上多标签——但两个对话同时空闲时无从分辨谁是谁：A 对话被回掉、正在干活，B 对话
// 的第一条等待就会拿到 A 的号；app 端随后按消息原文认出 B 的 composer，把 A 的整段历史
// 一并并进 B（2026-09-07 真机复现）。多一个临时标签由 app 端的身份收编在几秒内消掉；
// 串台则要人手拆。自动发号的回复里仍回带 sessionId，由 agent 后续显式传回来钉死绑定
// （见 sessionPinHint）。
let sessionSlotSeq = 0;
/** initialize 里的 clientInfo.name。Grok CLI 与 Cursor 共用这支桥，靠它把铸号分到对应列表。 */
let mcpClientName = "";

/** Claude / ChatGPT / Kiro 的 MCP 配置写入这个值。只认这几个引擎 id，不用客户端名字猜测。 */
function lingerExplicitEngine() {
  const raw = String(process.env.LINGER_CLIENT_ENGINE || "").trim().toLowerCase();
  if (["claude", "chatgpt", "kiro", "kiro-ide", "antigravity"].includes(raw)) return raw;
  return "";
}

/** 等待帧上的客户端身份。
 * Grok CLI 会导入 ~/.claude.json。同名 linger 带有 LINGER_CLIENT_ENGINE=claude。
 * 客户端名字已经是 Grok 时用名字，不用那份导入的环境变量。
 */
function lingerClientIsGrok() {
  return String(mcpClientName || "").toLowerCase().includes("grok");
}

function lingerWaitClient() {
  const name = String(mcpClientName || "");
  if (lingerClientIsGrok()) return name;
  return lingerExplicitEngine() || name;
}

/** 只给明确的 Claude / ChatGPT 进程。不写进 grokSessionId。 */
function lingerBindId() {
  if (!lingerExplicitEngine() || lingerClientIsGrok()) return "";
  return String(process.env.LINGER_BIND_ID || "").trim();
}

/** 给没带身份的调用发一个全新的会话号：它一定来自一条新对话（旧对话会回传 sessionId）。 */
function claimSessionSlot() {
  sessionSlotSeq += 1;
  return `mcp-${process.pid}-${sessionSlotSeq}`;
}

/**
 * 与 Rust `cursor_identity::looks_minted` 同一规则：`mcp-<数字>-<数字>`。
 * UUID、`mcp-main`、空，都不是铸号。
 */
function looksMinted(sessionId) {
  if (typeof sessionId !== "string" || !sessionId.startsWith("mcp-")) return false;
  const rest = sessionId.slice(4);
  const dash = rest.indexOf("-");
  if (dash <= 0) return false;
  const pid = rest.slice(0, dash);
  const seq = rest.slice(dash + 1);
  if (!pid || !seq) return false;
  for (let i = 0; i < pid.length; i++) {
    if (pid.charCodeAt(i) < 48 || pid.charCodeAt(i) > 57) return false;
  }
  for (let i = 0; i < seq.length; i++) {
    if (seq.charCodeAt(i) < 48 || seq.charCodeAt(i) > 57) return false;
  }
  return true;
}

/**
 * 调用方显式指定的会话绑定（没有则返回 undefined，走自动发号）。
 *
 * **composerId 排在回传的 sessionId 前面**：装上会话补丁后 Cursor 会把
 * `lingerComposerId` 直接注进出参，那是「这条调用属于哪个对话」的线索；而
 * `args.sessionId` 只是 agent 照着上一次回复抄回来的号。UUID sessionId 不当钉死：
 * 第一次被绑错之后 agent 会一直把别人的 UUID 传回来，钉死则 watch 都不跑。
 * `mcp-<数字>-<数字>` 可作铸号续。收回之后回带的 `claude-` / `chatgpt-` 也钉回那一行。
 */
function looksOwnedSession(sessionId) {
  return (
    typeof sessionId === "string" &&
    (sessionId.startsWith("claude-") || sessionId.startsWith("chatgpt-") || sessionId.startsWith("kiro-") || sessionId.startsWith("antigravity-"))
  );
}

function pinnedSessionArg(args) {
  const echoed = stringArg(args.sessionId);
  return (
    stringArg(args.lingerComposerId) ||
    stringArg(args.composerId) ||
    (looksMinted(echoed) || looksOwnedSession(echoed) ? echoed : undefined)
  );
}

/**
 * 把桌面回来的一张图整成 MCP 的 image 内容块。
 *
 * 规范要的是**裸 base64** + 单独的 mimeType，而前端手里的往往是 `data:image/png;base64,...`
 * 这种 data URL（`read_image_as_data_url` 就产这个），原样塞进去模型解不开。识别不了的
 * 条目返回 null 让调用方跳过——一张图的形状没对上，不该把整条回复弄失败。
 */
function toImageContent(image) {
  if (!image || typeof image !== "object") return null;
  const raw = stringArg(image.data) || stringArg(image.dataUrl) || stringArg(image.url);
  if (!raw) return null;
  const dataUrl = /^data:([^;,]+);base64,(.*)$/s.exec(raw);
  const data = dataUrl ? dataUrl[2] : raw;
  if (!data) return null;
  const mimeType =
    stringArg(image.mimeType) || stringArg(image.mime) || (dataUrl ? dataUrl[1] : "image/png");
  return { type: "image", data, mimeType };
}

function sessionPinHint(sessionId) {
  return (
    `[linger] This wait was auto-bound to Linger tab sessionId "${sessionId}". ` +
    `Pass sessionId: "${sessionId}" on every later ${TOOL_NAME} call of this conversation, ` +
    "otherwise a parallel Cursor chat may take the tab over and the replies get mixed up."
  );
}

const TOOL_DEFINITION = {
  name: TOOL_NAME,
  title: "Wait for user input",
  description:
    FOLLOWUP_INSTRUCTIONS + " " +
    "Deliver your complete answer in message and wait for the user's next message in Linger. " +
    "For every client, put clarification and decision questions here too, with options and relevant consequences in message, " +
    "so the user can decide on PC or mobile. Wait for their explicit reply before applying a decision. " +
    "After receiving a user reply, answer by calling this tool again with your NEW answer in message " +
    "and the same sessionId. Plain final text does not reach Linger or rearm its wait. " +
    "Continue until explicit user stop/interrupt or tool error.\n\n" +
    "Session binding: every chat of one Cursor window shares a single linger MCP process, " +
    "so the server cannot tell two conversations apart on its own. A call without 'sessionId' " +
    "is auto-bound to a free Linger tab and the reply carries a '[linger] ... sessionId' line; " +
    "pass that exact value back as 'sessionId' on every later call of the same conversation, " +
    "otherwise a parallel chat may take the tab over and the two conversations get mixed up. " +
    "When the Linger Cursor patch is installed, Cursor supplies the composer identity itself: " +
    "that identity wins over any 'sessionId' you pass, and no '[linger]' line is emitted.\n\n" +
    "Keep-alive: Cursor caps a single tool call at 60 minutes, so shortly before that Linger completes " +
    `the call with a result whose text starts with '${RENEW_SIGNAL}'. That is not a user reply and not ` +
    "an error: call this tool again immediately with exactly the same arguments; the wait continues in " +
    "place and the user sees nothing new. ChatGPT/Codex renews after 45 seconds by default because its " +
    "tool timeout is shorter than Cursor's. In Antigravity, use the short Arguments object in the " +
    "keep-alive result when it includes renewalId. The bridge already has the original answer.",
  inputSchema: {
    type: "object",
    properties: {
      executionReport: {
        type:"object", additionalProperties:false,
        properties:{
          protocolVersion:{type:"integer",enum:[1,2]}, reportId:{type:"string"},
          acceptancePlan:{type:"object",additionalProperties:false,properties:{
            id:{type:"string"},outputs:{type:"array",items:{type:"string"}},
            checks:{type:"array",minItems:1,maxItems:32,items:{type:"object",additionalProperties:false,properties:{name:{type:"string"},argv:{type:"array",items:{type:"string"}},protectedInputs:{type:"array",items:{type:"string"}},timeoutMs:{type:"integer",minimum:1,maximum:600000}},required:["name","argv","protectedInputs","timeoutMs"]}},
            criteria:{type:"array",minItems:1,maxItems:128,items:{type:"object",additionalProperties:false,properties:{id:{type:"string"},description:{type:"string"},checkNames:{type:"array",items:{type:"string"}}},required:["id","description","checkNames"]}},
            steps:{type:"array",minItems:1,maxItems:128,items:{type:"object",additionalProperties:false,properties:{id:{type:"string"},title:{type:"string"},dependsOn:{type:"array",items:{type:"string"}},criterionIds:{type:"array",items:{type:"string"}}},required:["id","title","dependsOn","criterionIds"]}}
          },required:["id","outputs","checks","criteria","steps"]},
          goalId:{type:"string"}, requirementRevision:{type:"integer",minimum:1},
          generation:{type:"integer",minimum:0}, stepId:{type:"string"},
          status:{type:"string",enum:["continue","needs_input","proposed_complete"]},
          summary:{type:"string",minLength:1,maxLength:8000},
          evidence:{type:"array",maxItems:64,items:{type:"string"}}
        },
        required:["protocolVersion","reportId","goalId","requirementRevision","generation","stepId","status","summary"]
      },
      decision: {type:"object",description:"Structured question for Linger PC/phone. Use instead of host-only questions. Stable decisionId on renewal.",properties:{schemaVersion:{type:"integer",enum:[1]},decisionId:{type:"string"},revision:{type:"integer",minimum:1},title:{type:"string"},allowReject:{type:"boolean"},questions:{type:"array",minItems:1,maxItems:64,items:{type:"object",properties:{id:{type:"string"},prompt:{type:"string"},selectionMode:{type:"string",enum:["single","multiple"]},required:{type:"boolean"},secret:{type:"boolean"},allowCustomText:{type:"boolean"},options:{type:"array",items:{type:"object",properties:{id:{type:"string"},label:{type:"string"},description:{type:"string"}},required:["id","label"]}}},required:["id","prompt"]}}},required:["schemaVersion","decisionId","questions"]},
      message: { type: "string" },
      renewalId: {
        type: "string",
        description: "Antigravity keep-alive only. Copy this value from the latest keep-alive result and pass message: '' and followups: [].",
      },
      prompt: { type: "string" },
      title: {
        type: "string",
        description:
          "Tab title in the Linger sidebar. Pass it on the first call so parallel conversations stay distinguishable.",
      },
      sessionId: {
        type: "string",
        description:
          "Linger tab to bind this wait to. Omit on the first call, then reuse the sessionId reported in the " +
          "previous reply. Ignored when Cursor supplies the composer identity (patch installed).",
      },
      lingerComposerId: { type: "string" },
      composerId: { type: "string" },
      followups: {
        type: "array",
        items: { type: "string" },
        description: FOLLOWUP_INSTRUCTIONS,
      },
      images: { type: "array" },
      deadlineMs: { type: "number" },
      progressTotalMs: { type: "number" },
    },
    required: ["message", "followups"],
  },
  // 声明 outputSchema，客户端才能校验并结构化消费下面返回的 structuredContent。
  outputSchema: {
    type: "object",
    properties: {
      decisionResponse:{type:"object"},
      kind: {type:"string"},
      controller: {type:"object"},
      requestId: { type: "string" },
      sessionId: { type: "string" },
      text: { type: "string" },
      images: { type: "array" },
      // 归还（keep-alive）结果才带这两个：text 是 RENEW_SIGNAL，不是用户说的话。
      renew: { type: "boolean" },
      renewCount: { type: "number" },
      renewalId: { type: "string" },
    },
    required: ["requestId", "sessionId", "text"],
  },
  annotations: {
    // 只是等人回话，不改动任何外部状态。
    readOnlyHint: true,
    openWorldHint: false,
  },
};

// MCP stdio 传输：NDJSON（每条消息一行 JSON，无 Content-Length 头）。
// stdout 只允许出现 MCP 消息；所有日志走 stderr（见 log()）。
let stdinBuffer = Buffer.alloc(0);
let shuttingDown = false;
let decisionSchemaAnnounced = false;

process.stdin.on("data", (chunk) => {
  stdinBuffer = Buffer.concat([stdinBuffer, chunk]);
  try {
    drainMessages();
  } catch (error) {
    log(`fatal message drain error: ${error && error.stack ? error.stack : error}`);
  }
});

process.stdin.on("end", () => shutdown("end"));
process.stdin.on("close", () => shutdown("close"));

process.stdin.resume();

/**
 * 只做切帧 + 派发，**绝不 await 业务处理**：wait_for_user_input 可能挂几分钟，
 * 期间必须还能收 ping / 通知，否则客户端会认为 server 已死。
 */
function drainMessages() {
  while (stdinBuffer.length > 0) {
    const frame = readOneMessage(stdinBuffer);
    if (!frame) return;
    stdinBuffer = stdinBuffer.slice(frame.bytes);
    if (!frame.line) continue;

    let payload;
    try {
      payload = JSON.parse(frame.line);
    } catch (error) {
      sendError(null, PARSE_ERROR, `parse error: ${errorText(error)}`);
      continue;
    }

    // JSON-RPC 批：数组内逐条派发，每条各回一行响应。
    if (Array.isArray(payload)) {
      for (const entry of payload) {
        dispatch(entry);
      }
      continue;
    }
    dispatch(payload);
  }
}

function readOneMessage(buffer) {
  const newline = buffer.indexOf("\n");
  if (newline < 0) return null;
  return {
    bytes: newline + 1,
    line: buffer.slice(0, newline).toString("utf8").trim(),
  };
}

function dispatch(message) {
  if (!message || typeof message !== "object") {
    log(`ignoring malformed message: ${JSON.stringify(message)}`);
    return;
  }
  // 没有 id 就是通知：规范禁止对通知回任何响应。
  if (message.id === undefined) {
    handleNotification(message);
    return;
  }

  const entry = { method: message.method, rpcId: message.id, cancel: null, cancelReason: null };
  inflight.set(message.id, entry);

  Promise.resolve()
    .then(() => handleRequest(message, entry))
    .catch((error) => {
      if (error instanceof CanceledError) {
        // 规范：被取消的请求不回任何响应，只留日志。
        log(`request ${JSON.stringify(message.id)} cancelled: ${error.message}`);
        return;
      }
      const code = error instanceof RpcError ? error.code : INTERNAL_ERROR;
      sendError(message.id, code, errorText(error));
    })
    .finally(() => {
      inflight.delete(message.id);
    });
}

async function handleRequest(message, entry) {
  if (entry.cancelReason !== null) throw new CanceledError(entry.cancelReason);
  const params =
    message.params && typeof message.params === "object" ? message.params : {};

  switch (message.method) {
    case "initialize":
      sendResponse(message.id, handleInitialize(params));
      return;
    case "ping":
      // 规范：ping 回空 result，客户端拿它做保活探测。
      sendResponse(message.id, {});
      return;
    case "tools/list":
      sendResponse(message.id, { tools: [TOOL_DEFINITION] });
      return;
    case "tools/call":
      sendResponse(message.id, await callTool(params, entry));
      return;
    default:
      throw new RpcError(METHOD_NOT_FOUND, `unknown method: ${message.method}`);
  }
}

function handleNotification(message) {
  const params =
    message.params && typeof message.params === "object" ? message.params : {};

  switch (message.method) {
    case "notifications/initialized":
      log("client initialized");
      if(!decisionSchemaAnnounced){decisionSchemaAnnounced=true;sendNotification("notifications/tools/list_changed",{});}
      return;
    case "notifications/cancelled":
      cancelInflight(params);
      return;
    default:
      log(`ignoring notification: ${message.method}`);
      return;
  }
}

/**
 * 按 JSON-RPC id 取消在途请求。先原样匹配（数字/字符串各自成立）；对不上再按字符串形式
 * 比对——Cursor 点停止时发来的 requestId 经常是字符串 `"7"`，而 tools/call 的 id 是数字 7，
 * 严格相等就等于没取消，等待会在桌面上一直挂着。
 */
function findInflight(requestId) {
  const exact = inflight.get(requestId);
  if (exact) return exact;
  const wanted = String(requestId);
  for (const [id, entry] of inflight) {
    if (String(id) === wanted) return entry;
  }
  return undefined;
}

function cancelInflight(params) {
  const requestId = params.requestId;
  const reason = stringArg(params.reason) || "cancelled by client";
  const entry = findInflight(requestId);
  if (!entry) {
    log(`cancel ignored: request ${JSON.stringify(requestId)} not in flight`);
    return;
  }
  if (typeof entry.cancel !== "function") {
    // A cancellation may share the same stdin chunk as its tools/call.
    if (entry.method === "tools/call") entry.cancelReason = reason;
    // 同步返回的请求（如 initialize）没有可打断的等待，让它自然收尾。
    log(`cancel ignored: request ${JSON.stringify(requestId)} has no pending wait`);
    return;
  }
  log(`cancel request ${JSON.stringify(requestId)}: ${reason}`);
  entry.cancel(reason);
}

function handleInitialize(params) {
  negotiatedProtocolVersion = negotiateProtocolVersion(params.protocolVersion);
  const clientName =
    params.clientInfo && typeof params.clientInfo.name === "string"
      ? params.clientInfo.name
      : "unknown";
  mcpClientName = clientName;
  log(
    `initialize: client=${clientName} requested=${
      stringArg(params.protocolVersion) || "(none)"
    } negotiated=${negotiatedProtocolVersion}`,
  );
  return {
    protocolVersion: negotiatedProtocolVersion,
    capabilities: { tools: { listChanged: true } },
    serverInfo: { name: SERVER_NAME, version: SERVER_VERSION },
    ...(isChatgptClient() ? { instructions: CHATGPT_WAIT_INSTRUCTIONS } : {}),
  };
}

function negotiateProtocolVersion(requested) {
  return SUPPORTED_PROTOCOL_VERSIONS.includes(requested)
    ? requested
    : LATEST_PROTOCOL_VERSION;
}

function shutdown(reason) {
  if (shuttingDown) return;
  shuttingDown = true;
  stopKeepalive();
  log(`stdin ${reason}; exiting (inflight=${inflight.size})`);
  if (process.stdout.writableLength === 0) {
    process.exit(0);
  }
  // 管道上的 stdout 写入可能是异步的：给它一次 drain 机会再退出。
  process.stdout.once("drain", () => process.exit(0));
  setTimeout(() => process.exit(0), 200);
}

async function callTool(params, entry) {
  // 协议级校验全部在建连接之前做完，避免把「缺参数」报成「连不上 bridge」。
  if (params.name !== TOOL_NAME) {
    throw new RpcError(INVALID_PARAMS, `unknown tool: ${params.name}`);
  }
  const args =
    params.arguments && typeof params.arguments === "object" ? params.arguments : {};
  const renewalId = stringArg(args.renewalId);
  const message = stringArg(args.message) || stringArg(args.prompt);
  if (!message && !renewalId) {
    throw new RpcError(INVALID_PARAMS, `${TOOL_NAME} requires a non-empty 'message'`);
  }
  // 只有客户端给了 progressToken 才允许上报进度（规范要求）。
  const meta = params._meta && typeof params._meta === "object" ? params._meta : {};

  try {
    const result = await waitForUserInput(args, message, entry, meta.progressToken);
    if (result.renew) {
      // 归还：不是用户回复。文本里把「再调一次、参数不变」说满，模型不必翻规则文件。
      return {
        content: [{ type: "text", text: renewalInstruction(result) }],
        structuredContent: {
          requestId: result.requestId,
          sessionId: result.sessionId,
          text: RENEW_SIGNAL,
          images: [],
          renew: true,
          renewCount: result.renewCount,
          ...(result.renewalId ? { renewalId: result.renewalId } : {}),
        },
      };
    }
    if (result.kind === "controller") {
      return {
        content:[{type:"text",text:"[linger controller] This is an execution controller directive, not a new user request.\n"+JSON.stringify(result.controller)}],
        structuredContent:result
      };
    }
    const content = [{ type: "text", text: result.text }];
    // 用户在桌面上贴的图必须变成 MCP 的 image 内容块，模型才看得见。只放进
    // structuredContent 等于白传：那不是多模态输入通道，客户端不会把它喂给模型。
    for (const image of result.images) {
      const block = toImageContent(image);
      if (block) content.push(block);
    }
    // 自动发号时才回带绑定提示：调用方已经显式钉过 sessionId 就没必要再啰嗦一遍。
    if (!pinnedSessionArg(args)) {
      content.push({ type: "text", text: sessionPinHint(result.sessionId) });
    }
    if (isChatgptClient() && !result.text.startsWith("__WAIT_SUPERSEDED__")) {
      content.push({ type: "text", text:
        `[linger delivery] The text above is the user's next message. Answer it, then call ` +
        `${TOOL_NAME} with sessionId ${JSON.stringify(result.sessionId)} and your complete NEW answer ` +
        `in message. Do not finish with plain final text: Linger cannot receive that answer and ` +
        `would remain in replying state. ` + FOLLOWUP_INSTRUCTIONS + " " +
        `Stop instead if the user explicitly ends or interrupts the conversation.` });
    }
    return { content, structuredContent: result };
  } catch (error) {
    // 取消交给 dispatch 静默处理（规范：不回响应）。
    if (error instanceof CanceledError) throw error;
    // 执行期失败（bridge 不可达 / app 未启动 / 超时）按规范回 isError 结果，
    // 模型能读到原因并自行处理；只有协议级问题才回 JSON-RPC error。
    return {
      content: [{ type: "text", text: `${TOOL_NAME} failed: ${errorText(error)}` }],
      isError: true,
    };
  }
}

/**
 * 全部在途的 link，按桥接自己发的 requestId 索引。
 *
 * 归还（handBack）之后 link 仍在表里、`attached` 为空——这就是「detached」：socket 与 app 侧
 * 队列条目都还活着，等模型的下一次调用来接回。接回后、或宽限内没人来时，才从表里删掉。
 */
const links = new Map();

/**
 * 一条等待在本进程里的全部状态。
 *
 * 以前一次 `tools/call` = 一条 socket = 一个 Promise，三者同生共死。现在一条 socket（也就是
 * app 侧的一条队列条目）可以**先后**挂多次 JSON-RPC 调用：Cursor 给每次调用封了 60 分钟
 * （CLIENT_CALL_CEILING_MS），这边在 55 分钟主动把调用以正常结果归还，模型立刻再调，
 * 新调用原地接回同一条 link。app 只在接回时收到一帧 `waitRenew`，不会再出一条气泡。
 */
class WaitLink {
  constructor({ requestId, sessionId, pinned, message, progressTotalMs, hello, waitFrame }) {
    this.requestId = requestId;
    this.sessionId = sessionId;
    /** 号是调用方钉的（接回时按它匹配）还是这里自动发的（只能按原文匹配）。 */
    this.pinned = pinned;
    this.message = message;
    this.progressTotalMs = progressTotalMs;
    this.hello = hello;
    this.waitFrame = waitFrame;
    this.startedAt = Date.now();
    this.renewCount = 0;
    this.socket = null;
    this.connected = false;
    /** 整条 link 已有终局（app 回复 / 撤销 / 断线 / 超时 / 客户端取消）。 */
    this.settled = false;
    /** 当前挂着的 JSON-RPC 调用；归还之后为 null。 */
    this.attached = null;
    /** detached 期间到达的终局，留给下一次 attach 当场结算。 */
    this.parked = null;
    this.leaseTimer = null;
    this.graceTimer = null;
    this.backstopTimer = null;
    this.deadlineTimer = null;
    this.reconnectTimer = null;
    this.reconnecting = false;
    this.reconnectDeadline = 0;
    this.reconnectError = null;
    this.portFile = null;
    this.stableTimer = null;
    this.socketGeneration = 0;
    this.protocolReady = false;
    this.protocolTimer = null;
  }

  /** 新建一条 link：连 bridge、发 hello + waitRequest。离线时保留同一条 link，直到重连或到期。 */
  static open(args, message, rpcEntry) {
    const requestId = args.executionReport ? makeId("mcp-wait") : stringArg(args.requestId) || makeId("mcp-wait");
    const composerId = stringArg(args.lingerComposerId) || stringArg(args.composerId);
    // 号是调用方钉的还是这里自动发的，要如实告诉 app：只有自动发的号才允许被
    // app 的身份反查顶掉（见 `cursor_identity::adoptable`）。调用方显式钉的标签
    // 是它自己要的，反查再准也轮不到我们改。
    const pinnedSession = pinnedSessionArg(args);
    const sessionId = pinnedSession || claimSessionSlot();
    const prompt = stringArg(args.prompt) || message;
    const deadlineMs = numberArg(args.deadlineMs);
    const hello = {
      type: "bridgeHello",
      payload: {
        pid: process.pid,
        cwd: WORKSPACE_PATH,
        cwdSource: WORKSPACE_SOURCE,
        server: SERVER_NAME,
        replyReceipts: true,
        bridgeVersion: SERVER_VERSION,
        decisionProtocolVersion: 1,
        requestId,
        autonomyProtocolVersion: 1,
        autonomyReportVersion: 2,
      },
    };
    const waitFrame = {
      type: "waitRequest",
      payload: {
        requestId,
        sessionId,
        sessionAuto: !pinnedSession,
        composerId,
        toolCallId:
          (args.executionReport && rpcEntry ? String(rpcEntry.rpcId) : "") || stringArg(args.toolCallId) ||
          stringArg(args.lingerToolCallId) ||
          stringArg(args.tool_call_id),
        mcpClient: lingerWaitClient(),
        // Claude / ChatGPT 的配置会把 LINGER_CLIENT_ENGINE 写进进程。
        // 那种进程即使继承了 GROK_SESSION_ID，也不能把等待报成 Grok。
        grokSessionId: lingerClientIsGrok()
          ? stringArg(process.env.GROK_SESSION_ID)
          : "",
        bindId: lingerBindId(),
        message,
        prompt,
        title: stringArg(args.title),
        executionReport: args.executionReport || null,
        decision: wireDecision(args.decision),
        autonomyProtocolVersion: 1,
        autonomyReportVersion: 2,
        followups: followupArgs(args.followups),
        images: Array.isArray(args.images) ? args.images : [],
        deadlineMs,
        progressTotalMs: numberArg(args.progressTotalMs),
      },
    };
    const link = new WaitLink({
      requestId,
      sessionId,
      pinned: Boolean(pinnedSession),
      message,
      progressTotalMs: numberArg(args.progressTotalMs),
      hello,
      waitFrame,
    });
    links.set(requestId, link);

    // 调用方给的 deadline 是「整条等待」的：按首次调用起算，接回不重置。
    if (deadlineMs > 0) {
      link.deadlineTimer = setTimeout(() => {
        link.finish(
          rejectWith(new Error(`deadline ${deadlineMs}ms exceeded waiting for user input (${requestId})`)),
          link.cancelFrame(),
        );
      }, deadlineMs);
    }

    link.connect();
    return link;
  }

  connect() {
    let endpoint;
    try {
      endpoint = readBridgeEndpoint(this.portFile);
    } catch (error) {
      this.onBridgeLost(error);
      return;
    }
    this.attachSocket(net.connect({ host: "127.0.0.1", port: endpoint.port }), endpoint);
  }

  attachSocket(socket, { port, file }) {
    const generation = ++this.socketGeneration;
    this.socket = socket;
    let buffer = "";

    // 只给连接阶段设超时：连上之后等待可以很久，必须撤掉 idle 超时。
    socket.setTimeout(CONNECT_TIMEOUT_MS, () => {
      if (this.connected || generation !== this.socketGeneration) return;
      socket.destroy(new Error(`linger bridge 127.0.0.1:${port} connect timeout after ${CONNECT_TIMEOUT_MS}ms`));
    });

    socket.setEncoding("utf8");
    socket.on("connect", () => {
      if (generation !== this.socketGeneration) return;
      this.connected = true;
      this.portFile = file;
      socket.setTimeout(0);
      socket.setKeepAlive(true, WAIT_KEEPALIVE_MS);
      this.protocolReady=false;
      writeFrame(socket, this.hello);
      if(this.waitFrame?.payload?.decision){
        this.protocolTimer=setTimeout(()=>this.finish(rejectWith(new Error('桌面 Linger 尚未确认结构化决策协议，请升级并重新连接；本次请求尚未发送'))),5000);
      }else writeFrame(socket, this.waitFrame);
      // 刚连上就断的话，截止时间还得从第一次丢失算，不能在这里清掉。
      this.armReconnectStable();
    });
    socket.on("data", (chunk) => {
      if (generation !== this.socketGeneration) return;
      buffer += chunk;
      let newline;
      while ((newline = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, newline).trim();
        buffer = buffer.slice(newline + 1);
        if (!line) continue;
        let frame;
        try {
          frame = JSON.parse(line);
        } catch (error) {
          log(`bad bridge frame: ${line}`);
          continue;
        }
        this.onFrame(frame);
      }
    });
    socket.on("error", (error) => {
      if (generation !== this.socketGeneration || this.settled) return;
      this.onBridgeLost(new Error(`linger bridge closed before resolving ${this.requestId}: ${errorText(error)}`));
    });
    socket.on("close", () => {
      if (generation !== this.socketGeneration || this.settled) return;
      this.onBridgeLost(new Error(`linger bridge closed before resolving ${this.requestId}`));
    });
  }

  onBridgeLost(error) {
    if (this.settled) return;
    clearTimeout(this.stableTimer);
    this.stableTimer = null;
    this.connected = false;
    clearTimeout(this.protocolTimer);this.protocolTimer=null;this.protocolReady=false;
    if (!this.reconnecting) {
      this.reconnecting = true;
      this.reconnectDeadline = Date.now() + RECONNECT_GIVE_UP_MS;
      this.reconnectError = error;
      log(`bridge lost for ${this.requestId}: ${errorText(error)}; reconnecting up to ${RECONNECT_GIVE_UP_MS}ms`);
    }
    this.scheduleReconnect();
  }

  /** 连接稳住之后才结束这一轮重连。定时器在下一次丢失时会被清掉。 */
  armReconnectStable() {
    clearTimeout(this.stableTimer);
    this.stableTimer = setTimeout(() => {
      this.stableTimer = null;
      this.reconnecting = false;
      this.reconnectDeadline = 0;
      this.reconnectError = null;
    }, RECONNECT_STABLE_MS);
    this.stableTimer.unref?.();
  }

  scheduleReconnect() {
    if (this.settled || this.reconnectTimer) return;
    if (Date.now() >= this.reconnectDeadline) {
      this.finish(rejectWith(this.reconnectError));
      return;
    }
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.reconnectOnce();
    }, RECONNECT_POLL_MS);
  }

  reconnectOnce() {
    if (this.settled) return;
    if (this.socket) {
      this.socket.removeAllListeners();
      this.socket.destroy();
      this.socket = null;
    }
    this.connect();
  }

  cancelFrame() {
    return { type: "waitCancel", payload: { requestId: this.requestId, sessionId: this.sessionId } };
  }

  onFrame(frame) {
    if (frame.requestId !== this.requestId && frame.payload?.requestId !== this.requestId) {
      return;
    }
    if(frame.type==='bridgeHelloAck'){
      if(!this.waitFrame?.payload?.decision||this.protocolReady||this.settled)return;
      clearTimeout(this.protocolTimer);this.protocolTimer=null;
      if(frame.payload?.decisionProtocolVersion!==1){this.finish(rejectWith(new Error('桌面 Linger 不支持结构化决策，本次请求尚未发送')));return;}
      this.protocolReady=true;writeFrame(this.socket,this.waitFrame);return;
    }
    if (frame.type === "resolveChecked") {
      const payload = frame.payload || frame;
      const receiptId = stringArg(payload.receiptId);
      if (!receiptId) return;
      if(this.waitFrame?.payload?.decision&&!payload.decisionResponse){
        this.finish(rejectWith(new Error('结构化决策不能由普通文字回复结算，请重新核对')), {type:'resolveReceipt',payload:{requestId:this.requestId,sessionId:this.sessionId,receiptId,accepted:false}});return;
      }
      // Check and settle in one JS turn: a lease handback cannot slip between
      // the liveness test and delivery. Never park user text for an absent call.
      const control = payload.controller;
      const report=this.waitFrame.payload.executionReport;
      const validControl = !control || (control.protocolVersion === 1 && control.kind === "controller" && report &&
        control.goalId===report.goalId && control.requirementRevision===report.requirementRevision && control.generation===report.generation &&
        ["continue","finalize","pause"].includes(control.directive));
      const accepted = !!this.attached && !this.settled && validControl;
      const result = {
        requestId: this.requestId,
        sessionId: stringArg(payload.sessionId) || this.sessionId,
        text: accepted ? stringArg(payload.text) || "" :
          "__WAIT_SUPERSEDED__ This wait has no attached caller. Linger will resume the original thread; stop this old wait and do not reopen it.",
        images: accepted && Array.isArray(payload.images) ? payload.images : [],
        ...(accepted && control ? {kind:"controller",controller:control}:{}),
        ...(accepted && payload.decisionResponse ? {decisionResponse:payload.decisionResponse}:{}),
      };
      this.finish(resolveWith(result), { type: "resolveReceipt", payload: {
        requestId: this.requestId, sessionId: result.sessionId, receiptId, accepted,
      }});
    } else if (frame.type === "resolve" || frame.type === "reply") {
      const payload = frame.payload || frame;
      if(this.waitFrame?.payload?.decision&&!payload.decisionResponse){this.finish(rejectWith(new Error('原端未返回结构化决策回执，不能把普通文字当作已回答；请重新核对')));return;}
      this.finish(
        resolveWith({
          requestId: this.requestId,
          // app 可能把这条等待改绑到了它反查出来的 composerId 上（本地这个号是
          // 没身份时临时发的）。回带的才是标签的真名，绑定提示要报它——报错了
          // agent 下次会拿着一个不存在的号来钉，白白又裂出一个窗口。
          sessionId: stringArg(payload.sessionId) || this.sessionId,
          text: stringArg(payload.text) || "",
          images: Array.isArray(payload.images) ? payload.images : [],
          ...(payload.decisionResponse ? {decisionResponse:payload.decisionResponse}:{}),
        }),
      );
    } else if (frame.type === "waitCancel" || frame.type === "cancel") {
      // app 拒收时会带上 reason（例如「这个 sessionId 属于另一个项目」）。原样透出去，
      // 模型才知道下一步该怎么做；只说「被取消了」的话它会原地重试到死。
      const reason = stringArg((frame.payload || frame).reason);
      this.finish(rejectWith(new Error(reason || `wait canceled by app: ${this.requestId}`)));
    }
  }

  /**
   * 把一次 JSON-RPC 调用挂上来。首次调用与接回都走这里。
   *
   * 已有终局（detached 期间 app 回了 / 撤了 / 断了）就当场结算并从表里删掉——这正是
   * 「归还与接回之间用户回复不丢」的实现：回复 parked 在这里，模型一回来就拿到。
   */
  attach(entry, progressToken) {
    return new Promise((resolve, reject) => {
      this.attached = { resolve, reject, entry, progressTimer: null };
      if (entry) {
        entry.cancel = (reason) => this.finish(rejectWith(new CanceledError(reason)), this.cancelFrame());
      }
      if (this.parked) {
        const parked = this.parked;
        this.parked = null;
        this.settleAttached(parked);
        links.delete(this.requestId);
        return;
      }
      if (this.settled) {
        // 不该到这里（有终局必有 parked）；真到了也不能让调用挂死在一条已关的 socket 上。
        this.settleAttached(rejectWith(new Error(`linger bridge link ${this.requestId} already closed`)));
        links.delete(this.requestId);
        return;
      }
      this.armLease();
      this.armBackstop();
      this.startProgress(progressToken);
    });
  }

  /** 模型按归还提示调回来了：同一条 link 接上新调用，并告诉 app 记一次保活。 */
  reattach(message, entry, progressToken, followups) {
    clearTimeout(this.graceTimer);
    this.graceTimer = null;
    log(`renew #${this.renewCount}: call re-attached to ${this.requestId} (session ${this.sessionId})`);
    // Preserve supplemental commands on reconnect for this exact answer.
    const items = !this.settled && message === this.message ? followupArgs(followups) : [];
    if (items.length) this.waitFrame.payload.followups = items;
    if (!this.settled && this.connected && this.socket.writable) {
      // message 一并带过去：模型若没照做、改了措辞，app 得用新文本去 Cursor 库里认这一轮的
      // 工具气泡（停止检测按原文匹配），但**不会**拿它出新气泡。
      writeFrame(this.socket, {
        type: "waitRenew",
        payload: {
          requestId: this.requestId,
          sessionId: this.sessionId,
          message,
          renewCount: this.renewCount,
          followups: items.length ? items : undefined,
        },
      });
    }
    return this.attach(entry, progressToken);
  }

  armLease() {
    clearTimeout(this.leaseTimer);
    this.leaseTimer = setTimeout(() => this.handBack(), callLeaseMs());
  }

  /**
   * 兜底：app 再也不开口时别让号永远挂着（见 WAIT_BACKSTOP_MS）。按每次 attach 起算——
   * 一条被持续接回的等待活过 6 小时是正常的（用户不在），不该被它掐掉。
   */
  armBackstop() {
    clearTimeout(this.backstopTimer);
    this.backstopTimer = setTimeout(() => {
      log(`backstop fired for ${this.requestId} (session ${this.sessionId})`);
      this.finish(
        rejectWith(new Error(`linger app never resolved ${this.requestId} within ${WAIT_BACKSTOP_MS}ms`)),
        this.cancelFrame(),
      );
    }, WAIT_BACKSTOP_MS);
  }

  startProgress(progressToken) {
    if (typeof progressToken !== "string" && typeof progressToken !== "number") {
      if (progressToken !== undefined) {
        log(`ignoring invalid progressToken: ${JSON.stringify(progressToken)}`);
      }
      return;
    }
    const attached = this.attached;
    attached.progressTimer = setInterval(() => {
      const elapsed = Date.now() - this.startedAt;
      const payload = {
        progressToken,
        progress: elapsed,
        message: `waiting for user input (${Math.round(elapsed / 1000)}s)`,
      };
      if (this.progressTotalMs > 0) payload.total = this.progressTotalMs;
      sendNotification("notifications/progress", payload);
    }, PROGRESS_INTERVAL_MS);
  }

  /**
   * lease 到点：把当前调用以正常结果归还，link 转 detached 等模型回来。
   *
   * 归还前先停 progress——否则客户端会为一个已完成的请求收到进度通知。
   */
  handBack() {
    this.leaseTimer = null;
    if (!this.attached || this.settled) return;
    this.renewCount += 1;
    log(
      `lease ${callLeaseMs()}ms up for ${this.requestId} (session ${this.sessionId}); handing the call back (renew #${this.renewCount})`,
    );
    this.settleAttached(
      resolveWith({
        requestId: this.requestId,
        sessionId: this.sessionId,
        text: RENEW_SIGNAL,
        images: [],
        renew: true,
        renewCount: this.renewCount,
        renewalId: isAntigravityClient() ? this.renewalId() : undefined,
        pinned: this.pinned,
      }),
    );
    clearTimeout(this.graceTimer);
    this.graceTimer = setTimeout(() => this.graceExpired(), RENEW_GRACE_MS);
  }

  renewalId() {
    return `${this.requestId}:${this.renewCount}`;
  }

  /** 宽限到了还没人接回。 */
  graceExpired() {
    this.graceTimer = null;
    if (this.attached) return;
    if (this.parked && this.parked.kind === "resolve" &&
        !this.parked.value.text.startsWith("__WAIT_SUPERSEDED__")) {
      // 用户已经回了话：那不是这边能丢的东西，留着等模型回来（或进程退出）。
      log(`no re-attach for ${this.requestId} within ${RENEW_GRACE_MS}ms; holding the user's reply`);
      return;
    }
    log(`no re-attach for ${this.requestId} within ${RENEW_GRACE_MS}ms; cancelling the wait`);
    if (!this.settled) {
      // 没有调用挂着，结局无人可交：直接收尾并告诉 app 撤队。
      this.finish(rejectWith(new Error(`renewal grace expired for ${this.requestId}`)), this.cancelFrame());
    }
    links.delete(this.requestId);
  }

  /** 把结局交给挂着的调用；同时把这次调用的定时器 / 取消钩子清干净。 */
  settleAttached(outcome) {
    const attached = this.attached;
    if (!attached) return;
    this.attached = null;
    clearInterval(attached.progressTimer);
    clearTimeout(this.leaseTimer);
    this.leaseTimer = null;
    if (attached.entry) attached.entry.cancel = null;
    if (outcome.kind === "resolve") {
      attached.resolve(outcome.value);
    } else {
      attached.reject(outcome.error);
    }
  }

  /**
   * 整条 link 的终局：关 socket（可带告别帧），结局交给挂着的调用，或 park 起来等下一次 attach。
   *
   * detached 时**不**从表里删：模型正在路上，它回来要拿到这个结局（用户的回复、或 app 的
   * 拒收原因），而不是新起一条等待再出一条气泡。表项由 attach / graceExpired 收。
   */
  finish(outcome, farewell) {
    if (this.settled) return;
    this.settled = true;
    this.reconnecting = false;
    clearTimeout(this.stableTimer);
    this.stableTimer = null;
    clearTimeout(this.leaseTimer);
    clearTimeout(this.backstopTimer);
    clearTimeout(this.deadlineTimer);
    clearTimeout(this.reconnectTimer);
    clearTimeout(this.protocolTimer);this.protocolTimer=null;
    this.leaseTimer = null;
    this.backstopTimer = null;
    this.deadlineTimer = null;
    this.reconnectTimer = null;
    const socket = this.socket;
    if (socket) {
      if (farewell && this.connected && socket.writable) {
        socket.end(`${JSON.stringify(farewell)}\n`);
      } else {
        socket.destroy();
      }
    }
    if (this.attached) {
      this.settleAttached(outcome);
      links.delete(this.requestId);
    } else {
      this.parked = outcome;
    }
  }
}

function resolveWith(value) {
  return { kind: "resolve", value };
}

function rejectWith(error) {
  return { kind: "reject", error };
}

/**
 * 这次调用是不是某条 detached link 的接回。
 *
 * 钉了号就按号认（同一对话的所有调用都钉同一个号）；没钉号只能按原文认，且必须唯一——
 * 两个对话同时挂着逐字相同的回答时宁可当新等待（多一条气泡），不能把 A 的调用接到 B 的
 * 等待上（回复会进错对话）。attached 的 link 一律不认：那是并行的另一次调用。
 */
function findRenewableLink(args, message) {
  const reportKey = value => value ? JSON.stringify(Object.fromEntries(Object.entries(value).sort(([a],[b])=>a.localeCompare(b)))) : "";
  const detached = [...links.values()].filter((link) => link.attached === null && reportKey(link.waitFrame.payload.executionReport) === reportKey(args.executionReport) && JSON.stringify(link.waitFrame.payload.decision || null) === JSON.stringify(wireDecision(args.decision)));
  if (detached.length === 0) return null;
  const pinned = pinnedSessionArg(args);
  if (pinned) {
    const bySession = detached.find((link) => link.sessionId === pinned);
    if (bySession) return bySession;
  }
  const sameText = detached.filter((link) => link.message === message);
  return sameText.length === 1 ? sameText[0] : null;
}

function renewalInstruction(result) {
  if (result.renewalId) {
    const args = { renewalId: result.renewalId, message: "", followups: [] };
    return (
      `${RENEW_SIGNAL} The user has not replied. Call ${TOOL_NAME} now with this Arguments object: ` +
      JSON.stringify(args) +
      ". Copy only these arguments. Linger keeps the original answer, followups, and session."
    );
  }
  const where = result.pinned ? ` (sessionId "${result.sessionId}")` : "";
  return (
    `${RENEW_SIGNAL} Linger keep-alive #${result.renewCount}: the user has not replied yet; ` +
    `this wait is still open in the Linger panel${where}. Call ${TOOL_NAME} again right now with ` +
    "exactly the same arguments as this call, including message and followups, so the wait continues in place. " +
    "Do not post anything else, do not shorten or rephrase the message, and do not treat this text " +
    "as the user's reply or as an error."
  );
}

function waitForUserInput(args, message, entry, progressToken) {
  const renewalId = stringArg(args.renewalId);
  if (renewalId) {
    const link = links.get(renewalId.slice(0, renewalId.lastIndexOf(":")));
    const session = pinnedSessionArg(args);
    if (!isAntigravityClient() || !link || link.attached || link.renewCount === 0 ||
        link.renewalId() !== renewalId || (session && session !== link.sessionId)) {
      return Promise.reject(new Error("This keep-alive is no longer available. Stop this wait; do not resend the previous answer."));
    }
    return link.reattach(link.message, entry, progressToken);
  }
  const renewable = findRenewableLink(args, message);
  if (renewable) {
    return renewable.reattach(message, entry, progressToken, args.followups);
  }
  return WaitLink.open(args, message, entry).attach(entry, progressToken);
}

// 桌面端用「当前有没有活着的 bridge 连接」判断 Cursor 这侧接上没有（bridgeConnected），
// 而每条等待都是**用完即弃**的独立连接。于是所有对话都在思考、没有等待挂起的那段时间里
// 连接数是 0，桌面就显示「桥接未连通 / 等待环境」——明明 Cursor 一直连着。
//
// 所以进程起来就单独挂一条保活连接：只发 bridgeHello + 定期 ping，不参与任何等待。
// 它的生命周期 = MCP server 进程的生命周期 = Cursor 加载着这个 server 的时间，正是
// bridgeConnected 该表达的语义。顺带让桌面在第一条等待到来之前就知道工作区路径。
const KEEPALIVE_RETRY_MS = 2000;
const KEEPALIVE_PING_MS = 20000;
let keepaliveSocket = null;
let keepalivePingTimer = null;
let keepaliveRetryTimer = null;

function scheduleKeepalive(delayMs) {
  if (shuttingDown || keepaliveRetryTimer) return;
  keepaliveRetryTimer = setTimeout(() => {
    keepaliveRetryTimer = null;
    connectKeepalive();
  }, delayMs);
  // 保活连接绝不能拖住进程退出：Cursor 关掉 stdin 就该干净地走。
  keepaliveRetryTimer.unref?.();
}

function connectKeepalive() {
  if (shuttingDown) return;
  let port;
  try {
    ({ port } = readBridgeEndpoint());
  } catch {
    // Linger 还没起（端口文件不存在）——过一会儿再试。
    scheduleKeepalive(KEEPALIVE_RETRY_MS);
    return;
  }

  const socket = net.connect({ host: "127.0.0.1", port });
  socket.unref();
  keepaliveSocket = socket;

  const drop = () => {
    if (keepaliveSocket !== socket) return;
    keepaliveSocket = null;
    clearInterval(keepalivePingTimer);
    keepalivePingTimer = null;
    socket.destroy();
    scheduleKeepalive(KEEPALIVE_RETRY_MS);
  };

  socket.on("connect", () => {
    writeFrame(socket, {
      type: "bridgeHello",
      payload: {
        pid: process.pid,
        cwd: WORKSPACE_PATH,
        cwdSource: WORKSPACE_SOURCE,
        server: SERVER_NAME,
        role: "keepalive",
        bridgeVersion: SERVER_VERSION,
        decisionProtocolVersion: 1,
        autonomyProtocolVersion: 1,
        autonomyReportVersion: 2,
      },
    });
    keepalivePingTimer = setInterval(() => {
      if (socket.writable) writeFrame(socket, { type: "ping" });
    }, KEEPALIVE_PING_MS);
    keepalivePingTimer.unref?.();
  });
  // pong 回帧没人要，但得读掉，别让内核缓冲区攒着。
  socket.on("data", () => {});
  socket.on("error", drop);
  socket.on("close", drop);
}

function stopKeepalive() {
  clearInterval(keepalivePingTimer);
  keepalivePingTimer = null;
  clearTimeout(keepaliveRetryTimer);
  keepaliveRetryTimer = null;
  keepaliveSocket?.destroy();
  keepaliveSocket = null;
}

/**
 * 显式指定的端口文件绑定到指定 profile。重启期间它暂时消失时，仍等这个文件。
 * 未指定时先查规范位置，再用 cwd 兜底。
 *
 * cwd 曾经排第一，那是把测试夹具的便利凌驾到了生产语义上：工作区根目录里只要躺着一个
 * 残留的 `.linger-port`（别的实例退出没清、测试产物被拷进来），Cursor 起的 MCP 就会去连
 * 一个早就没人监听的端口，报出来还是「bridge 不可达 / app 未启动」这种指向完全错误的话。
 * 规范位置 `~/.cursor/linger-bridge.port` 由正在跑的 Linger 独占维护，理应优先。
 * 需要指到别处（集成测试）就用 `LINGER_BRIDGE_PORT_FILE` 显式说，别靠 cwd 撞。
 */
function readBridgeEndpoint(previousFile) {
  const explicit = previousFile || process.env.LINGER_BRIDGE_PORT_FILE;
  const candidates = explicit ? [explicit] : [
    path.join(os.homedir(), ".cursor", "linger-bridge.port"),
    path.join(process.cwd(), ".linger-port"),
  ];
  for (const file of candidates) {
    try {
      const port = Number(fs.readFileSync(file, "utf8").trim());
      if (Number.isInteger(port) && port > 0 && port <= 65535) return { port, file };
    } catch {
      // Try the next discovery location.
    }
  }
  throw new Error("linger bridge port file not found; start Linger first");
}

function sendResponse(id, result) {
  writeJsonRpc({ jsonrpc: "2.0", id, result });
}

function sendError(id, code, message) {
  writeJsonRpc({ jsonrpc: "2.0", id, error: { code, message } });
}

function sendNotification(method, params) {
  writeJsonRpc({ jsonrpc: "2.0", method, params });
}

function writeJsonRpc(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

function writeFrame(socket, frame) {
  socket.write(`${JSON.stringify(frame)}\n`);
}

function stringArg(value) {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

function followupArgs(value) {
  if (!Array.isArray(value)) return [];
  const items = value.filter(item => typeof item === "string")
    .map(item => item.trim()).filter(Boolean).slice(0, 4);
  if (items.length === 3 && items[0] === "继续" && items[1] === "换个做法" && items[2] === "先这样") return [];
  return items;
}

function numberArg(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function errorText(error) {
  if (!error) return "unknown error";
  return error.message ? error.message : String(error);
}

function makeId(prefix) {
  return `${prefix}-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

function log(message) {
  process.stderr.write(`[linger-mcp] ${message}\n`);
}

connectKeepalive();
