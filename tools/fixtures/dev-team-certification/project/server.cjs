'use strict';

const http = require('node:http');
const fs = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');

function fail(status, message) { return Object.assign(new Error(message), { status }); }
function send(response, status, value) {
  response.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
  response.end(JSON.stringify(value));
}
async function readBody(request) {
  let size = 0;
  const chunks = [];
  for await (const chunk of request) {
    size += chunk.length;
    if (size > 8192) throw fail(413, 'body_too_large');
    chunks.push(chunk);
  }
  let value;
  try { value = JSON.parse(Buffer.concat(chunks).toString('utf8')); }
  catch { throw fail(400, 'invalid_json'); }
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw fail(400, 'invalid_body');
  return value;
}

async function createServer(dataDir) {
  await fs.mkdir(dataDir, { recursive: true });
  const dataFile = path.join(dataDir, 'tasks.json');
  let tasks = [];
  try {
    tasks = JSON.parse(await fs.readFile(dataFile, 'utf8'));
    if (!Array.isArray(tasks)) throw new Error('invalid_saved_tasks');
  } catch (error) { if (error.code !== 'ENOENT') throw error; }
  let pending = Promise.resolve();
  function mutate(change) {
    const work = pending.then(async () => {
      const next = structuredClone(tasks);
      const result = change(next);
      const temporary = path.join(dataDir, 'tasks-' + randomUUID() + '.tmp');
      try {
        await fs.writeFile(temporary, JSON.stringify(next, null, 2) + '\n', { flag: 'wx' });
        await fs.rename(temporary, dataFile);
      } catch (error) {
        await fs.rm(temporary, { force: true }).catch(() => {});
        throw error;
      }
      tasks = next;
      return result;
    });
    pending = work.catch(() => {});
    return work;
  }
  const staticFiles = new Map([
    ['/', ['index.html', 'text/html; charset=utf-8']],
    ['/app.js', ['app.js', 'text/javascript; charset=utf-8']],
    ['/style.css', ['style.css', 'text/css; charset=utf-8']]
  ]);
  return http.createServer(async (request, response) => {
    try {
      const url = new URL(request.url, 'http://127.0.0.1');
      if (request.method === 'GET' && staticFiles.has(url.pathname)) {
        const [name, type] = staticFiles.get(url.pathname);
        const body = await fs.readFile(path.join(__dirname, 'public', name));
        response.writeHead(200, { 'content-type': type, 'cache-control': 'no-store' });
        response.end(body);
        return;
      }
      if (request.method === 'GET' && url.pathname === '/health') return send(response, 200, { status: 'ok' });
      if (request.method === 'GET' && url.pathname === '/api/tasks') return send(response, 200, { tasks });
      if (request.method === 'POST' && url.pathname === '/api/tasks') {
        const body = await readBody(request);
        if (typeof body.title !== 'string' || !body.title.trim() || body.title.trim().length > 120) {
          throw fail(400, 'invalid_title');
        }
        const task = await mutate(next => {
          const item = { id: randomUUID(), title: body.title.trim(), done: false, createdAt: new Date().toISOString() };
          next.push(item);
          return item;
        });
        return send(response, 201, { task });
      }
      const taskRoute = /^\/api\/tasks\/([^/]+)$/.exec(url.pathname);
      if (request.method === 'PATCH' && taskRoute) {
        const body = await readBody(request);
        if (typeof body.done !== 'boolean') throw fail(400, 'invalid_done');
        const task = await mutate(next => {
          const item = next.find(candidate => candidate.id === taskRoute[1]);
          if (!item) throw fail(404, 'task_not_found');
          item.done = body.done;
          return item;
        });
        return send(response, 200, { task });
      }
      return send(response, 404, { error: 'not_found' });
    } catch (error) {
      if (!response.headersSent) send(response, error.status || 500, { error: error.status ? error.message : 'internal_error' });
      else response.destroy();
    }
  });
}

async function main() {
  const args = process.argv.slice(2);
  let port = 0;
  let dataDir = path.join(__dirname, '.data');
  for (let index = 0; index < args.length; index += 2) {
    if (args[index] === '--port') port = Number(args[index + 1]);
    else if (args[index] === '--data-dir' && args[index + 1]) dataDir = path.resolve(args[index + 1]);
    else throw new Error('unknown_or_incomplete_argument');
  }
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('invalid_port');
  const server = await createServer(dataDir);
  server.listen(port, '127.0.0.1', () => {
    process.stdout.write('TASK_BOARD_READY ' + JSON.stringify({ port: server.address().port }) + '\n');
  });
  server.on('error', error => { console.error(error.message); process.exitCode = 1; });
  process.on('SIGTERM', () => server.close(() => process.exit(0)));
  process.on('SIGINT', () => server.close(() => process.exit(0)));
}

if (require.main === module) main().catch(error => { console.error(error.message); process.exitCode = 1; });
