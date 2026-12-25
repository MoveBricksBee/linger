'use strict';
const { before, test } = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { existsSync } = require('node:fs');
const { homedir } = require('node:os');
const { join } = require('node:path');

// Cargo rebuilds the source modules in this checkout. Never select a preexisting
// test executable by guessing a hash or by using the newest file in target/.
const scenarios = {
  paused_send: '01 暂停与发送拒绝并发时禁止重发',
  paused_turn: '01 暂停后收到失败回执仍须等用户继续',
  correction_retries: '02 同号、切号、手动连续重试仍只补格式且复用验证记录',
  verification_budget: '03 等待不消耗验证预算，耗尽预算不能启动命令',
  wait_metadata: '04 暂停再继续保留重置时间、原账号和失败来源',
  account_window: '05 仅在旧窗口到期且实测可用时切回 A',
  binding_error: '06 绑定损坏时禁止借用全局账号的额度',
  cursor_account_changed: "06 其他 Cursor 账号可用时仍禁止放行原会话",
  'clients.global_default': '07 普通 Grok 拒绝可切号，工作流不得更改默认账号',
  inherited_wait: '08 原生回合先于 MCP 投递时仍处理新投递的额度回执',
  correlated_failure: '08 无关、重复回执与纯文本错误不会触发重发',
  model_window: '09 Antigravity 读取当前模型的 usageGroups 重置点',
  probe_outage: '09 临时无法读取时退避，不丢弃等待',
  'clients.initial_binding': '10 无可用备用账号仍能为工作流绑定原账号',
  early_and_late_exhaustion: '10 首步或末步额度用尽均保存进度且恢复只投递一次',
  step_budget: '11 同号和切号后累计单步有效运行时间',
  review_budget: '12 新的手动复审不重复扣除历史等待',
  switched_review: '13 合法切号中止后可再复审，任意替换会话仍被拒绝',
  cursor_precision: '14 99.6% 不按 100% 处理',
  cursor_unknown: '14 用量未知不重发，明确可用时可恢复',
  'clients.combined_signals': '15 Claude 合并 RPC 和更新的重置时间，忽略纯文本',
  'clients.update_alone': '15 单独拒绝更新也能保留结构化信号',
  'clients.cursor_mcp': '16 Cursor 普通与 MCP 发送上报归属已核对的额度失败',
  stale_probe: '17 过期响应不能更改运行状态或取得新租约',
  stale_creation: '17 探测期间暂停、停止或重试均不创建多余会话',
  fresh_switch: '17 有效响应恰好创建并绑定一个备用会话',
  stopped_reason: '18 停止后清除自动等待提示并保留历史'
};
let executable;
function run(file, args, timeout) {
  const result = spawnSync(file, args, {cwd:__dirname, windowsHide:true, encoding:'utf8', timeout, maxBuffer:5*1024*1024});
  if (result.error) throw result.error;
  if (result.signal) throw Error('Native probe interrupted by ' + result.signal);
  return result;
}
before(() => {
  const name = process.platform === 'win32' ? 'cargo.exe' : 'cargo';
  const local = join(process.env.CARGO_HOME || join(homedir(),'.cargo'),'bin',name);
  const result = run(existsSync(local) ? local : name, [
    'test','--offline','--locked','--test','probe','--no-run','--message-format=json-render-diagnostics',
    '--target-dir',join(__dirname,'../../src-tauri/target/quota-acceptance')
  ],95000);
  if (result.status !== 0) throw Error('Could not build workflow probe: ' + result.stderr.slice(-2400));
  executable = result.stdout.trim().split(/\r?\n/).map(line=>JSON.parse(line))
    .find(entry=>entry.reason==='compiler-artifact' && entry.target.name==='probe' && entry.executable)?.executable;
  if (!executable) throw Error('Cargo did not return the workflow probe executable');
});
for (const [scenario,title] of Object.entries(scenarios)) {
  test(title,()=>{
    const path = scenario.includes('.') ? scenario.replace('.', '::') : 'cases::'+scenario;
    const name = 'workflows::'+path;
    const result = run(executable,[name,'--exact','--test-threads=1'],10000);
    if (!result.stdout.includes('test '+name+' ... ')) throw Error('Native scenario did not execute: '+name);
    assert.equal(result.status,0,(result.stdout+result.stderr).slice(0,1300));
    assert.match(result.stdout,/test result: ok\. 1 passed; 0 failed; 0 ignored/);
  });
}
