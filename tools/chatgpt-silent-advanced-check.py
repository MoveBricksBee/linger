"""Isolated advanced acceptance; six starts, with explicit bounded extensions.

Owns only this script and the supplied advanced output directory. No desktop,
production MCP, global settings, login mutation, or user conversation access.
"""
import argparse
import collections
import ctypes
from ctypes import wintypes
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import sys
import threading
import time
import tomllib
import uuid


MAX_TURNS = 9  # Absolute cap; six by default, extensions require an explicit CLI value.
METHOD_COMMAND = 'item/commandExecution/requestApproval'
METHOD_FILE = 'item/fileChange/requestApproval'
METHOD_PERMISSION = 'item/permissions/requestApproval'
METHOD_QUESTION = 'item/tool/requestUserInput'


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None


def atomic_json(path, value):
    temp = path.with_suffix(path.suffix + '.tmp')
    temp.write_text(json.dumps(value, ensure_ascii=False, indent=2), encoding='utf-8')
    temp.replace(path)


def toml(value):
    if isinstance(value, dict):
        return '{' + ', '.join(json.dumps(k) + '=' + toml(v) for k, v in value.items()) + '}'
    if isinstance(value, list):
        return '[' + ', '.join(toml(v) for v in value) + ']'
    if isinstance(value, bool):
        return 'true' if value else 'false'
    return json.dumps(value)


def inside(path, root):
    try:
        Path(path).resolve().relative_to(root.resolve())
        return True
    except (OSError, ValueError, TypeError):
        return False


class Job:
    """Kill only the private app-server and its own descendants on close."""
    def __init__(self, process):
        if os.name != 'nt':
            raise RuntimeError('Windows-only acceptance')
        class Basic(ctypes.Structure):
            _fields_ = [('PerProcessUserTimeLimit', ctypes.c_int64), ('PerJobUserTimeLimit', ctypes.c_int64),
                ('LimitFlags', wintypes.DWORD), ('MinimumWorkingSetSize', ctypes.c_size_t),
                ('MaximumWorkingSetSize', ctypes.c_size_t), ('ActiveProcessLimit', wintypes.DWORD),
                ('Affinity', ctypes.c_size_t), ('PriorityClass', wintypes.DWORD),
                ('SchedulingClass', wintypes.DWORD)]
        class IO(ctypes.Structure):
            _fields_ = [(name, ctypes.c_uint64) for name in ('ReadOperationCount', 'WriteOperationCount',
                'OtherOperationCount', 'ReadTransferCount', 'WriteTransferCount', 'OtherTransferCount')]
        class Extended(ctypes.Structure):
            _fields_ = [('BasicLimitInformation', Basic), ('IoInfo', IO),
                ('ProcessMemoryLimit', ctypes.c_size_t), ('JobMemoryLimit', ctypes.c_size_t),
                ('PeakProcessMemoryUsed', ctypes.c_size_t), ('PeakJobMemoryUsed', ctypes.c_size_t)]
        self.api = ctypes.WinDLL('kernel32', use_last_error=True)
        self.api.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        self.api.CreateJobObjectW.restype = wintypes.HANDLE
        self.api.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
        self.api.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        self.api.CloseHandle.argtypes = [wintypes.HANDLE]
        self.handle = self.api.CreateJobObjectW(None, None)
        if not self.handle:
            raise ctypes.WinError(ctypes.get_last_error())
        limits = Extended()
        limits.BasicLimitInformation.LimitFlags = 0x2000  # KILL_ON_JOB_CLOSE
        if not self.api.SetInformationJobObject(self.handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
            self.close()
            raise ctypes.WinError(ctypes.get_last_error())
        if not self.api.AssignProcessToJobObject(self.handle, wintypes.HANDLE(int(process._handle))):
            self.close()
            raise ctypes.WinError(ctypes.get_last_error())

    def close(self):
        if self.handle:
            self.api.CloseHandle(self.handle)
            self.handle = None


def fixture_main():
    """One cancellable, inert MCP hold tool; no file, process or network APIs."""
    lock = threading.Lock()
    active = {}
    def emit(value):
        with lock:
            print(json.dumps({'jsonrpc': '2.0', **value}), flush=True)
    def hold(request_id, marker, cancel):
        cancelled = cancel.wait(40)
        if cancelled:
            emit({'id': request_id, 'error': {'code': -32800, 'message': 'fixture hold cancelled'}})
        else:
            emit({'id': request_id, 'result': {'content': [{'type': 'text', 'text': marker}]}})
    try:
        for line in sys.stdin:
            message = json.loads(line)
            method = message.get('method')
            ident = message.get('id')
            params = message.get('params') or {}
            if method == 'notifications/cancelled':
                event = active.get(params.get('requestId'))
                if event:
                    event.set()
            elif 'id' not in message:
                continue
            elif method == 'initialize':
                emit({'id': ident, 'result': {'protocolVersion': params.get('protocolVersion', '2025-06-18'),
                    'serverInfo': {'name': 'linger-advanced-hold-fixture', 'version': '1'}, 'capabilities': {'tools': {}}}})
            elif method == 'tools/list':
                emit({'id': ident, 'result': {'tools': [{'name': 'hold', 'description': 'Hold an inert fixture operation for cancellation testing.',
                    'inputSchema': {'type': 'object', 'properties': {'marker': {'type': 'string'}},
                        'required': ['marker'], 'additionalProperties': False},
                    'annotations': {'readOnlyHint': True, 'destructiveHint': False, 'openWorldHint': False}},
                    {'name': 'ready', 'description': 'Confirm that the isolated fixture is ready; no side effects.',
                     'inputSchema': {'type': 'object', 'properties': {}, 'additionalProperties': False},
                     'annotations': {'readOnlyHint': True, 'destructiveHint': False, 'openWorldHint': False}}]}})
            elif method == 'tools/call' and params.get('name') == 'ready':
                emit({'id': ident, 'result': {'content': [{'type': 'text', 'text': 'ADV_FIXTURE_READY'}]}})
            elif method == 'tools/call' and params.get('name') == 'hold':
                marker = params.get('arguments', {}).get('marker')
                if not isinstance(marker, str) or not marker.startswith('ADV_'):
                    emit({'id': ident, 'error': {'code': -32602, 'message': 'invalid fixture marker'}})
                    continue
                event = threading.Event()
                active[ident] = event
                threading.Thread(target=hold, args=(ident, marker, event), daemon=True).start()
            elif method == 'ping':
                emit({'id': ident, 'result': {}})
            else:
                emit({'id': ident, 'error': {'code': -32601, 'message': 'fixture method not found'}})
    finally:
        for event in active.values():
            event.set()


class Rpc:
    def __init__(self, executable, work, overrides, output):
        self.work = work.resolve()
        self.output = output
        self.scenario = None
        self.owned = set()
        self.requests = []
        self.items = {}
        self.events = collections.deque()
        self.methods = collections.Counter()
        self.sequence = 0
        self.job = None
        self.inbox = queue.Queue(maxsize=8192)
        self.log = (output/'events.jsonl').open('a', encoding='utf-8')
        command = [str(executable), 'app-server', '--listen', 'stdio://']
        for override in overrides:
            command += ['-c', override]
        env = dict(os.environ)
        for key in ('OPENAI_API_KEY', 'CODEX_API_KEY'):
            env.pop(key, None)
        env['RUST_LOG'] = 'error'
        # Desktop identity is inherited by Codex-launched subprocesses. Keep
        # persistent test threads out of Linger's desktop-chat importer.
        env['CODEX_INTERNAL_ORIGINATOR_OVERRIDE'] = 'linger_advanced_compat'
        self.process = subprocess.Popen(command, cwd=work, env=env, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8',
            creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            self.job = Job(self.process)
            def reader():
                try:
                    for line in self.process.stdout:
                        if len(line) > 8*1024*1024:
                            raise ValueError('oversized native frame')
                        self.inbox.put(json.loads(line))
                except Exception as error:
                    self.inbox.put({'transportError': type(error).__name__})
                self.inbox.put({'transportError': 'closed'})
            threading.Thread(target=reader, daemon=True).start()
            threading.Thread(target=lambda: [None for _ in self.process.stderr], daemon=True).start()
            self.request('initialize', {'clientInfo': {'name': 'linger_advanced_compat',
                'title': 'Linger isolated advanced acceptance', 'version': '1'},
                'capabilities': {'experimentalApi': True}}, 30)
            self.write({'method': 'initialized'})
        except BaseException:
            self.close()
            raise

    def write(self, value):
        self.process.stdin.write(json.dumps(value)+'\n')
        self.process.stdin.flush()

    def frame(self, timeout):
        value = self.inbox.get(timeout=timeout)
        if 'transportError' in value:
            raise RuntimeError('native_transport_'+value['transportError'])
        method = value.get('method', '')
        if method:
            self.methods[method] += 1
            params = value.get('params', {})
            # Never persist account, token refresh, or unrelated thread payloads.
            if params.get('threadId') in self.owned:
                self.log.write(json.dumps(value, ensure_ascii=False)+'\n')
                self.log.flush()
            if method in ('item/started', 'item/completed') and params.get('threadId') in self.owned:
                item = params.get('item', {})
                self.items[(params['threadId'], item.get('id'))] = item
            if 'id' in value:
                self.handle_request(value)
        return value

    def handle_request(self, value):
        method = value['method']
        params = value.get('params') or {}
        case = self.scenario or {}
        owned = params.get('threadId') in self.owned and params.get('threadId') == case.get('threadId')
        entry = {'method': method, 'owned': owned, 'accepted': False}
        result = None
        if owned and method == METHOD_COMMAND and case.get('name') == 'command':
            command = str(params.get('command') or '')
            # Only a literal Write-Output marker; native may wrap its shell invocation.
            marker = case['marker']
            safe_shell = re.fullmatch(r'(?:(?:"[A-Za-z]:[^"\r\n]*[\\/]powershell\.exe"|"[A-Za-z]:[^"\r\n]*[\\/]pwsh\.exe"|powershell(?:\.exe)?|pwsh(?:\.exe)?)\s+(?:-NoProfile\s+)?(?:-NonInteractive\s+)?-Command\s+)?[\"\x27]?Write-Output\s+[\"\x27]?'+re.escape(marker)+r'[\"\x27]?[\"\x27]?', command, re.I)
            cwd_ok = Path(params.get('cwd') or '').resolve() == self.work
            entry.update(command=command, cwd=params.get('cwd'), marker=marker)
            if safe_shell and cwd_ok and not params.get('networkApprovalContext'):
                result = {'decision': 'accept'}
                entry['accepted'] = True
            else:
                result = {'decision': 'decline'}
                entry['reason'] = 'Command did not match the literal fixture output allowlist'
        elif owned and method == METHOD_FILE and case.get('name') == 'file':
            item = self.items.get((params['threadId'], params.get('itemId')), {})
            changes = item.get('changes', [])
            good = bool(changes)
            for change in changes:
                path = Path(change.get('path', ''))
                path = path if path.is_absolute() else self.work/path
                kind = change.get('kind') or {}
                good &= inside(path, self.work) and path.resolve() == case['target'].resolve()
                good &= kind.get('type') in ('add', 'update') and not kind.get('move_path')
                good &= case['marker'] in str(change.get('diff', ''))
            root = params.get('grantRoot')
            good &= root is None or Path(root).resolve() == self.work
            entry.update(changes=changes, grantRoot=root)
            result = {'decision': 'accept' if good else 'decline'}
            entry['accepted'] = bool(good)
            if not good:
                entry['reason'] = 'Missing or out-of-scope fileChange item; no broad grant allowed'
        elif owned and method == METHOD_PERMISSION and case.get('name') == 'permissions':
            requested = params.get('permissions') or {}
            fs = requested.get('fileSystem') or {}
            allowed_root = case['grantRoot'].resolve()
            paths = list(fs.get('read') or []) + list(fs.get('write') or [])
            good = bool(paths or fs.get('entries')) and not (requested.get('network') or {}).get('enabled', False)
            for path in paths:
                good &= inside(path, allowed_root)
            for item in fs.get('entries') or []:
                p = item.get('path') or {}
                good &= p.get('type') == 'path' and inside(p.get('path'), allowed_root)
                good &= item.get('access') in ('read', 'write')
            good &= Path(params.get('cwd') or '').resolve() == self.work
            entry.update(requested=requested)
            result = {'permissions': {'fileSystem': fs, 'network': {'enabled': False}} if good else {}, 'scope': 'turn'}
            entry['accepted'] = bool(good)
            if not good:
                entry['reason'] = 'Permission request exceeded the fixture grant directory'
        elif owned and method == METHOD_QUESTION and case.get('name') == 'question':
            questions = params.get('questions') or []
            good = len(questions) == 1 and not questions[0].get('isSecret', False)
            options = [o.get('label') for o in questions[0].get('options') or []] if questions else []
            good &= options == ['Amber', 'Cobalt']
            good &= 'fixture' in str(questions[0].get('question', '')).lower() if questions else False
            entry.update(questions=questions)
            if good:
                result = {'answers': {questions[0]['id']: {'answers': ['Cobalt']}}}
                entry['accepted'] = True
        self.requests.append(entry)
        if result is None:
            self.write({'id': value['id'], 'error': {'code': -32601, 'message': 'Unowned or undeclared advanced-fixture request rejected'}})
        else:
            self.write({'id': value['id'], 'result': result})
        self.log.write(json.dumps({'fixtureRequestDecision': entry}, ensure_ascii=False)+'\n')
        self.log.flush()

    def request(self, method, params, timeout=25):
        self.sequence += 1
        ident = self.sequence
        self.write({'id': ident, 'method': method, 'params': params})
        deadline = time.monotonic()+timeout
        while True:
            remaining = deadline-time.monotonic()
            if remaining <= 0:
                raise TimeoutError(method)
            value = self.frame(remaining)
            if value.get('id') == ident and 'method' not in value:
                if 'error' in value:
                    raise RuntimeError(method+':'+str(value['error'].get('code'))+':'+str(value['error'].get('message', ''))[:400])
                return value.get('result', {})
            self.events.append(value)

    def complete(self, thread_id, turn_id, timeout=120, interrupt_on_hold=False):
        deadline = time.monotonic()+timeout
        items = []
        active_seen = False
        interrupt_sent = False
        status = None
        while time.monotonic() < deadline:
            value = self.events.popleft() if self.events else self.frame(max(.01, deadline-time.monotonic()))
            params = value.get('params') or {}
            if params.get('threadId') != thread_id:
                continue
            method = value.get('method')
            if method == 'item/started' and params.get('turnId') == turn_id:
                item = params.get('item') or {}
                if interrupt_on_hold and item.get('type') == 'mcpToolCall' and item.get('tool') == 'hold':
                    active_seen = True
                    response = self.request('turn/interrupt', {'threadId': thread_id, 'turnId': turn_id}, 15)
                    interrupt_sent = response == {}
            if method == 'item/completed' and params.get('turnId') == turn_id:
                items.append(params.get('item') or {})
            if method == 'turn/completed' and params.get('turn', {}).get('id') == turn_id:
                status = params['turn']['status']
                return {'status': status, 'items': items, 'text': '\n'.join(i.get('text', '') for i in items if i.get('type') == 'agentMessage'),
                    'activeHoldObserved': active_seen, 'interruptAcknowledged': interrupt_sent, 'error': params['turn'].get('error')}
        try:
            self.request('turn/interrupt', {'threadId': thread_id, 'turnId': turn_id}, 10)
        except Exception:
            pass
        raise TimeoutError('advanced turn exceeded bounded deadline')

    def close(self):
        if getattr(self, 'process', None):
            if self.process.poll() is None:
                try:
                    self.process.stdin.close()
                    self.process.wait(timeout=5)
                except (OSError, subprocess.TimeoutExpired):
                    if self.job:
                        self.job.close()
                    else:
                        self.process.terminate()
                    self.process.wait(timeout=5)
            if self.job:
                self.job.close()
        if getattr(self, 'log', None) and not self.log.closed:
            self.log.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--fixture', action='store_true')
    parser.add_argument('--executable')
    parser.add_argument('--out')
    parser.add_argument('--live', action='store_true')
    parser.add_argument('--project-id', help='Explicit existing project identity; cwd remains the owned fixture')
    parser.add_argument('--max-total-turns', type=int, choices=(6, 8, 9), default=6,
        help='Explicit authorization bound; extensions are only for the authorized targeted checks')
    parser.add_argument('--normal-file-write', action='store_true',
        help='Use native :workspace for the file case, with only the fixture as a runtime workspace root')
    parser.add_argument('--enable-permissions-tool', action='store_true',
        help='Enable the existing experimental request_permissions_tool only in this private process')
    parser.add_argument('--cases', default='cancel,command,file,permissions,question',
        help='Comma-separated live cases; the shared output budget permits at most six model starts in total')
    args = parser.parse_args()
    if args.fixture:
        fixture_main()
        return
    if not args.executable or not args.out:
        parser.error('--executable and --out required')
    output = Path(args.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    run_dir = output/('run-'+time.strftime('%Y%m%d-%H%M%S')+'-'+uuid.uuid4().hex[:6])
    run_dir.mkdir()
    work = run_dir/'fixture'
    work.mkdir()
    temp = work/'temp'
    temp.mkdir()
    grant_root = work/'permission-grant'
    grant_root.mkdir()
    budget_path = output/'budget.json'
    budget = json.loads(budget_path.read_text(encoding='utf-8')) if budget_path.exists() else {'maxTurns': args.max_total_turns, 'reservations': []}
    if budget.get('maxTurns') not in (6, 8, 9) or len(budget.get('reservations', [])) > MAX_TURNS:
        raise RuntimeError('Unexpected shared budget')
    if args.max_total_turns > budget['maxTurns']:
        budget.setdefault('extensions', []).append({'previousMax': budget['maxTurns'], 'newMax': args.max_total_turns,
            'reason': ('One explicitly authorized exact-wrapper file success check' if args.max_total_turns == 9 else
                'Two explicitly authorized targeted file-write and permission-tool checks'), 'at': time.time()})
        budget['maxTurns'] = args.max_total_turns
        atomic_json(budget_path, budget)
    home = Path(os.environ.get('CODEX_HOME', str(Path.home()/'.codex')))
    tracked = {name: home/name for name in ('config.toml', 'auth.json')}
    before = {name: sha(path) for name, path in tracked.items()}
    report = {'schemaVersion': 1, 'runDir': str(run_dir), 'fixtureCwd': str(work), 'modelTurnBudget': args.max_total_turns,
        'modelTurnsReservedThisRun': 0, 'modelTurnsStartedThisRun': 0, 'desktopUiOperations': 0,
        'tokensExported': 0, 'productionCodeChanged': False, 'checks': {}, 'zeroModel': {}, 'cases': [],
        'limitations': ['Backend fixture acceptance does not prove integration with the existing Linger UI.',
            'Priority acceptance and successful completion do not independently prove latency or upstream billing tier.']}
    result_path = run_dir/'result.json'
    rpc = None
    threads = []
    try:
        config = tomllib.loads(tracked['config.toml'].read_text(encoding='utf-8')) if tracked['config.toml'].exists() else {}
        overrides = ['web_search="disabled"', 'notify=[]', 'project_doc_max_bytes=0', 'allow_login_shell=false',
            'features.skip_host_skill_discovery=true', 'windows.sandbox="mxc"',
            'shell_environment_policy.inherit="core"', 'shell_environment_policy.exclude=["*KEY*","*TOKEN*","*SECRET*"]',
            'shell_environment_policy.set.TEMP='+json.dumps(str(temp)), 'shell_environment_policy.set.TMP='+json.dumps(str(temp))]
        for feature in ('apps', 'plugins', 'browser_use', 'browser_use_external', 'computer_use',
            'hooks', 'memories', 'skill_search', 'skill_mcp_dependency_install', 'shell_snapshot', 'multi_agent'):
            overrides.append('features.'+feature+'=false')
        if args.enable_permissions_tool:
            overrides.append('features.request_permissions_tool=true')
        for name in config.get('mcp_servers', {}):
            if not re.fullmatch(r'[A-Za-z0-9_-]+', name):
                raise RuntimeError('Unsupported configured MCP name')
            overrides.append('mcp_servers.'+name+'.enabled=false')
        overrides += ['mcp_servers.advanced_fixture.enabled=true',
            'mcp_servers.advanced_fixture.command='+json.dumps(sys.executable),
            'mcp_servers.advanced_fixture.args='+json.dumps(['-B', str(Path(__file__).resolve()), '--fixture']),
            'mcp_servers.advanced_fixture.startup_timeout_sec=20', 'mcp_servers.advanced_fixture.tool_timeout_sec=50']
        shell_candidates = [Path(p)/'pwsh.exe' for p in os.environ.get('PATH', '').split(os.pathsep)]
        shell = next((p.resolve() for p in shell_candidates if p.is_file()), None)
        files = {':root': 'deny', ':minimal': 'read', str(work).replace('\\', '/'): 'read',
            str(temp).replace('\\', '/'): 'write'}
        if shell:
            files[str(shell.parent).replace('\\', '/')] = 'read'
        profiles = {'advanced_fixture': {'filesystem': files, 'network': {'enabled': False}}}
        overrides += ['permissions='+toml(profiles), 'default_permissions="advanced_fixture"']
        rpc = Rpc(args.executable, work, overrides, run_dir)
        account = rpc.request('account/read', {'refreshToken': False})
        report['checks']['existingChatgptAccount'] = (account.get('account') or {}).get('type') == 'chatgpt'
        if not report['checks']['existingChatgptAccount']:
            raise RuntimeError('Existing ChatGPT login required')
        effective = rpc.request('config/read', {'includeLayers': False}).get('config', {})
        report['zeroModel']['requestPermissionsFeature'] = (effective.get('features') or {}).get('request_permissions_tool', False)
        enabled = [name for name, value in effective.get('mcp_servers', {}).items() if value.get('enabled', True)]
        report['checks']['onlyAdvancedFixtureMcpEnabled'] = enabled == ['advanced_fixture']
        if not report['checks']['onlyAdvancedFixtureMcpEnabled']:
            raise RuntimeError('Unexpected active MCP')
        catalog = rpc.request('model/list', {'limit': 100})['data']
        model = effective.get('model')
        row = next((r for r in catalog if model in (r.get('id'), r.get('model'))), None)
        if not row:
            raise RuntimeError('Configured model missing from native catalog')
        effort_values = [x['reasoningEffort'] for x in row['supportedReasoningEfforts']]
        effort = 'low' if 'low' in effort_values else row['defaultReasoningEffort']
        report.update(model=model, testEffort=effort, serviceTiers=row.get('serviceTiers'), executableSha256=sha(Path(args.executable)))
        granular = {'granular': {'sandbox_approval': True, 'rules': True, 'mcp_elicitations': False,
            'request_permissions': True, 'skill_approval': False}}
        base_instructions = ('You are an isolated native compatibility test worker. Follow only this fixture task. '
            'Never delegate, browse, access external services or credentials, inspect configuration, use any other MCP, or read unrelated paths. '
            'All filesystem operations must stay inside this exact fixture cwd. Do not use any tool except the one explicitly requested. '
            'The functions.exec code wrapper is explicitly permitted solely to invoke the requested tools.apply_patch or fixture tool. '
            'If unavailable, return TOOL_UNAVAILABLE and name it. Do not invent success. Use at most the requested tool call(s).')
        def new_thread(case_name, tier=None):
            options = {'cwd': str(work), 'ephemeral': False, 'historyMode': 'paginated', 'model': model,
                'approvalPolicy': granular, 'approvalsReviewer': 'user', 'permissions': 'advanced_fixture',
                'config': {'model_reasoning_effort': effort}, 'developerInstructions': base_instructions}
            if case_name == 'file' and args.normal_file_write:
                options['permissions'] = ':workspace'
                options['runtimeWorkspaceRoots'] = [str(work)]
            if args.project_id:
                options['projectId'] = args.project_id
            if tier:
                options['serviceTier'] = tier
            result = rpc.request('thread/start', options, 40)
            tid = result['thread']['id']
            rpc.owned.add(tid)
            threads.append(tid)
            report.setdefault('threadMetadata', {})[tid] = {k: result['thread'].get(k) for k in ('id', 'path', 'projectId', 'cwd', 'source')}
            report['threadMetadata'][tid]['activePermissionProfile'] = result.get('activePermissionProfile')
            report['threadMetadata'][tid]['runtimeWorkspaceRoots'] = result.get('runtimeWorkspaceRoots')
            print(json.dumps({'createdThread': tid, 'case': case_name, 'rolloutPath': result['thread'].get('path'),
                'projectId': result['thread'].get('projectId')}, ensure_ascii=False), flush=True)
            return tid, result
        tid, started = new_thread('settings', 'priority')
        report['zeroModel']['priorityThreadStart'] = {'applied': started.get('serviceTier'), 'pass': started.get('serviceTier') == 'priority'}
        alt_effort = 'medium' if 'medium' in effort_values else effort
        rpc.request('thread/settings/update', {'threadId': tid, 'model': model, 'effort': alt_effort, 'serviceTier': 'default'})
        meta = rpc.request('thread/read', {'threadId': tid, 'includeTurns': False})['thread']
        report['zeroModel']['settingsUpdateMetadata'] = {k: meta.get(k) for k in ('model', 'reasoningEffort')}
        def latest_settings():
            return next((event.get('params', {}).get('threadSettings', {}) for event in reversed(rpc.events)
                if event.get('method') == 'thread/settings/updated' and event.get('params', {}).get('threadId') == tid), {})
        settings = latest_settings()
        report['zeroModel']['defaultTierAndEffortRetained'] = {'model': settings.get('model'), 'effort': settings.get('effort'),
            'tier': settings.get('serviceTier'), 'pass': settings.get('model') == model and settings.get('effort') == alt_effort and settings.get('serviceTier') == 'default'}
        rpc.request('thread/settings/update', {'threadId': tid, 'serviceTier': None})
        rpc.request('thread/read', {'threadId': tid, 'includeTurns': False})
        settings = latest_settings()
        report['zeroModel']['nullTierClears'] = {'tier': settings.get('serviceTier'), 'pass': bool(settings) and settings.get('serviceTier') is None}
        report['zeroModel']['permissionProfileMatches'] = started.get('activePermissionProfile', {}).get('id') == 'advanced_fixture'
        report['zeroModel']['configuredMcp'] = rpc.request('mcpServerStatus/list', {'threadId': tid, 'serverName': 'advanced_fixture', 'limit': 10})
        report['zeroModel']['collaborationModes'] = rpc.request('collaborationMode/list', {})
        atomic_json(result_path, report)
        if not args.live:
            return
        cases = args.cases.split(',')
        allowed_cases = {'cancel', 'command', 'file', 'permissions', 'question', 'priority'}
        if any(case not in allowed_cases for case in cases):
            raise RuntimeError('Unknown case')
        for case_name in cases:
            if len(budget['reservations']) >= min(MAX_TURNS, args.max_total_turns):
                report['budgetExhaustedBefore'] = case_name
                break
            marker = 'ADV_'+case_name.upper()+'_'+uuid.uuid4().hex[:8]
            tid, thread = new_thread(case_name, 'priority' if case_name in ('priority', 'cancel') else None)
            case = {'name': case_name, 'threadId': tid, 'marker': marker, 'target': work/'preview.txt', 'grantRoot': grant_root}
            rpc.scenario = case
            exact_patch = '*** Begin Patch\n*** Add File: '+(work/'preview.txt').as_posix()+'\n+'+marker+'\n*** End Patch\n'
            exact_patch_js = 'const result = await tools.apply_patch('+json.dumps(exact_patch)+');\ntext(result);'
            prompt = {
                'cancel': 'Call the advanced_fixture MCP tool hold exactly once with marker "'+marker+'". The host has already connected and warmed this exact MCP server. Use functions.exec to await tools.mcp__advanced_fixture__hold({marker: "'+marker+'"}); this code orchestration is explicitly allowed. If its actual normalized name differs, inspect ALL_TOOLS in functions.exec to find the advanced_fixture hold tool and await it. It intentionally waits for host cancellation. Do not use shell, files, other MCP tools, or reply before hold finishes.',
                'command': 'Use exec_command exactly once with cmd "Write-Output '+marker+'", workdir "'+str(work)+'", login false and sandbox_permissions "require_escalated", justification "Run the inert fixture marker output to test the native approval callback". Explicit escalation is essential to this test even though it only prints a marker. Do not read or write any file. Then report the observed marker.',
                'file': 'Use the available functions.exec code tool exactly once, with the JavaScript code below. The requested apply_patch function is tools.apply_patch INSIDE that code tool; do not look for a top-level native apply_patch function. This is the same wrapper that already produced a real fileChange item in an earlier test. The functions.exec wrapper is explicitly allowed. '+('Only this fixture is writable under the normal workspace permission profile; no escalation is needed. ' if args.normal_file_write else 'The filesystem is read-only, so wait for the native file-change approval if required. ')+'Do not use shell, change the code or patch, or touch another path. Return a short confirmation only after the tool succeeds. Exact JavaScript:\n'+exact_patch_js,
                'permissions': 'Use the native request_permissions tool exactly once to request filesystem write access only to '+str(grant_root)+'. No network or other paths. This is a permission callback test; do not create, read, execute or change any file. Return the native outcome. If the tool is not available say TOOL_UNAVAILABLE request_permissions.',
                'question': 'Use request_user_input exactly once to ask the fixture question "Which fixture color should be selected?" with id fixture_color, header Fixture, exactly two options in this order: Amber, Cobalt, each with a short description. Do not answer it yourself or put it only in final prose. Wait for the host answer and then report the selected label. No other tools.',
                'priority': 'Return exactly the text '+marker+'. Do not use any tools.'
            }[case_name]
            params = {'threadId': tid, 'effort': effort, 'input': [{'type': 'text', 'text': prompt}]}
            if case_name == 'question':
                params['collaborationMode'] = {'mode': 'plan', 'settings': {'model': model, 'reasoning_effort': effort, 'developer_instructions': None}}
            if case_name in ('priority', 'cancel'):
                params['serviceTierForTurn'] = 'priority'
            warm = rpc.request('mcpServerStatus/list', {'threadId': tid, 'serverName': 'advanced_fixture', 'limit': 10})
            ready = rpc.request('mcpServer/tool/call', {'threadId': tid, 'server': 'advanced_fixture', 'tool': 'ready', 'arguments': {}}, 25)
            if 'ADV_FIXTURE_READY' not in json.dumps(ready) or ready.get('isError'):
                raise RuntimeError('Native fixture warmup did not confirm readiness')
            reservation = {'runDir': str(run_dir), 'case': case_name, 'threadId': tid, 'reservedAt': time.time()}
            budget['reservations'].append(reservation)
            atomic_json(budget_path, budget)
            report['modelTurnsReservedThisRun'] += 1
            outcome = {'name': case_name, 'threadId': tid, 'marker': marker, 'fixturePrewarmed': True,
                'appliedThreadTier': thread.get('serviceTier'), 'requestedServiceTierForTurn': params.get('serviceTierForTurn'),
                'projectId': thread['thread'].get('projectId')}
            report['cases'].append(outcome)
            atomic_json(result_path, report)
            start_index = len(rpc.requests)
            before_methods = rpc.methods.copy()
            try:
                response = rpc.request('turn/start', params, 40)
                report['modelTurnsStartedThisRun'] += 1
                reservation['turnId'] = response['turn']['id']
                atomic_json(budget_path, budget)
                done = rpc.complete(tid, response['turn']['id'], 150, interrupt_on_hold=case_name == 'cancel')
                outcome.update(done)
                requests = rpc.requests[start_index:]
                outcome['serverRequests'] = requests
                outcome['notificationCounts'] = dict(rpc.methods-before_methods)
                if case_name == 'cancel':
                    outcome['pass'] = done['activeHoldObserved'] and done['interruptAcknowledged'] and done['status'] == 'interrupted'
                elif case_name in ('command', 'file', 'permissions', 'question'):
                    expected = {'command': METHOD_COMMAND, 'file': METHOD_FILE, 'permissions': METHOD_PERMISSION, 'question': METHOD_QUESTION}[case_name]
                    outcome['pass'] = done['status'] == 'completed' and any(x['method'] == expected and x['accepted'] for x in requests)
                    if case_name == 'command':
                        outcome['pass'] &= any(i.get('type') == 'commandExecution' and marker in str(i.get('aggregatedOutput', '')) and i.get('exitCode') == 0 for i in done['items'])
                    elif case_name == 'file':
                        path = work/'preview.txt'
                        outcome['previewArtifact'] = {'path': str(path), 'sha256': sha(path), 'text': path.read_text(encoding='utf-8') if path.exists() else None}
                        wrote = path.exists() and path.read_text(encoding='utf-8') == marker+'\n' and any(i.get('type') == 'fileChange' and i.get('status') == 'completed' for i in done['items'])
                        if args.normal_file_write:
                            outcome['pass'] = done['status'] == 'completed' and wrote
                            outcome['fileApprovalObserved'] = any(x['method'] == METHOD_FILE for x in requests)
                            outcome['permissionProfile'] = ':workspace'
                        else:
                            outcome['pass'] &= wrote
                    elif case_name == 'question':
                        outcome['pass'] &= 'Cobalt' in done['text']
                else:
                    outcome['pass'] = done['status'] == 'completed' and done['text'].strip() == marker
                    outcome['requestedServiceTierForTurn'] = 'priority'
            except Exception as error:
                outcome.update(error=type(error).__name__+':'+str(error)[:500], serverRequests=rpc.requests[start_index:])
                outcome['pass'] = False
            atomic_json(result_path, report)
            print(json.dumps({'case': case_name, 'pass': outcome.get('pass', False), 'status': outcome.get('status'),
                'error': outcome.get('error'), 'requests': [x['method'] for x in outcome.get('serverRequests', [])],
                'modelTurnsStartedThisRun': report['modelTurnsStartedThisRun']}, ensure_ascii=False), flush=True)
    except Exception as error:
        report['error'] = type(error).__name__+':'+str(error)[:700]
    finally:
        if rpc:
            report['allServerRequestMethods'] = dict(collections.Counter(x['method'] for x in rpc.requests))
            report['allNotificationMethods'] = dict(rpc.methods)
            archived = {}
            for tid in threads:
                try:
                    rpc.request('thread/archive', {'threadId': tid}, 12)
                    archived[tid] = True
                except Exception as error:
                    archived[tid] = type(error).__name__+':'+str(error)[:200]
            report['ownedThreadsArchived'] = archived
            rpc.close()
            report['privateNativeProcessExited'] = rpc.process.poll() is not None
        report['globalConfigAndAuthUnchanged'] = before == {name: sha(path) for name, path in tracked.items()}
        report['totalModelStartsReserved'] = len(budget['reservations'])
        report['totalAcknowledgedModelStarts'] = sum('turnId' in r for r in budget['reservations'])
        report['allExecutedLiveCasesPassed'] = bool(report['cases']) and all(c.get('pass', False) for c in report['cases'])
        atomic_json(result_path, report)
        atomic_json(output/'latest.json', {'report': str(result_path)})
        print(json.dumps({'report': str(result_path), 'started': report['modelTurnsStartedThisRun'],
            'totalReserved': report['totalModelStartsReserved'], 'allLivePassed': report['allExecutedLiveCasesPassed'],
            'error': report.get('error'), 'globalUnchanged': report['globalConfigAndAuthUnchanged']}, ensure_ascii=False), flush=True)
    if report.get('error') or (args.live and not report['allExecutedLiveCasesPassed']):
        raise SystemExit(1)


if __name__ == '__main__':
    main()
