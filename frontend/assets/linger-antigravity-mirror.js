/* Native Antigravity execution presentation shared by desktop and mobile. */
(function (root) {
  'use strict';

  const native = step => step?.facet?.type === 'antigravity' || /^antigravity-/.test(step?.bubbleId || '');

  const busy = step => {
    if (!step) return false;
    if (step.kind === 'tool') return !['completed', 'error', 'cancelled'].includes(step.status);
    if (step.kind === 'think' || step.kind === 'text') return step.live === true;
    return false;
  };

  function firstLine(text) {
    const line = String(text || '').split(/\r?\n/).find(row => row.trim());
    return line ? line.trim() : '';
  }

  function stepActivity(step) {
    if (!step) return 'tool';
    if (step.facet?.activity) return step.facet.activity;
    if (step.kind === 'think') return 'think';
    if (step.kind === 'text') return 'text';
    if (step.kind === 'user') return 'user';
    if (step.label === 'run_command') return 'command';
    if (step.label === 'read_file' || step.label === 'manage_task') return 'explore';
    if (step.label === 'edit_file' || step.label === 'write_file') return 'edit';
    if (step.label === 'search_web') return 'search';
    if (step.label === 'webview_browser') return 'browser';
    if (step.label === 'invoke_subagent' || step.label === 'send_message') return 'subagent';
    return 'tool';
  }

  function entries(steps) {
    const list = Array.isArray(steps) ? steps.filter(Boolean) : [];
    // Keep only the latest update_steps snapshot within each user turn, matching Antigravity client.
    const latestStepsInTurn = new Map();
    let turnIndex = 0;
    for (let i = 0; i < list.length; i++) {
      if (list[i].kind === 'user') {
        turnIndex++;
        continue;
      }
      if (stepActivity(list[i]) === 'steps') {
        latestStepsInTurn.set(turnIndex, i);
      }
    }

    const result = [];
    let group = null;
    let boundary = 'start';
    let ordinal = 0;
    turnIndex = 0;

    const flush = () => {
      if (group && group.steps.length) {
        result.push(group);
      }
      group = null;
    };

    for (let i = 0; i < list.length; i++) {
      const step = list[i];
      const act = stepActivity(step);
      if (step.kind === 'user') {
        flush();
        turnIndex++;
        result.push({ kind: 'user', step, key: step.bubbleId });
        boundary = step.bubbleId || ('u' + i);
        ordinal = 0;
        continue;
      }
      if (step.kind === 'text') {
        flush();
        result.push({ kind: 'text', step, key: step.bubbleId });
        boundary = step.bubbleId || ('t' + i);
        ordinal = 0;
        continue;
      }
      if (act === 'steps') {
        if (latestStepsInTurn.get(turnIndex) !== i) continue;
        const items = Array.isArray(step.facet?.steps) ? step.facet.steps : [];
        if (!items.length) continue;
        flush();
        result.push({ kind: 'steps', step, items, key: step.bubbleId });
        boundary = step.bubbleId || ('s' + i);
        ordinal = 0;
        continue;
      }
      if (act === 'notice') {
        flush();
        result.push({
          kind: 'notice',
          step,
          noticeKind: step.facet?.noticeKind || 'info',
          title: step.facet?.title || step.detail || step.label || '通知',
          key: step.bubbleId,
        });
        boundary = step.bubbleId || ('n' + i);
        ordinal = 0;
        continue;
      }
      if (!group) {
        group = {
          kind: 'group',
          steps: [],
          key: boundary + ':ag-group:' + ordinal++,
        };
      }
      group.steps.push(step);
    }
    flush();
    return result;
  }

  function groupTitle(entry, hold) {
    const steps = Array.isArray(entry?.steps) ? entry.steps : [];
    const active = !hold && steps.find(busy);
    if (active) {
      const focus = active.facet?.focus || steps.findLast?.(s => s.facet?.focus)?.facet?.focus;
      if (focus) return focus;
      const act = stepActivity(active);
      if (act === 'command') return '正在运行命令…';
      if (act === 'explore') return active.facet?.op === 'read' ? '正在查看文件…' : '正在探索…';
      if (act === 'edit') return '正在修改文件…';
      if (act === 'search') return '正在搜索…';
      if (act === 'browser') return '正在操作浏览器…';
      if (act === 'subagent') return '正在运行子代理…';
      if (act === 'think') return '正在思考…';
      return '正在执行…';
    }

    let hasRead = false;
    let hasTask = false;
    let hasEdit = false;
    let hasCmd = false;
    let hasSearch = false;
    let hasBrowser = false;
    let hasSubagent = false;
    let hasOtherTool = false;
    let hasThink = false;
    let hasError = false;

    for (const step of steps) {
      if (step.status === 'error') hasError = true;
      const act = stepActivity(step);
      if (act === 'think') hasThink = true;
      else if (act === 'command') hasCmd = true;
      else if (act === 'edit') hasEdit = true;
      else if (act === 'explore') {
        if (step.facet?.op === 'read') hasRead = true;
        else hasTask = true;
      } else if (act === 'search') hasSearch = true;
      else if (act === 'browser') hasBrowser = true;
      else if (act === 'subagent') hasSubagent = true;
      else hasOtherTool = true;
    }

    const parts = [];
    if (hasRead && hasEdit) parts.push('查看并修改了文件');
    else if (hasRead) parts.push('查看了文件');
    else if (hasEdit) parts.push('修改了文件');
    if (hasTask && !hasRead && !hasEdit) parts.push('查看了任务状态');
    if (hasSearch) parts.push('搜索了网页');
    if (hasBrowser) parts.push('操作了浏览器');
    if (hasCmd) parts.push('运行了命令');
    if (hasSubagent) parts.push('调用了子代理');
    if (hasOtherTool) parts.push('调用了工具');

    let label = parts.length ? parts.join('，') : hasThink ? '思考过程' : '执行步骤';
    if (hasError) label += ' · 有步骤失败';
    return label;
  }

  function itemLabel(step) {
    const act = stepActivity(step);
    const facet = step?.facet || {};
    if (act === 'think') return '思考';
    if (act === 'command') {
      const base = facet.summary || firstLine(facet.command) || firstLine(step.detail) || '运行命令';
      if (facet.background) return base + '（后台任务）';
      if (typeof facet.exitCode === 'number' && facet.exitCode !== 0) return base + ' · 退出码 ' + facet.exitCode;
      return base;
    }
    if (act === 'explore') {
      if (facet.op === 'read') {
        const path = facet.path || firstLine(step.detail) || '文件';
        return '读取 ' + path + (facet.range ? ' · ' + facet.range : '');
      }
      return facet.summary || firstLine(step.detail) || '检查状态';
    }
    if (act === 'edit') {
      const verb = facet.op === 'write' ? '写入 ' : '修改 ';
      return verb + (facet.path || firstLine(step.detail) || '文件');
    }
    if (act === 'search') return '搜索 ' + (facet.query || firstLine(step.detail));
    if (act === 'browser') return '浏览器 · ' + (facet.summary || firstLine(step.detail));
    if (act === 'subagent') return '子代理 · ' + (facet.summary || firstLine(step.detail));
    if (act === 'notice') return facet.title || firstLine(step.detail) || '通知';
    return facet.summary || step.label || '工具';
  }

  function turnDurationLabel(steps) {
    const list = Array.isArray(steps) ? steps : [];
    let min = Infinity;
    let max = 0;
    for (const step of list) {
      const ts = Number(step?._ts) || Date.parse(step?.createdAt || '') || 0;
      if (ts > 0) {
        if (ts < min) min = ts;
        if (ts > max) max = ts;
      }
    }
    if (!Number.isFinite(min) || max <= min) return '';
    const secs = Math.round((max - min) / 1000);
    if (secs < 1) return '';
    if (secs < 60) return '用时 ' + secs + 's';
    const mins = Math.floor(secs / 60);
    const rem = secs % 60;
    return rem > 0 ? '用时 ' + mins + 'm ' + rem + 's' : '用时 ' + mins + 'm';
  }

  root.lingerAntigravityMirror = {
    native,
    busy,
    stepActivity,
    entries,
    groupTitle,
    itemLabel,
    turnDurationLabel,
  };
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = root.lingerAntigravityMirror;
  }
})(typeof globalThis !== 'undefined' ? globalThis : window);
