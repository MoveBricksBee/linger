'use strict';

const vscode = require('vscode');
const crypto = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');

const MAX_MESSAGE = 128 * 1024 * 1024;

function canonical(directory) {
  const resolved = fs.realpathSync.native(directory);
  return process.platform === 'win32' ? resolved.toLowerCase() : resolved;
}

async function endpoint(workspace) {
  const rows = await vscode.commands.executeCommand('kiro.agentRegistry.getAgentEndpoints');
  const matches = (Array.isArray(rows) ? rows : []).filter(row =>
    Number.isInteger(row.port) && row.port > 0 && row.port <= 65535 &&
    typeof row.token === 'string' && row.token.length > 0 &&
    row.folders?.length === 1 && canonical(row.folders[0].path) === workspace);
  if (matches.length !== 1) throw Error('无法唯一确认当前 Kiro IDE 项目的连接');
  return matches[0];
}

async function account() {
  const accounts = await vscode.authentication.getAccounts('kiro');
  if (accounts.length !== 1) return null;
  const result = await vscode.commands.executeCommand('kiro.usageLimits.getUsageLimits');
  const user = result?.data?.userInfo;
  const principal = user?.userId || user?.email?.toLowerCase();
  if (typeof principal !== 'string' || !principal) return null;
  return crypto.createHash('sha256')
    .update(JSON.stringify([accounts[0].label, principal, result.data.profileArn || null])).digest('hex');
}

function attach(socket, workspace, secret) {
  let input = Buffer.alloc(0);
  let ws;
  let authenticated = false;
  let queue = Promise.resolve();
  const send = value => socket.write(JSON.stringify(value) + '\n');
  socket.setTimeout(10000, () => socket.destroy());
  socket.on('error', () => {});
  socket.on('close', () => ws?.close());
  socket.on('data', chunk => {
    input = Buffer.concat([input, chunk]);
    if (input.length > (authenticated ? MAX_MESSAGE : 1024)) return socket.destroy();
    let eol;
    while ((eol = input.indexOf(10)) >= 0) {
      const message = input.subarray(0, eol).toString('utf8');
      input = input.subarray(eol + 1);
      if (!authenticated) {
        const candidate = Buffer.from(message, 'utf8');
        if (candidate.length !== secret.length || !crypto.timingSafeEqual(candidate, secret)) {
          return socket.destroy();
        }
        authenticated = true;
        queue = endpoint(workspace).then(target => new Promise((resolve, reject) => {
          if (socket.destroyed) return reject(Error('Linger 已断开'));
          const url = new URL('ws://127.0.0.1:' + target.port);
          url.searchParams.set('token', target.token);
          ws = new WebSocket(url);
          ws.addEventListener('open', () => {
            socket.setTimeout(0);
            send({ ready: true });
            resolve();
          }, { once: true });
          ws.addEventListener('error', () => reject(Error('Kiro IDE 连接失败')), { once: true });
          ws.addEventListener('close', () => socket.end(), { once: true });
          ws.addEventListener('message', ({ data }) => {
            if (typeof data !== 'string' || Buffer.byteLength(data) > MAX_MESSAGE) return socket.destroy();
            socket.write(data + '\n');
          });
        }));
      } else {
        queue = queue.then(async () => {
          const request = JSON.parse(message);
          if (request.method === 'linger/kiro/identity') {
            let identity = null;
            try { identity = await account(); } catch {}
            send({ jsonrpc: '2.0', id: request.id, result: { identity } });
            return;
          }
          ws.send(message);
        });
      }
      queue.catch(() => socket.destroy());
    }
  });
}

exports.activate = async context => {
  const root = process.env.LINGER_KIRO_IDE_BRIDGE_ROOT;
  const folders = vscode.workspace.workspaceFolders;
  if (!root || !path.isAbsolute(root) || folders?.length !== 1 ||
      folders[0].uri.scheme !== 'file' || vscode.env.remoteName) return;
  const workspace = canonical(folders[0].uri.fsPath);
  const file = path.join(root, crypto.createHash('sha256').update(workspace).digest('hex') + '.json');
  const secret = Buffer.from(crypto.randomBytes(32).toString('hex'));
  const server = net.createServer(socket => attach(socket, workspace, secret));
  const sockets = new Set();
  server.on('connection', socket => {
    sockets.add(socket);
    socket.once('close', () => sockets.delete(socket));
  });
  context.subscriptions.push(vscode.authentication.onDidChangeSessions(event => {
    if (event.provider.id === 'kiro') for (const socket of sockets) socket.destroy();
  }));
  context.subscriptions.push(vscode.workspace.onDidChangeWorkspaceFolders(() => {
    for (const socket of sockets) socket.destroy();
  }));
  context.subscriptions.push({ dispose() {
    server.close();
    for (const socket of sockets) socket.destroy();
    try {
      if (JSON.parse(fs.readFileSync(file, 'utf8')).secret === secret.toString()) fs.unlinkSync(file);
    } catch {}
  } });
  await vscode.extensions.getExtension('kiro.kiroAgent')?.activate();
  await vscode.commands.executeCommand('kiroAgent.agent.ensureStarted');
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const temporary = file + '.' + process.pid;
  fs.writeFileSync(temporary, JSON.stringify({ workspace, secret: secret.toString(), port: server.address().port }), { mode: 0o600 });
  fs.renameSync(temporary, file);
};
