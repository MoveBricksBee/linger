// 手机同步前端接线的静态计数闸：改完 chunk 跑一遍，计数对不上就是有地方漏接。
'use strict';
const fs = require('fs');
const path = require('path');

const root = path.join(__dirname, '..');
const read = (rel) => fs.readFileSync(path.join(root, rel), 'utf8');
const count = (src, needle) => src.split(needle).length - 1;

const bridge = read('frontend/assets/tauriBridge-BTqWWwpF.js');
const modal = read('frontend/assets/SettingsModal-BoaCs-wE.js');

const checks = [
  // tauriBridge：函数定义 1 + 导出 1
  ['tauriBridge lingerMobileSyncStatus', count(bridge, 'lingerMobileSyncStatus'), 2],
  ['tauriBridge lingerMobileOpenPair', count(bridge, 'lingerMobileOpenPair'), 2],
  ['tauriBridge lingerOpenExternal', count(bridge, 'lingerOpenExternal'), 2],
  // SettingsModal：handleOpenMobilePair 调用 1 + handleCheckMobileRelay 调用 1
  ['SettingsModal 调用 lingerMobileSyncStatus', count(modal, 'lingerMobileSyncStatus('), 2],
  // 配对页在 Linger 自己的窗口里开：调用 1；不再经 lingerOpenExternal（系统浏览器）
  ['SettingsModal 调用 lingerMobileOpenPair', count(modal, 'lingerMobileOpenPair('), 1],
  ['SettingsModal 不再调用 lingerOpenExternal', count(modal, 'lingerOpenExternal('), 0],
  // ref：声明 1 + 种子 1 + handleSave 1 + 返回表 1 +（enabled 另有 handleOpenMobilePair 里 0）
  ['SettingsModal lingerMobileSyncEnabled', count(modal, 'lingerMobileSyncEnabled'), 4],
  ['SettingsModal lingerMobileSyncPort', count(modal, 'lingerMobileSyncPort'), 4],
  // statusText：声明 1 + 种子 1 + 返回表 1 + handler 里 3
  ['SettingsModal lingerMobileSyncStatusText', count(modal, 'lingerMobileSyncStatusText'), 6],
  // 返回表键 1 + setup 解构 1
  ['SettingsModal linger_mobile_sync_enabled', count(modal, 'linger_mobile_sync_enabled'), 2],
  ['SettingsModal linger_mobile_sync_port', count(modal, 'linger_mobile_sync_port'), 2],
  ['SettingsModal linger_mobile_sync_status_text', count(modal, 'linger_mobile_sync_status_text'), 2],
  // handler：返回表 1 + 解构 1
  ['SettingsModal handleOpenMobilePair', count(modal, 'handleOpenMobilePair'), 2],
  // 渲染消费（解构出的变量）：解构 1 + 渲染 N
  ['SettingsModal lingerMobileEnabledRef', count(modal, 'lingerMobileEnabledRef'), 4],
  ['SettingsModal lingerMobilePortRef', count(modal, 'lingerMobilePortRef'), 4],
  ['SettingsModal lingerMobileStatusTextRef', count(modal, 'lingerMobileStatusTextRef'), 3],
  ['SettingsModal lingerHandleOpenMobilePair', count(modal, 'lingerHandleOpenMobilePair'), 2],
  // handleSave 载荷键：各 1
  ["SettingsModal 'mobileSyncEnabled' 载荷键", count(modal, "'mobileSyncEnabled'"), 1],
  ["SettingsModal 'mobileSyncPort' 载荷键", count(modal, "'mobileSyncPort'"), 1],
  // 种子读取：各 1
  ['SettingsModal 种子读 mobileSyncEnabled', count(modal, '"mobileSyncEnabled"'), 1],
  ['SettingsModal 种子读 mobileSyncPort', count(modal, '"mobileSyncPort"'), 1],

  // ---- 远程中继（5d）----
  // ref：声明 1 + 种子 1 + handleSave 1 + 返回表 1（名字是 *Ref 的前缀，减掉渲染侧那份）
  ['SettingsModal lingerMobileRelayUrl', count(modal, 'lingerMobileRelayUrl') - count(modal, 'lingerMobileRelayUrlRef'), 4],
  ['SettingsModal lingerMobileRelaySecret', count(modal, 'lingerMobileRelaySecret') - count(modal, 'lingerMobileRelaySecretRef'), 4],
  // statusText：声明 1 + 种子 1 + 返回表 1 + handleCheckMobileRelay 里 5
  ['SettingsModal lingerMobileRelayStatusText', count(modal, 'lingerMobileRelayStatusText') - count(modal, 'lingerMobileRelayStatusTextRef'), 8],
  // 返回表键 1 + setup 解构 1
  ['SettingsModal linger_mobile_relay_url', count(modal, 'linger_mobile_relay_url'), 2],
  ['SettingsModal linger_mobile_relay_secret', count(modal, 'linger_mobile_relay_secret'), 2],
  ['SettingsModal linger_mobile_relay_status_text', count(modal, 'linger_mobile_relay_status_text'), 2],
  ['SettingsModal handleCheckMobileRelay', count(modal, 'handleCheckMobileRelay'), 2],
  // 渲染消费：解构 1 + 渲染（onUpdate 2 + v-model 1）
  ['SettingsModal lingerMobileRelayUrlRef', count(modal, 'lingerMobileRelayUrlRef'), 4],
  ['SettingsModal lingerMobileRelaySecretRef', count(modal, 'lingerMobileRelaySecretRef'), 4],
  // 解构 1 + 渲染 2（条件 + 文本）
  ['SettingsModal lingerMobileRelayStatusTextRef', count(modal, 'lingerMobileRelayStatusTextRef'), 3],
  ['SettingsModal lingerHandleCheckMobileRelay', count(modal, 'lingerHandleCheckMobileRelay'), 2],
  // handleSave 载荷键 + 种子读取：各 1
  ["SettingsModal 'mobileRelayUrl' 载荷键", count(modal, "'mobileRelayUrl'"), 1],
  ["SettingsModal 'mobileRelaySecret' 载荷键", count(modal, "'mobileRelaySecret'"), 1],
  ["SettingsModal 'mobileAccountEmail' 载荷键", count(modal, "'mobileAccountEmail'"), 1],
  ["SettingsModal 'mobileAccountSession' 载荷键", count(modal, "'mobileAccountSession'"), 1],
  ['SettingsModal 种子读 mobileRelayUrl', count(modal, '"mobileRelayUrl"'), 1],
  ['SettingsModal 种子读 mobileRelaySecret', count(modal, '"mobileRelaySecret"'), 1],
  // 登录态优先使用新设置，未登录时保留桌面当前登录态：各字段读取两次。
  ['SettingsModal 种子读 mobileAccountEmail', count(modal, '"mobileAccountEmail"'), 2],
  ['SettingsModal 种子读 mobileAccountSession', count(modal, '"mobileAccountSession"'), 2],
  // 渲染块的锚点 class（settings-smoke 靶向它）
  ['SettingsModal .linger-mobile-relay 锚点', count(modal, '"linger-mobile-relay"'), 1],
];

let failed = 0;
for (const [name, got, want] of checks) {
  const ok = got === want;
  if (!ok) failed += 1;
  console.log((ok ? 'PASS' : 'FAIL'), name, '=', got, ok ? '' : '(期望 ' + want + ')');
}
process.exit(failed ? 1 : 0);
