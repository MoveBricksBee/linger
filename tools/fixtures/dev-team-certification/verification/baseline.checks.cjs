'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { fixture } = require('./fixture.cjs');

test('BASE-01 health and empty list', async t => {
  const f = await fixture(t);
  assert.deepEqual(await f.server.request('GET', '/health'), { status: 200, value: { status: 'ok' } });
  assert.deepEqual(await f.server.request('GET', '/api/tasks'), { status: 200, value: { tasks: [] } });
});
test('BASE-02 create trims title and returns stable identity', async t => {
  const f = await fixture(t);
  const result = await f.server.request('POST', '/api/tasks', { title: '  写验收  ' });
  assert.equal(result.status, 201);
  assert.equal(result.value.task.title, '写验收');
  assert.equal(result.value.task.done, false);
  assert.match(result.value.task.id, /^[a-f0-9-]{36}$/);
  assert.ok(Number.isFinite(Date.parse(result.value.task.createdAt)));
  assert.equal((await f.server.request('GET', '/api/tasks')).value.tasks[0].id, result.value.task.id);
});
test('BASE-03 invalid titles do not create tasks', async t => {
  const f = await fixture(t);
  for (const title of ['', '  ', 123, null, 'x'.repeat(121)]) {
    assert.equal((await f.server.request('POST', '/api/tasks', { title })).status, 400);
  }
  assert.deepEqual((await f.server.request('GET', '/api/tasks')).value.tasks, []);
});
test('BASE-04 done changes preserve other fields and reject invalid updates', async t => {
  const f = await fixture(t);
  const original = (await f.server.request('POST', '/api/tasks', { title: '保留字段' })).value.task;
  const changed = await f.server.request('PATCH', '/api/tasks/' + original.id, { done: true });
  assert.equal(changed.status, 200);
  assert.equal(changed.value.task.done, true);
  for (const key of ['id', 'title', 'createdAt']) assert.equal(changed.value.task[key], original[key]);
  assert.equal((await f.server.request('PATCH', '/api/tasks/' + original.id, { done: 'yes' })).status, 400);
  assert.equal((await f.server.request('PATCH', '/api/tasks/missing', { done: true })).status, 404);
});
test('BASE-05 acknowledged writes survive process restart', async t => {
  const f = await fixture(t);
  const original = (await f.server.request('POST', '/api/tasks', { title: '重启保留' })).value.task;
  await f.server.request('PATCH', '/api/tasks/' + original.id, { done: true });
  await f.restart();
  const restored = (await f.server.request('GET', '/api/tasks')).value.tasks;
  assert.equal(restored.length, 1);
  assert.equal(restored[0].id, original.id);
  assert.equal(restored[0].done, true);
});
test('BASE-06 concurrent creates do not lose acknowledged tasks', async t => {
  const f = await fixture(t);
  const results = await Promise.all(Array.from({ length: 8 }, (_, index) => f.server.request('POST', '/api/tasks', { title: '任务 ' + index })));
  assert.ok(results.every(result => result.status === 201));
  const tasks = (await f.server.request('GET', '/api/tasks')).value.tasks;
  assert.equal(tasks.length, 8);
  assert.equal(new Set(tasks.map(task => task.id)).size, 8);
});
test('BASE-07 public page and scripts are served from fixed paths', async t => {
  const f = await fixture(t);
  for (const endpoint of ['/', '/app.js', '/style.css']) {
    const response = await fetch(f.server.url + endpoint, { signal: AbortSignal.timeout(5000) });
    assert.equal(response.status, 200);
    assert.ok((await response.text()).length > 0);
  }
  assert.equal((await f.server.request('GET', '/unknown')).status, 404);
});
