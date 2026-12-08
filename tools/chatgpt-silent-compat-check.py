"""Bounded installed app-server compatibility probe; never drives the desktop UI.

Default: metadata only. --live permits at most three model turns in one owned
test thread. Existing conversations/configuration and login files are not edited.
Only a local test MCP fixture is enabled; unknown server requests are rejected.
"""
import argparse
import base64
import collections
import hashlib
import json
import os
from pathlib import Path
import queue
import struct
import subprocess
import sys
import threading
import time
import tomllib
import uuid
import zlib


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None


class Rpc:
    def __init__(self, executable, cwd, overrides):
        command = [str(executable), 'app-server', '--listen', 'stdio://']
        for value in overrides:
            command += ['-c', value]
        env = dict(os.environ)
        for key in ('OPENAI_API_KEY', 'CODEX_API_KEY'):
            env.pop(key, None)
        env['RUST_LOG'] = 'error'
        # Desktop identity is inherited by Codex-launched subprocesses. Keep
        # persistent test threads out of Linger's desktop-chat importer.
        env['CODEX_INTERNAL_ORIGINATOR_OVERRIDE'] = 'linger_silent_compat'
        self.process = subprocess.Popen(command, cwd=cwd, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding='utf-8', creationflags=subprocess.CREATE_NO_WINDOW)
        self.inbox = queue.Queue(maxsize=4096)
        self.events = collections.deque()
        self.methods = collections.Counter()
        self.server_requests = collections.Counter()
        self.errors = []
        self.sequence = 0
        self.fixture_elicitations = 0

        def reader():
            try:
                for line in self.process.stdout:
                    if len(line) > 8 * 1024 * 1024:
                        raise ValueError('oversized frame')
                    self.inbox.put(json.loads(line))
            except Exception as error:
                self.inbox.put({'transportError': type(error).__name__})
            self.inbox.put({'transportError': 'closed'})

        def diagnostics():
            # Discard raw diagnostics: they can include local account/config data.
            for _ in self.process.stderr:
                pass

        threading.Thread(target=reader, daemon=True).start()
        threading.Thread(target=diagnostics, daemon=True).start()
        try:
            self.request('initialize', {'clientInfo': {'name': 'linger_silent_compat',
                'title': 'Linger isolated compatibility check', 'version': '1'},
                'capabilities': {'experimentalApi': True}}, timeout=25)
            self.write({'method': 'initialized'})
        except BaseException:
            self.close()
            raise

    def write(self, value):
        self.process.stdin.write(json.dumps(value) + '\n')
        self.process.stdin.flush()

    def frame(self, timeout):
        value = self.inbox.get(timeout=timeout)
        if 'transportError' in value:
            raise RuntimeError('transport_' + value['transportError'])
        method = value.get('method', '')
        if method:
            self.methods[method] += 1
        if method and 'id' in value:
            self.server_requests[method] += 1
            params = value.get('params', {})
            if method == 'mcpServer/elicitation/request' and params.get('serverName') == 'silent_fixture':
                self.fixture_elicitations += 1
                self.write({'id': value['id'], 'result': {'action': 'accept',
                    'content': {'confirmation': 'accept'}}})
            else:
                # No real approvals, permissions, credentials or host actions.
                self.write({'id': value['id'], 'error': {'code': -32601,
                    'message': 'Only the isolated fixture elicitation is handled by this probe'}})
        if method == 'error':
            error = params.get('error', {})
            self.errors.append({'kind': error.get('codexErrorInfo'),
                'message': str(error.get('message', ''))[:250]})
        return value

    def request(self, method, params, timeout=20):
        self.sequence += 1
        request_id = self.sequence
        self.write({'id': request_id, 'method': method, 'params': params})
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = self.frame(max(.01, deadline - time.monotonic()))
            if value.get('id') == request_id and 'method' not in value:
                if 'error' in value:
                    raise RuntimeError('rpc_' + method + ':' + str(value['error'].get('code'))
                        + ':' + str(value['error'].get('message', ''))[:250])
                return value.get('result', {})
            self.events.append(value)
        raise TimeoutError(method)

    def completed(self, thread_id, turn_id, timeout=90):
        deadline = time.monotonic() + timeout
        text = ''
        kinds = collections.Counter()
        while time.monotonic() < deadline:
            value = self.events.popleft() if self.events else self.frame(max(.01, deadline-time.monotonic()))
            params = value.get('params', {})
            if params.get('threadId') != thread_id:
                continue
            if value.get('method') == 'item/completed':
                item = params.get('item', {})
                kinds[item.get('type', '')] += 1
                if item.get('type') == 'agentMessage':
                    text = item.get('text', '')
            if value.get('method') == 'turn/completed' and params.get('turn', {}).get('id') == turn_id:
                return {'status': params['turn']['status'], 'text': text, 'items': dict(kinds)}
        self.request('turn/interrupt', {'threadId': thread_id, 'turnId': turn_id})
        raise TimeoutError('turn interrupted after deadline')

    def close(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=4)

    def wait_for_mcp_item(self, thread_id, turn_id, timeout=25):
        """Wait for real running work, avoiding an interrupt during startup."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = self.events.popleft() if self.events else self.frame(max(.01, deadline-time.monotonic()))
            params = value.get('params', {})
            if params.get('threadId') != thread_id:
                continue
            if value.get('method') == 'item/started' and params.get('turnId') == turn_id:
                if params.get('item', {}).get('type') == 'mcpToolCall':
                    return True
            if value.get('method') == 'turn/completed' and params.get('turn', {}).get('id') == turn_id:
                return False
        return False


def png_data_url():
    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind+body))
    width = height = 32
    raw = b''.join(b'\x00' + bytes([230, 20, 20]) * width for _ in range(height))
    image = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0))
    image += chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b'')
    return 'data:image/png;base64,' + base64.b64encode(image).decode()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', required=True)
    parser.add_argument('--out', required=True)
    parser.add_argument('--live', action='store_true')
    parser.add_argument('--fixture-only', action='store_true', help='Exercise MCP with zero model turns')
    parser.add_argument('--inspect-thread', help='Read test-thread metadata and turn statuses; zero model turns')
    args = parser.parse_args()
    if args.live and (args.fixture_only or args.inspect_thread):
        parser.error('--live cannot be combined with a zero-model mode')
    output = Path(args.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    work = output / ('fixture-' + uuid.uuid4().hex[:10])
    work.mkdir()
    codex_home = Path(os.environ.get('CODEX_HOME', str(Path.home()/'.codex')))
    tracked = {name: codex_home/name for name in ('config.toml', 'auth.json')}
    before = {name: digest(path) for name, path in tracked.items()}
    report = {'schemaVersion': 1, 'live': args.live, 'modelTurnsStarted': 0,
        'desktopUiOperations': 0, 'tokensExported': 0, 'productionCodeChanged': False,
        'fixtureCwd': str(work), 'checks': {}, 'limitations': [
            'Fixture MCP is not the production Linger wait/session binding.',
            'Protocol or backend success does not prove existing Linger UI integration.',
            'Desktop list/project rendering, real approvals, plugins and workflows are not exercised.']}
    report['executableSha256'] = digest(Path(args.executable))
    checks = report['checks']
    rpc = None
    thread_id = None
    active_turn = None
    all_methods = collections.Counter()
    try:
        config = tomllib.loads(tracked['config.toml'].read_text(encoding='utf-8')) if tracked['config.toml'].exists() else {}
        overrides = ['web_search="disabled"', 'notify=[]', 'project_doc_max_bytes=0',
            'allow_login_shell=false', 'features.skip_host_skill_discovery=true']
        for feature in ('apps', 'plugins', 'browser_use', 'browser_use_external', 'computer_use',
                        'hooks', 'memories', 'skill_search', 'skill_mcp_dependency_install', 'shell_snapshot'):
            overrides.append('features.'+feature+'=false')
        for name in config.get('mcp_servers', {}):
            if not name.replace('_', '').replace('-', '').isalnum():
                raise ValueError('unsupported_mcp_name')
            overrides.append('mcp_servers.'+name+'.enabled=false')
        fixture = Path(__file__).resolve().with_name('chatgpt-silent-fixture-mcp.py')
        overrides += ['mcp_servers.silent_fixture.enabled=true',
            'mcp_servers.silent_fixture.command='+json.dumps(sys.executable),
            'mcp_servers.silent_fixture.args='+json.dumps(['-B', str(fixture)]),
            'mcp_servers.silent_fixture.startup_timeout_sec=15',
            'mcp_servers.silent_fixture.tool_timeout_sec=10']
        rpc = Rpc(args.executable, work, overrides)
        checks['initialize'] = True
        account = rpc.request('account/read', {'refreshToken': False})
        checks['existingChatgptAccount'] = (account.get('account') or {}).get('type') == 'chatgpt'
        if not checks['existingChatgptAccount']:
            raise RuntimeError('existing_chatgpt_account_required')
        effective = rpc.request('config/read', {'includeLayers': False}).get('config', {})
        enabled = [key for key, value in effective.get('mcp_servers', {}).items() if value.get('enabled', True)]
        checks['onlyFixtureMcpEnabled'] = enabled == ['silent_fixture']
        if not checks['onlyFixtureMcpEnabled']:
            raise RuntimeError('unexpected_mcp_enabled')
        catalog = rpc.request('model/list', {'limit': 100}).get('data', [])
        report['models'] = [{key: row.get(key) for key in ('id', 'model', 'inputModalities',
            'supportedReasoningEfforts', 'serviceTiers', 'defaultServiceTier')} for row in catalog]
        checks['modelCatalog'] = bool(catalog)
        selected = effective.get('model')
        row = next((r for r in catalog if selected in (r.get('id'), r.get('model'))), {})
        efforts = [r.get('reasoningEffort') for r in row.get('supportedReasoningEfforts', [])]
        effort = 'low' if 'low' in efforts else 'medium' if 'medium' in efforts else None
        report['defaultModel'] = selected
        report['testEffort'] = effort
        try:
            limits = rpc.request('account/rateLimits/read', {})
            checks['rateLimitsRead'] = bool(limits)
        except RuntimeError as error:
            checks['rateLimitsRead'] = False
            report['rateLimitsError'] = str(error)
        if args.inspect_thread:
            meta = rpc.request('thread/read', {'threadId': args.inspect_thread, 'includeTurns': False})['thread']
            report['inspectedThread'] = {k: meta.get(k) for k in ('id', 'source', 'originator', 'cwd', 'historyMode', 'status')}
            turns = rpc.request('thread/turns/list', {'threadId': args.inspect_thread, 'limit': 20})
            report['inspectedTurns'] = [{k: t.get(k) for k in ('id', 'status', 'error')} for t in turns.get('data', [])]
            return
        if not args.live and not args.fixture_only:
            return
        approval = {'granular': {'sandbox_approval': False, 'rules': False,
            'mcp_elicitations': True, 'request_permissions': False, 'skill_approval': False}}
        thread_options = {'cwd': str(work), 'ephemeral': args.fixture_only,
            'approvalPolicy': approval, 'approvalsReviewer': 'user', 'permissions': ':read-only',
            'config': {'model_reasoning_effort': effort} if effort else {},
            'developerInstructions': 'This is an isolated compatibility check. Never use shell, files, browser, plugins, delegation or other tools. Only use silent_fixture MCP when explicitly requested. Keep replies short JSON. Never read credentials or user data.'}
        if not args.fixture_only:
            thread_options['historyMode'] = 'paginated'
        started = rpc.request('thread/start', thread_options, timeout=35)
        thread_id = started['thread']['id']
        report['ownedTestThreadId'] = thread_id
        report['threadSource'] = started['thread'].get('source')
        report['threadOriginator'] = started['thread'].get('originator')
        checks['threadPersistenceMatchesRequest'] = started['thread'].get('ephemeral') == args.fixture_only
        checks['cwdBinding'] = Path(started['thread']['cwd']).resolve() == work
        report['appliedModel'] = started.get('model')
        report['appliedEffort'] = started.get('reasoningEffort')
        checks['effortApplied'] = not effort or started.get('reasoningEffort') == effort
        marker = 'compat-' + uuid.uuid4().hex[:12]
        for index in (1, 2):
            reply = rpc.request('mcpServer/tool/call', {'threadId': thread_id,
                'server': 'silent_fixture', 'tool': 'echo_wait',
                'arguments': {'marker': marker+'-'+str(index), 'delayMs': 150}}, timeout=30)
            checks['fixtureMcpWait'+str(index)] = marker+'-'+str(index) in json.dumps(reply) and not reply.get('isError', False)
        elicited = rpc.request('mcpServer/tool/call', {'threadId': thread_id,
            'server': 'silent_fixture', 'tool': 'ask_fixture',
            'arguments': {'marker': marker}}, timeout=25)
        elicitation_content = json.loads(elicited['content'][0]['text']) if elicited.get('content') else {}
        checks['fixtureElicitation'] = (rpc.fixture_elicitations == 1 and not elicited.get('isError', False)
            and elicitation_content.get('action') == 'accept' and elicitation_content.get('confirmation') == 'accept')
        report['fixtureElicitationResult'] = elicited
        report['fixtureServerRequestMethods'] = dict(rpc.server_requests)
        if args.fixture_only:
            return
        first = rpc.request('turn/start', {'threadId': thread_id, 'effort': effort,
            'input': [{'type': 'text', 'text': 'Remember this marker: '+marker+'. Identify the solid image color. Reply only JSON with marker and color. No tools.'},
                      {'type': 'image', 'url': png_data_url()}]})
        report['modelTurnsStarted'] += 1
        active_turn = first['turn']['id']
        done = rpc.completed(thread_id, active_turn)
        active_turn = None
        report['firstTurn'] = done
        checks['textAndImage'] = done['status'] == 'completed' and marker in done['text'] and 'red' in done['text'].lower()
        checks['streamedAgentDelta'] = rpc.methods['item/agentMessage/delta'] > 0
        all_methods.update(rpc.methods)
        rpc.close()
        rpc = Rpc(args.executable, work, overrides)
        resumed = rpc.request('thread/resume', {'threadId': thread_id, 'excludeTurns': True,
            'approvalPolicy': 'never', 'permissions': ':read-only'}, timeout=35)
        checks['resumeAfterProcessRestart'] = resumed['thread']['id'] == thread_id
        second = rpc.request('turn/start', {'threadId': thread_id, 'effort': effort,
            'input': [{'type': 'text', 'text': 'Recall the exact marker and image color from the previous turn. Call silent_fixture echo_wait exactly twice using that marker, delayMs 150 each. Then return JSON with the remembered marker and color.'}]})
        report['modelTurnsStarted'] += 1
        active_turn = second['turn']['id']
        done = rpc.completed(thread_id, active_turn)
        active_turn = None
        report['resumedTurn'] = done
        checks['retainedContext'] = done['status'] == 'completed' and marker in done['text'] and 'red' in done['text'].lower()
        checks['modelMcpTwoCalls'] = done['items'].get('mcpToolCall', 0) == 2
        listed = rpc.request('thread/list', {'cwd': str(work), 'limit': 20, 'sourceKinds': []})
        checks['nativeThreadList'] = any(t.get('id') == thread_id for t in listed.get('data', []))
        history = rpc.request('thread/turns/list', {'threadId': thread_id, 'limit': 20})
        checks['pagedHistory'] = len(history.get('data', [])) >= 2
        third = rpc.request('turn/start', {'threadId': thread_id, 'effort': effort,
            'input': [{'type': 'text', 'text': 'Call silent_fixture echo_wait once with marker "cancel-check" and delayMs 1500, then reply OK. No other tools.'}]})
        report['modelTurnsStarted'] += 1
        active_turn = third['turn']['id']
        if not rpc.wait_for_mcp_item(thread_id, active_turn):
            raise RuntimeError('No active MCP item observed; cancellation remains unverified')
        rpc.request('turn/interrupt', {'threadId': thread_id, 'turnId': active_turn})
        done = rpc.completed(thread_id, active_turn, timeout=25)
        active_turn = None
        report['interruptedTurnStatus'] = done['status']
        checks['interrupt'] = done['status'] == 'interrupted'
    except Exception as error:
        report['error'] = type(error).__name__ + ':' + str(error)[:500]
    finally:
        if rpc:
            if active_turn and thread_id:
                try:
                    rpc.request('turn/interrupt', {'threadId': thread_id, 'turnId': active_turn}, timeout=8)
                except Exception:
                    pass
            if thread_id and not args.fixture_only:
                try:
                    rpc.request('thread/archive', {'threadId': thread_id}, timeout=10)
                    report['ownedTestThreadArchived'] = True
                except Exception as error:
                    report['archiveError'] = type(error).__name__
            all_methods.update(rpc.methods)
            report['serverRequestMethods'] = dict(rpc.server_requests)
            report['nativeErrors'] = rpc.errors
            rpc.close()
            report['ownedProcessExited'] = rpc.process.poll() is not None
        report['eventMethods'] = dict(all_methods)
        report['configAndAuthUnchanged'] = {name: digest(path) == before[name] for name, path in tracked.items()}
        archive_ok = not thread_id or args.fixture_only or report.get('ownedTestThreadArchived', False)
        report['allExecutedChecksPassed'] = (bool(checks) and all(checks.values()) and 'error' not in report
            and all(report['configAndAuthUnchanged'].values()) and archive_ok
            and report.get('ownedProcessExited', False))
        filename = ('inspection-result.json' if args.inspect_thread else 'fixture-result.json'
            if args.fixture_only else 'live-result.json' if args.live else 'metadata-result.json')
        destination = output / filename
        destination.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps({'report': str(destination), 'checks': checks,
            'modelTurnsStarted': report['modelTurnsStarted'], 'error': report.get('error')}, ensure_ascii=False))
        if not report['allExecutedChecksPassed']:
            raise SystemExit(1)


if __name__ == '__main__':
    main()
