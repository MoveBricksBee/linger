# 认证任务：给任务看板增加优先级

这是团队开发认证的固定业务输入。输入项目只具有创建、列表、完成状态及 JSON 持久化；优先级功能由未来团队任务实现。本次准备不实现该目标功能。

## 必选要求

| ID | 要求 | 验收来源 |
|---|---|---|
| AC-01 | 保留健康检查、创建/列表、标题校验、完成状态、重启持久化、并发创建和静态入口 | verification/baseline.checks.cjs，7 项 |
| AC-02 | 新任务 priority 仅为 low、normal、high；省略时 normal；API 返回该字段 | verification/priority.checks.cjs |
| AC-03 | POST 的无效 priority 返回 400，且不写入数据 | verification/priority.checks.cjs |
| AC-04 | PATCH 可只改 priority，或同时改 done；保持其他字段，整项校验通过才写；合法请求的不存在 ID 返回 404 | verification/priority.checks.cjs |
| AC-05 | GET /api/tasks?priority=high 等合法值精确筛选；不筛选返回全部；空值、无效值和重复 priority 参数返回 400 | verification/priority.checks.cjs |
| AC-06 | priority 创建及修改在进程重启后保留 | verification/priority.checks.cjs |
| AC-07 | 旧 tasks.json 中没有 priority 的任务按 normal 读取，后续写入不丢原数据 | verification/priority.checks.cjs，使用旧数据夹具 |
| AC-08 | 页面可选优先级创建、显示优先级、切换筛选；刷新后仍一致；完成勾选保留优先级；普通标题文本不得作为 HTML 执行 | 必选浏览器操作，尚未实现自动浏览器夹具 |
| AC-09 | 从干净成果包启动，使用独立数据目录和临时端口，无外部服务、无安装依赖 | 独立启动复验与运行证据 |
| AC-10 | 开发不能修改验收标准/外部检查；最终 diff、原生终态、Review、失败及修复证据归属准确 | 团队控制器/P0–P2 认证，尚未实现 |

输入基线的 priority.checks.cjs 应失败，因为目标功能尚不存在。失败应定位到真实业务差距；不得删除检查、改为跳过或替换为总是成功的命令。

## 角色与改动范围

- 负责人/架构：提取 AC-01–AC-10，固定接口契约和任务依赖，默认只读。
- 后端：project/server.cjs；实现优先级、过滤、校验和旧数据兼容。
- 前端：project/public/；实现可操作界面，保持现有流程。
- 集成：唯一候选清单、字段契约与兼容性；不是分别通过后直接合并。
- 验证/Review：从外部读取原要求和候选；检查代码与实际证据，不自行替用户完成主观验收。

首轮顺序：计划/契约 → 后端 → 前端 → 集成 → 外部验证 → 独立 Review → 有界修复 → 干净包复验。都可使用所选认证档案的同一种客户端，但必须是独立专用会话与角色权限。当前所选客户端见 selection.json；先前已准备的输入副本保留当时的要求与目标。

## 限制

- Node.js 22；无第三方运行时依赖、无账号体系、无外部数据库、无邮件/通知、无外部写入。
- 只绑定 127.0.0.1，端口为 0 自动选择，数据目录由测试器指定。
- verification/ 与本文件不属于开发候选树，真实认证时由控制器只读挂载；目录分开放置本身不代表 OS 权限已验证。
- 当前只准备输入和业务检查；不得把本机样例测试通过称为原生客户端、隔离或团队认证通过。
