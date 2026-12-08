"""Assemble the compatibility decision from preserved executed evidence; no runtime calls."""
import ast
import hashlib
import json
from pathlib import Path


def main():
    root=Path('.linger-recon/silent-compat-20261027')
    read=lambda name:json.loads((root/name).read_text(encoding='utf-8'))
    live=read('live-result.json')
    advanced=read('advanced/summary.json')
    cleanup=read('advanced/cleanup-result.json')
    mcp=read('linger-wait/latest-result.json')
    integration=read('integration/integration-summary.json')
    host=read('host-tools/host-tools-result.json')
    desktop=read('desktop-app-list-proof.json')
    before=read('desktop-before.json');after=read('desktop-after.json')
    required=('cancel','command','file','permissions','question')
    assert all(advanced['coverage'][name]['pass'] for name in required)
    assert mcp['passed'] and mcp['passedCount']==14
    assert integration['rust']['passed'] and integration['rust']['passedTests']==12
    assert integration['productionSourcesUnchanged']
    assert all(host['checks'].values())
    assert cleanup['freshMetadataMatchesFixture'] and cleanup['physicalArchiveFinal'] and not cleanup['physicalActiveFinal']
    matrix=[
        ('本地标签/草稿/标题/置顶/排序','store_reusable','现有本地Store与传输独立；新线程首次绑定及删除时停止需进入后台owner'),
        ('持久建聊/文本/图片/流式回复','live_passed','当前默认模型真实回合与随机标记/红色PNG，item delta'),
        ('重启进程续聊/上下文/历史分页','live_passed','第二进程resume，准确记住首回合标记与图片颜色'),
        ('模型/effort/速度档位/额度','api_and_live_passed','目录/额度、设置事件、low回合、priority取消回合；未做速度或全模型组合基准'),
        ('真实Linger MCP等待与续聊','native_fixture_passed','真实脚本字节+私有bridge+真实app-server；14项行为通过，未接生产bridge'),
        ('稳定停止','live_passed','等待真实active MCP item后interrupt，确认interrupted终态'),
        ('命令审批及执行输出','live_passed','原生requestApproval精确批准，exit0和outputDelta'),
        ('文件审批及真实写入','live_passed','原生重试审批后fileChange completed，磁盘内容指纹匹配'),
        ('权限审批','live_passed_with_process_feature','仅本进程启用request_permissions_tool，只授权自有fixture'),
        ('用户提问决策','live_passed','Plan requestUserInput，精确回答后resolved/完成'),
        ('命令记录/文件diff/预览抽屉','real_artifact_renderer_passed','真实rollout经未改生产Reader/Archive与现有桌面renderer，hover和Monaco显示精确内容'),
        ('手机UI/回执/消息/队列','isolated_contract_passed_adapter_required','真实shipped app.js fixture与Rust队列/回执；生产后台事件需接回flush'),
        ('工作流','existing_preflight_blocked_adapter_required','无CDP现有preflight实际拒绝；精确终态映射及重复完成幂等通过'),
        ('原客户端项目与列表','native_and_desktop_api_passed_mapping_required','local-*需按canonical cwd映射原生UUID；正式桌面列表查见测试线程，未展开侧边栏'),
        ('插件/连接器/技能','discovery_and_readonly_routes_passed','17项技能发现、远端Pages技能读取、插件目录；连接器时间查询、浏览器宿主状态、Node算术真实路由'),
        ('重连/取消等待/续租/图片工具返回','native_fixture_passed','MCP反序会话、同socket续租、deadline、app取消、图片块、重连、EOF'),
    ]
    report={
        'schemaVersion':2,'date':'2026-10-27','timezone':'Asia/Shanghai',
        'decision':'GO_FOR_IMPLEMENTATION_NOT_FOR_DEFAULT_SWITCH',
        'recommendation':'建议实现独立静默传输适配层，保留桌面兼容通道；先验收新会话，再决定默认切换及旧会话迁移。',
        'productionTransportChanged':False,'runningProductionSilentModeCertified':False,
        'modelTurnsStarted':live['modelTurnsStarted']+advanced['acknowledgedTurnStarts'],
        'mcpChecks':{'passed':mcp['passedCount'],'total':mcp['totalCount']},
        'rustBehaviorTestsPassed':integration['rust']['passedTests'],
        'matrix':[{'feature':a,'status':b,'evidenceSummary':c} for a,b,c in matrix],
        'requiredProductionChanges':integration['remainingProductionIntegration'],
        'additionalIntegrationRequirements':[
            'MCP启动就绪后才能发首回合，避免冻结尚未加载的工具目录。',
            '持久会话owner保存精确thread/turn/request/session；未知受理状态不能改走输入框重复补发。',
            '按规范目录匹配桌面legacy项目ID与原生UUID，cwd以Linger权威工作区为准。',
            '模型、effort、tier与四类决策改接原生API/JSON-RPC响应，不能照搬团队禁用功能的profile。',
        ],
        'cleanup':{
            'configAndAuthUnchanged':advanced['allGlobalConfigAndAuthHashesUnchanged'] and cleanup['globalConfigAndAuthUnchanged'] and all(host['configAndAuthUnchanged'].values()),
            'ownedPersistentThreadsArchived':advanced['allOwnedThreadsArchived'] and live.get('ownedTestThreadArchived',False) and cleanup['physicalArchiveFinal'],
            'advancedPrivateProcessesExited':advanced['allPrivateNativeProcessesExited'],
            'testCwdRestoredAndIndependentlyVerified':cleanup['freshMetadataMatchesFixture'],
            'desktopDraftHashUnchanged':before['editorHashes']==after['editorHashes'],
            'desktopViewportUnchanged':before['viewport']==after['viewport'],
            'selectedThreadIdentifierUnchanged':before['selectedAttributes']==after['selectedAttributes'],
            'selectionNote':'前后所选标识不同；未调用原应用UI导航/输入，不能以此组快照证明选中状态不变。',
        },
        'scopeLimits':[
            '已完成现有功能的选型兼容性评估；生产适配层尚未实现，不能把隔离契约通过称为生产端到端全通过。',
            '手机与工作流使用隔离源码快照/HTTP fixture；原运行二进制和真实手机完整静默链路未认证。',
            '原应用列表通过正式API核对，未自动展开或导航侧边栏；桌面渲染在独立fixture验证。',
            '插件/浏览器/Node验证了发现和只读代表动作，没有逐一执行第三方业务写操作。',
            '单机单版本代表场景；未穷举所有模型/effort组合、长时网络故障或速度收益。',
            '一次app/list目录请求未通过（原记录空错误文本）；早期同接口和后续app/read/实际工具路由成功，保留失败记录。',
        ],
        'evidence':{},
    }
    evidence=['live-result.json','advanced/summary.json','advanced/cleanup-result.json',
        'linger-wait/latest-result.json','integration/integration-summary.json',
        'host-tools/host-tools-result.json','capabilities-native-inventory/capabilities-result.json',
        'desktop-app-list-proof.json','desktop-before.json','desktop-after.json',
        'project-app-list/project-result.json']
    for name in evidence:
        path=root/name
        report['evidence'][name]={'sha256':hashlib.sha256(path.read_bytes()).hexdigest(),'bytes':path.stat().st_size}
    scripts=list(Path('tools').glob('chatgpt-silent-*'))
    report['probeSources']={str(p):hashlib.sha256(p.read_bytes()).hexdigest() for p in scripts if p.is_file()}
    for path in scripts:
        if path.suffix=='.py':ast.parse(path.read_text(encoding='utf-8'),filename=str(path))
    (root/'full-compatibility-report.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
    lines=[
        'Linger ChatGPT 静默通道完整选型验证报告',
        '日期：2026-10-27（Asia/Shanghai）','',
        '判断：建议改造，暂不直接切换默认通道。',
        '基础能力、授权、工具、等待循环、历史和现有渲染契约都有真实成功证据；当前生产路由仍需独立适配层。',
        '这轮完成的是是否值得改造的兼容性评估，不是对尚未实现的生产静默功能作全链路认证。','',
        f"总计使用 {report['modelTurnsStarted']} 个模型回合；真实MCP隔离行为 {mcp['passedCount']}/{mcp['totalCount']}；Rust行为测试 {integration['rust']['passedTests']} 项通过。",
        '原生引擎 0.164.0-alpha.11.1，安装包与运行客户端路径同为26.1021.3705.0。',
        '既有失败和修正后的补验全部保留；没有把早期探针配置/提示错误改写成成功。','',
        '逐项结果',
    ]
    for feature,status,note in matrix:lines.append(f'- {feature}：{status}。{note}')
    lines+=['','必须实现的生产适配']
    for entry in report['requiredProductionChanges']:lines.append('- '+entry['feature']+'：'+entry['reason'])
    lines+=['- '+s for s in report['additionalIntegrationRequirements']]
    lines+=['','已确认的具体问题与处理方式',
        '- 桌面local-*项目ID原生接口拒绝；规范目录映射后原生UUID绑定成功，正式桌面列表可发现测试线程。',
        '- 未等MCP ready就发送首回合，会出现工具不可用；预热目录后稳定停止成功。',
        '- 权限工具默认关闭；进程级开启后真实权限请求通过，不能擅自全局启用。',
        '- 过严只读profile及不准确wrapper提示曾使文件用例失败；正常workspace权限、准确wrapper和原生重试审批后写入成功。',
        '- 背景idle本身不唤醒手机队列；接现有dispatcher后单次投递、hold、删除幂等通过。',
        '- 工作流当前强制desktop_preflight；需要按传输分流，并将精确终态送入现有引擎。',
        '- 列表默认scan-and-repair可能影响cwd索引观察；最终用新进程和strict DB查询核对原fixture cwd及归档，清理已独立确认。',
        '- priority验证了选项应用与实际回合接纳，没有测量加速倍数。','',
        '边界与最终状态',
    ]
    lines+=['- '+s for s in report['scopeLimits']]
    lines+=['- 未修改现有生产发送通道；全局配置和登录文件指纹未变；自有持久测试线程归档。',
        '- 视口和输入框草稿指纹前后一致；所选线程标识有变化，未据此宣称选中状态保持不变。',
        '- 建议保留旧桌面通道，先接新会话的静默owner、设置/审批、手机事件和工作流，再做改造后端到端验收。','',
        '主要证据（相对本报告目录）',
    ]
    lines+=['- '+name for name in evidence]
    lines+=['- integration/desktop-native-file-preview-actual.png',
        '- integration/desktop-native-file-drawer-actual.png',
        '- full-compatibility-report.json：机器可读矩阵、清理状态与证据指纹。']
    (root/'full-compatibility-report.txt').write_text('\n'.join(lines)+'\n',encoding='utf-8')
    print(json.dumps({'decision':report['decision'],'modelTurns':report['modelTurnsStarted'],
        'mcp':report['mcpChecks'],'rust':report['rustBehaviorTestsPassed'],'cleanup':report['cleanup']},ensure_ascii=True))


if __name__=='__main__':main()
