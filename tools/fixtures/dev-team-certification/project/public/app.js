'use strict';
const form = document.getElementById('create-task');
const titleInput = document.getElementById('title');
const list = document.getElementById('tasks');
const message = document.getElementById('message');
async function api(url, options) {
  const response = await fetch(url, options);
  const value = await response.json();
  if (!response.ok) throw new Error(value.error || '请求失败');
  return value;
}
async function refresh() {
  const { tasks } = await api('/api/tasks');
  list.replaceChildren();
  if (!tasks.length) {
    const empty = document.createElement('li');
    empty.className = 'empty';
    empty.textContent = '还没有任务。';
    list.append(empty);
  }
  for (const task of tasks) {
    const item = document.createElement('li');
    const label = document.createElement('label');
    const check = document.createElement('input');
    const title = document.createElement('span');
    check.type = 'checkbox';
    check.checked = task.done;
    title.textContent = task.title;
    if (task.done) title.className = 'done';
    check.addEventListener('change', async () => {
      check.disabled = true;
      try {
        await api('/api/tasks/' + encodeURIComponent(task.id), {
          method: 'PATCH', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ done: check.checked })
        });
        await refresh();
      } catch (error) { check.checked = task.done; check.disabled = false; message.textContent = error.message; }
    });
    label.append(check, title);
    item.append(label);
    list.append(item);
  }
}
form.addEventListener('submit', async event => {
  event.preventDefault();
  const submit = form.querySelector('button');
  submit.disabled = true;
  message.textContent = '';
  try {
    await api('/api/tasks', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ title: titleInput.value }) });
    titleInput.value = '';
    await refresh();
    titleInput.focus();
  } catch (error) { message.textContent = error.message; }
  finally { submit.disabled = false; }
});
refresh().catch(error => { message.textContent = error.message; });
