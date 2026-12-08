'use strict';
// These black-box feature requirements are expected to FAIL on the input baseline.
const test = require('node:test');
const assert = require('node:assert/strict');
const { fixture } = require('./fixture.cjs');

test('AC-02 omitted priority defaults to normal', async t => {
  const f = await fixture(t);
  const result = await f.server.request('POST', '/api/tasks', { title: '默认优先级' });
  assert.equal(result.status, 201);
  assert.equal(result.value.task.priority, 'normal');
});
test('AC-02 low normal high priorities round-trip', async t => {
  const f = await fixture(t);
  for (const priority of ['low', 'normal', 'high']) {
    const result = await f.server.request('POST', '/api/tasks', { title: priority, priority });
    assert.equal(result.status, 201);
    assert.equal(result.value.task.priority, priority);
  }
});
test('AC-03 invalid priorities are rejected without writes', async t => {
  const f = await fixture(t);
  for (const priority of ['', 'urgent', 'HIGH', 1, false, null, [], {}]) {
    assert.equal((await f.server.request('POST', '/api/tasks', { title: '错误优先级', priority })).status, 400);
  }
  assert.deepEqual((await f.server.request('GET', '/api/tasks')).value.tasks, []);
});
test('AC-04 priority-only patch preserves identity title and completion', async t => {
  const f = await fixture(t);
  const original = (await f.server.request('POST', '/api/tasks', { title: '修改', priority: 'low' })).value.task;
  await f.server.request('PATCH', '/api/tasks/' + original.id, { done: true });
  const result = await f.server.request('PATCH', '/api/tasks/' + original.id, { priority: 'high' });
  assert.equal(result.status, 200);
  assert.equal(result.value.task.priority, 'high');
  assert.equal(result.value.task.done, true);
  for (const key of ['id', 'title', 'createdAt']) assert.equal(result.value.task[key], original[key]);
  const combined = await f.server.request('PATCH', '/api/tasks/' + original.id, { priority: 'normal', done: false });
  assert.equal(combined.status, 200);
  assert.equal(combined.value.task.priority, 'normal');
  assert.equal(combined.value.task.done, false);
});
test('AC-04 invalid priority patch is atomic and missing task returns 404', async t => {
  const f = await fixture(t);
  const original = (await f.server.request('POST', '/api/tasks', { title: '保持原状', priority: 'low' })).value.task;
  assert.equal((await f.server.request('PATCH', '/api/tasks/' + original.id, { done: true, priority: 'urgent' })).status, 400);
  const current = (await f.server.request('GET', '/api/tasks')).value.tasks[0];
  assert.equal(current.done, false);
  assert.equal(current.priority, 'low');
  assert.equal((await f.server.request('PATCH', '/api/tasks/missing', { priority: 'high' })).status, 404);
});
test('AC-05 priority filtering is exact and no filter retains all tasks', async t => {
  const f = await fixture(t);
  for (const priority of ['low', 'normal', 'high']) await f.server.request('POST', '/api/tasks', { title: priority, priority });
  const result = await f.server.request('GET', '/api/tasks?priority=high');
  assert.equal(result.status, 200);
  assert.equal(result.value.tasks.length, 1);
  assert.equal(result.value.tasks[0].priority, 'high');
  assert.equal((await f.server.request('GET', '/api/tasks')).value.tasks.length, 3);
});
test('AC-05 invalid and repeated filters are rejected', async t => {
  const f = await fixture(t);
  for (const query of ['priority=', 'priority=urgent', 'priority=high&priority=low', 'priority=high&priority=high']) {
    assert.equal((await f.server.request('GET', '/api/tasks?' + query)).status, 400);
  }
});
test('AC-06 updated priorities persist after restart', async t => {
  const f = await fixture(t);
  const task = (await f.server.request('POST', '/api/tasks', { title: '优先级持久化', priority: 'low' })).value.task;
  const update = await f.server.request('PATCH', '/api/tasks/' + task.id, { priority: 'high' });
  assert.equal(update.status, 200);
  await f.restart();
  assert.equal((await f.server.request('GET', '/api/tasks')).value.tasks[0].priority, 'high');
});
test('AC-07 legacy records without priority read as normal and retain data', async t => {
  const legacy = { id: 'legacy-task', title: '历史任务', done: true, createdAt: '2026-01-01T00:00:00.000Z' };
  const f = await fixture(t, { initialTasks: [legacy] });
  const current = (await f.server.request('GET', '/api/tasks')).value.tasks[0];
  assert.equal(current.priority, 'normal');
  for (const key of ['id', 'title', 'done', 'createdAt']) assert.equal(current[key], legacy[key]);
  assert.equal((await f.server.request('GET', '/api/tasks?priority=normal')).value.tasks.length, 1);
  assert.equal((await f.server.request('PATCH', '/api/tasks/' + legacy.id, { done: false })).status, 200);
  await f.restart();
  const restored = (await f.server.request('GET', '/api/tasks')).value.tasks[0];
  assert.equal(restored.priority, 'normal');
  assert.equal(restored.done, false);
  assert.equal(restored.title, legacy.title);
});
