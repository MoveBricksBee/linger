// 「回复提醒音」前端接线的静态计数闸：改完 chunk 跑一遍，计数对不上就是有地方漏接。
// 形状照 mobile-wiring-check.cjs；方案见 docs/plans/2026-09-07-pc-reply-sound.md §3.2–3.3。
'use strict';
const fs = require('fs');
const path = require('path');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const count = (src, needle) => src.split(needle).length - 1;

const bridge = read('frontend/assets/tauriBridge-BTqWWwpF.js');
const modal = read('frontend/assets/SettingsModal-BoaCs-wE.js');

// `lingerReplySoundPath` 是 `lingerReplySoundPathRef` 的前缀，数 ref 本体时要把渲染侧那份减掉。
const own = (name) => count(modal, name) - count(modal, name + 'Ref');

const checks = [
  // tauriBridge：函数定义 1 + 导出 1
  ['tauriBridge lingerPickReplySoundFile', count(bridge, 'lingerPickReplySoundFile'), 2],
  ['tauriBridge lingerPlayReplySound', count(bridge, 'lingerPlayReplySound'), 2],
  ['tauriBridge invoke pick_reply_sound_file', count(bridge, '"pick_reply_sound_file"'), 1],
  ['tauriBridge invoke play_reply_sound', count(bridge, '"play_reply_sound"'), 1],

  // SettingsModal 只在两处真的调后端：试听 1、选文件 1
  ['SettingsModal 调用 lingerPlayReplySound(', count(modal, 'lingerPlayReplySound('), 1],
  ['SettingsModal 调用 lingerPickReplySoundFile(', count(modal, 'lingerPickReplySoundFile('), 1],

  // ref 本体：声明 1 + 种子 1 + 返回表 1 + handleSave 1
  ['SettingsModal lingerReplySoundEnabled', own('lingerReplySoundEnabled'), 4],
  // path：上面 4 + 试听读 1 + 选到写 1 + 恢复默认写 1
  ['SettingsModal lingerReplySoundPath', own('lingerReplySoundPath'), 7],
  // statusText：声明 1 + 种子 1 + 返回表 1 + 试听里 3 + 选文件失败 1 + 恢复默认 1
  ['SettingsModal lingerReplySoundStatusText', own('lingerReplySoundStatusText'), 8],

  // 返回表键 1 + setup 解构 1
  ['SettingsModal linger_reply_sound_enabled', count(modal, 'linger_reply_sound_enabled'), 2],
  ['SettingsModal linger_reply_sound_path', count(modal, 'linger_reply_sound_path'), 2],
  ['SettingsModal linger_reply_sound_status_text', count(modal, 'linger_reply_sound_status_text'), 2],
  // handler：返回表 1 + 解构 1（大小写敏感：lingerHandle… 不含小写 handle…）
  ['SettingsModal handlePlayReplySound', count(modal, 'handlePlayReplySound'), 2],
  ['SettingsModal handlePickReplySound', count(modal, 'handlePickReplySound'), 2],
  ['SettingsModal handleResetReplySound', count(modal, 'handleResetReplySound'), 2],
  // 共用的试听函数：定义 1 + 挂到返回表 1 + 选到文件后调 1
  ['SettingsModal lingerReplySoundPreview', count(modal, 'lingerReplySoundPreview'), 3],

  // 渲染消费：解构 1 + 渲染 N
  ['SettingsModal lingerReplySoundEnabledRef', count(modal, 'lingerReplySoundEnabledRef'), 4],
  ['SettingsModal lingerReplySoundPathRef', count(modal, 'lingerReplySoundPathRef'), 4],
  ['SettingsModal lingerReplySoundStatusTextRef', count(modal, 'lingerReplySoundStatusTextRef'), 3],
  ['SettingsModal lingerHandlePlayReplySound', count(modal, 'lingerHandlePlayReplySound'), 2],
  ['SettingsModal lingerHandlePickReplySound', count(modal, 'lingerHandlePickReplySound'), 2],
  ['SettingsModal lingerHandleResetReplySound', count(modal, 'lingerHandleResetReplySound'), 2],

  // handleSave 载荷键 + 种子读取：各 1
  ["SettingsModal 'replySoundEnabled' 载荷键", count(modal, "'replySoundEnabled'"), 1],
  ["SettingsModal 'replySoundPath' 载荷键", count(modal, "'replySoundPath'"), 1],
  ['SettingsModal 种子读 replySoundEnabled', count(modal, '"replySoundEnabled"'), 1],
  ['SettingsModal 种子读 replySoundPath', count(modal, '"replySoundPath"'), 1],

  // 渲染块锚点（settings-smoke 靶向它们）
  ['SettingsModal .linger-reply-sound 锚点', count(modal, '"linger-ui-form-group linger-reply-sound"'), 1],
  ['SettingsModal .linger-reply-sound__path', count(modal, 'linger-reply-sound__path'), 1],
  ['SettingsModal .linger-reply-sound__status', count(modal, 'linger-reply-sound__status'), 1],
  // 动态 vnode 必须带 patch flag + dynamicProps，否则 block 优化会跳过它们不再更新
  ['SettingsModal 恢复默认按钮 disabled 跟着路径走', count(modal, "'disabled': !_0x556ea1(lingerReplySoundPathRef)"), 1],
  ['SettingsModal 路径 span dynamicProps', count(modal, '9, ["title"])'), 1],
];

let failed = 0;
for (const [name, got, want] of checks) {
  const ok = got === want;
  if (!ok) failed += 1;
  console.log((ok ? 'PASS' : 'FAIL'), name, '=', got, ok ? '' : '(期望 ' + want + ')');
}
process.exit(failed ? 1 : 0);
