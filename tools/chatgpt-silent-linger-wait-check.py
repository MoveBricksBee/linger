"""Zero-model tests of the real Linger stdio script against a private TCP bridge.

The production bridge port is never used. Each case owns a loopback listener,
an explicit port file, and a byte-identical copy of the shipped MCP script.
No existing chat, production wait, configuration, or login is accessed.
"""
import argparse
import collections
import ctypes
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import socket
import subprocess
import threading
import time
import tomllib
import uuid


WORKSPACE = Path(__file__).resolve().parent.parent
SOURCE = WORKSPACE / 'src-tauri/resources/mcp/linger_mcp_bridge.js'
DEFAULT_OUT = WORKSPACE / '.linger-recon/silent-compat-20261027/linger-wait'
PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j2ZkAAAAASUVORK5CYII='


class FakeBridge:
    def __init__(self, directory):
        self.directory = directory
        self.condition = threading.Condition()
        self.events = []
        self.connections = {}
        self.closed = set()
        self.stopped = threading.Event()
        self.listener = socket.socket()
        self.listener.bind(('127.0.0.1', 0))
        self.listener.listen()
        self.listener.settimeout(.1)
        self.port = self.listener.getsockname()[1]
        self.port_file = directory / 'isolated-bridge.port'
        self.port_file.write_text(str(self.port), encoding='ascii')
        self.accept_thread = threading.Thread(target=self.accept, daemon=True)
        self.accept_thread.start()

    def accept(self):
        while not self.stopped.is_set():
            try:
                connection, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with self.condition:
                key = len(self.connections) + 1
                self.connections[key] = connection
            threading.Thread(target=self.read, args=(key, connection), daemon=True).start()

    def read(self, key, connection):
        try:
            with connection.makefile('r', encoding='utf-8', newline='\n') as reader:
                for line in reader:
                    frame = json.loads(line)
                    with self.condition:
                        self.events.append({'connection': key, 'frame': frame})
                        self.condition.notify_all()
        except (OSError, ValueError):
            pass
        finally:
            with self.condition:
                self.closed.add(key)
                self.condition.notify_all()

    def wait(self, kind, request=None, session=None, after=0, timeout=4):
        deadline = time.monotonic() + timeout
        with self.condition:
            while True:
                for event in self.events[after:]:
                    frame = event['frame']
                    payload = frame.get('payload', {})
                    if frame.get('type') != kind:
                        continue
                    if request is not None and payload.get('requestId') != request:
                        continue
                    if session is not None and payload.get('sessionId') != session:
                        continue
                    return event
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('private bridge did not receive ' + kind)
                self.condition.wait(remaining)

    def send(self, event, frame):
        self.connections[event['connection']].sendall((json.dumps(frame) + '\n').encode('utf-8'))

    def resolve(self, event, text, session=None, images=None):
        payload = {'text': text, 'images': images or []}
        if session:
            payload['sessionId'] = session
        self.send(event, {'type': 'resolve', 'requestId': event['frame']['payload']['requestId'], 'payload': payload})

    def cancel(self, event, reason='isolated app cancellation'):
        request = event['frame']['payload']['requestId']
        self.send(event, {'type': 'waitCancel', 'payload': {'requestId': request, 'reason': reason}})

    def count(self, kind):
        with self.condition:
            return sum(event['frame'].get('type') == kind for event in self.events)

    def close_connection(self, key):
        connection = self.connections[key]
        try:
            connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        connection.close()

    def all_closed(self, timeout=3):
        deadline = time.monotonic() + timeout
        with self.condition:
            while set(self.connections) - self.closed:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self.condition.wait(remaining)
        return True

    def stop(self):
        self.stopped.set()
        self.listener.close()
        for key in list(self.connections):
            self.close_connection(key)
        self.accept_thread.join(timeout=1)


class Stdio:
    def __init__(self, node, directory, bridge, overrides=None):
        self.condition = threading.Condition()
        self.frames = []
        self.consumed = set()
        self.stderr = []
        self.invalid_stdout = []
        self.directory = directory
        self.script = directory / 'linger_mcp_bridge.js'
        shutil.copyfile(SOURCE, self.script)
        env = dict(os.environ)
        env.update({'LINGER_BRIDGE_PORT_FILE': str(bridge.port_file),
            'LINGER_CLIENT_ENGINE': 'chatgpt', 'LINGER_BIND_ID': 'isolated-test-bind',
            'LINGER_CALL_LEASE_MS': '5000', 'LINGER_RENEW_GRACE_MS': '2000',
            'LINGER_RECONNECT_POLL_MS': '40', 'LINGER_RECONNECT_GIVE_UP_MS': '800',
            'WORKSPACE_FOLDER_PATHS': str(directory)})
        env.update(overrides or {})
        flags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
        self.process = subprocess.Popen([node, str(self.script)], cwd=directory, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding='utf-8', creationflags=flags)

        def reader():
            for line in self.process.stdout:
                try:
                    frame = json.loads(line)
                    assert isinstance(frame, dict) and line.endswith('\n')
                    assert 'Content-Length:' not in line
                    with self.condition:
                        self.frames.append(frame)
                        self.condition.notify_all()
                except (ValueError, AssertionError):
                    self.invalid_stdout.append(line[:120])

        def diagnostics():
            for line in self.process.stderr:
                self.stderr.append(line.rstrip())

        threading.Thread(target=reader, daemon=True).start()
        threading.Thread(target=diagnostics, daemon=True).start()
        self.send({'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-11-25',
            'capabilities': {}, 'clientInfo': {'name': 'codex-isolated-compat', 'version': '1'}}})
        self.initialized = self.response(1)['result']
        self.send({'method': 'notifications/initialized'})

    def send(self, frame):
        self.process.stdin.write(json.dumps({'jsonrpc': '2.0', **frame}) + '\n')
        self.process.stdin.flush()

    def call(self, request_id, args):
        self.send({'id': request_id, 'method': 'tools/call', 'params': {
            'name': 'wait_for_user_input', 'arguments': args}})

    def response(self, request_id, timeout=4):
        deadline = time.monotonic() + timeout
        with self.condition:
            while True:
                for index, frame in enumerate(self.frames):
                    if index not in self.consumed and frame.get('id') == request_id:
                        self.consumed.add(index)
                        return frame
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError('stdio did not answer request ' + str(request_id))
                self.condition.wait(remaining)

    def has_response(self, request_id):
        with self.condition:
            return any(frame.get('id') == request_id for frame in self.frames)

    def ping(self, request_id=900):
        self.send({'id': request_id, 'method': 'ping'})
        assert self.response(request_id)['result'] == {}

    def close(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=4)
                raise AssertionError('stdio did not exit on EOF')
        assert self.process.returncode == 0
        assert not self.invalid_stdout


def args(message, session=None, **extra):
    value = {'message': message, 'followups': ['检查隔离会话绑定', '核对等待续接结果'], **extra}
    if session:
        value['sessionId'] = session
    return value


def result(node, request_id):
    response = node.response(request_id)
    assert 'error' not in response, response
    return response['result']


def success(value, text, session=None):
    assert not value.get('isError'), value
    assert value['content'][0] == {'type': 'text', 'text': text}
    assert value['structuredContent']['text'] == text
    if session:
        assert value['structuredContent']['sessionId'] == session


def handshake(node, bridge):
    assert node.initialized['protocolVersion'] == '2025-11-25'
    assert node.initialized['serverInfo']['name'] == 'linger'
    assert 'complete answer' in node.initialized['instructions']
    node.send({'id': 2, 'method': 'tools/list'})
    tool = node.response(2)['result']['tools'][0]
    assert tool['name'] == 'wait_for_user_input'
    assert set(tool['inputSchema']['required']) == {'message', 'followups'}
    assert 'sessionId' in tool['outputSchema']['properties']
    node.ping()


def parallel_and_adoption(node, bridge):
    node.call(2, args('identical assistant answer', title='isolated-left'))
    node.call(3, args('identical assistant answer', title='isolated-right'))
    first = bridge.wait('waitRequest')
    second = bridge.wait('waitRequest', after=bridge.events.index(first) + 1)
    left, right = first['frame']['payload'], second['frame']['payload']
    assert left['sessionAuto'] and right['sessionAuto']
    assert left['sessionId'] != right['sessionId']
    assert left['requestId'] != right['requestId']
    assert left['bindId'] == 'isolated-test-bind' and left['mcpClient'] == 'chatgpt'
    by_title = {event['frame']['payload']['title']: event for event in (first, second)}
    assert set(by_title) == {'isolated-left', 'isolated-right'}
    # Resolve reverse connection order; MCP IDs must receive their own bound reply.
    for event in (second, first):
        is_left = event['frame']['payload']['title'] == 'isolated-left'
        bridge.resolve(event, 'left isolated user reply' if is_left else 'right isolated user reply',
                       session='chatgpt-isolated-adopted' if is_left else None)
    adopted = result(node, 2)
    right_result = result(node, 3)
    success(adopted, 'left isolated user reply', 'chatgpt-isolated-adopted')
    success(right_result, 'right isolated user reply', by_title['isolated-right']['frame']['payload']['sessionId'])
    assert adopted['structuredContent']['requestId'] == by_title['isolated-left']['frame']['payload']['requestId']
    assert right_result['structuredContent']['requestId'] == by_title['isolated-right']['frame']['payload']['requestId']
    assert adopted['structuredContent']['sessionId'] == 'chatgpt-isolated-adopted'
    assert any('chatgpt-isolated-adopted' in item.get('text', '') for item in adopted['content'][1:])
    node.call(4, args('new answer in adopted session', 'chatgpt-isolated-adopted'))
    pending = bridge.wait('waitRequest', session='chatgpt-isolated-adopted')
    assert pending['frame']['payload']['sessionAuto'] is False
    bridge.resolve(pending, 'adopted reply')
    success(result(node, 4), 'adopted reply', 'chatgpt-isolated-adopted')


def two_followups(node, bridge):
    session = 'chatgpt-isolated-followups'
    for turn in range(2):
        checkpoint = len(bridge.events)
        node.call(2 + turn, args('assistant answer ' + str(turn), session))
        event = bridge.wait('waitRequest', session=session, after=checkpoint)
        assert event['frame']['payload']['message'] == 'assistant answer ' + str(turn)
        assert event['frame']['payload']['followups'] == args('x')['followups']
        bridge.resolve(event, 'user follow-up ' + str(turn))
        success(result(node, 2 + turn), 'user follow-up ' + str(turn), session)
    checkpoint = len(bridge.events)
    node.call(4, args('assistant answer 2', session))
    event = bridge.wait('waitRequest', session=session, after=checkpoint)
    assert event['frame']['payload']['message'] == 'assistant answer 2'
    node.ping()
    assert not node.has_response(4)


def renew(node, bridge):
    value = args('renew without duplicate answer', 'chatgpt-isolated-renew')
    node.call(2, value)
    first = bridge.wait('waitRequest')
    request = first['frame']['payload']['requestId']
    handback = result(node, 2)
    assert handback['structuredContent']['renew'] is True
    assert handback['structuredContent']['text'] == '__TIMEOUT_RENEW__'
    assert handback['structuredContent']['renewCount'] == 1
    assert handback['content'][0]['text'].startswith('__TIMEOUT_RENEW__')
    assert not handback.get('isError')
    node.call(3, value)
    resumed = bridge.wait('waitRenew', request=request)
    assert resumed['connection'] == first['connection']
    assert resumed['frame']['payload']['message'] == value['message']
    assert bridge.count('waitRequest') == 1
    bridge.resolve(first, 'reply after keep-alive')
    success(result(node, 3), 'reply after keep-alive', value['sessionId'])


def parked_reply(node, bridge):
    value = args('parked renewal answer', 'chatgpt-isolated-parked')
    node.call(2, value)
    first = bridge.wait('waitRequest')
    assert result(node, 2)['structuredContent']['renew'] is True
    bridge.resolve(first, 'user reply while detached')
    time.sleep(.55)
    assert bridge.count('waitCancel') == 0
    node.call(3, value)
    success(result(node, 3), 'user reply while detached', value['sessionId'])
    assert bridge.count('waitRequest') == 1


def client_cancel(node, bridge):
    for request_id in (2, 3):
        checkpoint = len(bridge.events)
        node.call(request_id, args('cancel pending ' + str(request_id), 'chatgpt-isolated-cancel'))
        first = bridge.wait('waitRequest', after=checkpoint)
        request = first['frame']['payload']['requestId']
        node.send({'method': 'notifications/cancelled', 'params': {
            'requestId': request_id if request_id == 2 else str(request_id), 'reason': 'isolated stop'}})
        cancelled = bridge.wait('waitCancel', request=request)
        assert cancelled['frame']['payload']['sessionId'] == 'chatgpt-isolated-cancel'
        node.ping(900 + request_id)
        assert not node.has_response(request_id)


def app_cancel(node, bridge):
    node.call(2, args('app refuses isolated wait', 'chatgpt-isolated-appcancel'))
    first = bridge.wait('waitRequest')
    bridge.cancel(first, 'isolated-project-boundary-denied')
    value = result(node, 2)
    assert value['isError'] is True
    assert 'isolated-project-boundary-denied' in value['content'][0]['text']


def deadline(node, bridge):
    node.call(2, args('deadline wait', 'chatgpt-isolated-deadline', deadlineMs=200))
    first = bridge.wait('waitRequest')
    value = result(node, 2)
    assert value['isError'] is True and 'deadline' in value['content'][0]['text']
    bridge.wait('waitCancel', request=first['frame']['payload']['requestId'])


def grace_expiry(node, bridge):
    node.call(2, args('unattached renewal', 'chatgpt-isolated-grace'))
    first = bridge.wait('waitRequest')
    assert result(node, 2)['structuredContent']['renew'] is True
    bridge.wait('waitCancel', request=first['frame']['payload']['requestId'])
    node.ping()
    assert sum(frame.get('id') == 2 for frame in node.frames) == 1


def reconnect(node, bridge):
    node.call(2, args('reconnect isolated wait', 'chatgpt-isolated-reconnect'))
    first = bridge.wait('waitRequest')
    request = first['frame']['payload']['requestId']
    checkpoint = len(bridge.events)
    bridge.close_connection(first['connection'])
    resumed = bridge.wait('waitRequest', request=request, after=checkpoint)
    assert resumed['connection'] != first['connection']
    assert resumed['frame']['payload']['sessionId'] == first['frame']['payload']['sessionId']
    bridge.resolve(resumed, 'reply after private bridge reconnect')
    success(result(node, 2), 'reply after private bridge reconnect', 'chatgpt-isolated-reconnect')


def wait_during_restart(node, bridge):
    # The explicit profile disappears during restart. A cwd discovery file
    # belonging to another listener must not receive either wait.
    bridge.port_file.unlink()
    (bridge.directory / '.linger-port').write_text(str(bridge.port), encoding='ascii')
    node.call(2, args('wait first opened during restart', 'chatgpt-isolated-restart'))
    node.call(3, args('cancel while the profile is absent', 'chatgpt-isolated-cancel'))
    node.send({'method': 'notifications/cancelled', 'params': {'requestId': 3}})
    node.ping()
    time.sleep(.15)
    assert not node.has_response(2) and not node.has_response(3)
    assert bridge.count('waitRequest') == 0

    replacement = FakeBridge(bridge.directory)
    try:
        assert replacement.port != bridge.port
        waiting = replacement.wait('waitRequest', session='chatgpt-isolated-restart')
        replacement.resolve(waiting, 'reply after the profile returned')
        success(result(node, 2), 'reply after the profile returned', 'chatgpt-isolated-restart')
        assert replacement.count('waitRequest') == 1
        assert bridge.count('waitRequest') == 0
    finally:
        replacement.stop()


def image_reply(node, bridge):
    node.call(2, args('isolated image reply', 'chatgpt-isolated-image'))
    first = bridge.wait('waitRequest')
    bridge.resolve(first, 'image-bearing reply', images=[{'dataUrl': 'data:image/png;base64,'+PNG}])
    value = result(node, 2)
    success(value, 'image-bearing reply', 'chatgpt-isolated-image')
    assert value['content'][1] == {'type': 'image', 'mimeType': 'image/png', 'data': PNG}


def superseded(node, bridge):
    node.call(2, args('isolated superseded wait', 'chatgpt-isolated-superseded'))
    bridge.resolve(bridge.wait('waitRequest'), '__WAIT_SUPERSEDED__')
    value = result(node, 2)
    success(value, '__WAIT_SUPERSEDED__', 'chatgpt-isolated-superseded')
    assert len(value['content']) == 1


def eof_pending(node, bridge):
    node.call(2, args('EOF pending wait', 'chatgpt-isolated-eof'))
    bridge.wait('waitRequest')
    node.close()
    assert bridge.all_closed()
    assert not node.has_response(2)


CASES = [
    ('handshake_and_tool_contract', handshake, {}),
    ('parallel_sessions_and_adopted_binding', parallel_and_adoption, {}),
    ('two_followups_and_rearmed_wait', two_followups, {}),
    ('keepalive_same_socket_renewal', renew, {'LINGER_CALL_LEASE_MS': '250'}),
    ('detached_reply_survives_grace', parked_reply, {'LINGER_CALL_LEASE_MS': '200', 'LINGER_RENEW_GRACE_MS': '300'}),
    ('client_cancel_number_and_string_id', client_cancel, {}),
    ('app_cancel_preserves_reason', app_cancel, {}),
    ('deadline_cancels_bridge_wait', deadline, {}),
    ('renewal_grace_cancels_unclaimed_wait', grace_expiry, {'LINGER_CALL_LEASE_MS': '200', 'LINGER_RENEW_GRACE_MS': '250'}),
    ('disconnect_reconnect_preserves_identity', reconnect, {}),
    ('first_wait_survives_profile_restart', wait_during_restart, {}),
    ('reply_image_becomes_mcp_image_content', image_reply, {}),
    ('superseded_does_not_rearm_instruction', superseded, {}),
    ('EOF_closes_pending_and_keepalive_sockets', eof_pending, {}),
]


class NativeRpc:
    """Private installed app-server process; no model-turn API is exposed here."""
    def __init__(self, executable, directory, overrides):
        command = [executable, 'app-server', '--listen', 'stdio://']
        for override in overrides:
            command += ['-c', override]
        env = dict(os.environ)
        for key in ('OPENAI_API_KEY', 'CODEX_API_KEY'):
            env.pop(key, None)
        env['RUST_LOG'] = 'error'
        flags = subprocess.CREATE_NO_WINDOW if os.name == 'nt' else 0
        self.process = subprocess.Popen(command, cwd=directory, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding='utf-8', creationflags=flags)
        self.job = None
        if os.name == 'nt':
            # Guard only this freshly created process and its future MCP children.
            # Closing the private job is a cleanup backstop, never a host-wide kill.
            from ctypes import wintypes
            class BasicLimits(ctypes.Structure):
                _fields_ = [('process_time', ctypes.c_longlong), ('job_time', ctypes.c_longlong),
                    ('flags', wintypes.DWORD), ('minimum_working_set', ctypes.c_size_t),
                    ('maximum_working_set', ctypes.c_size_t), ('active_processes', wintypes.DWORD),
                    ('affinity', ctypes.c_size_t), ('priority', wintypes.DWORD), ('scheduling', wintypes.DWORD)]
            class IoCounters(ctypes.Structure):
                _fields_ = [(name, ctypes.c_ulonglong) for name in ('read_ops', 'write_ops', 'other_ops', 'read_bytes', 'write_bytes', 'other_bytes')]
            class ExtendedLimits(ctypes.Structure):
                _fields_ = [('basic', BasicLimits), ('io', IoCounters),
                    ('process_memory', ctypes.c_size_t), ('job_memory', ctypes.c_size_t),
                    ('peak_process_memory', ctypes.c_size_t), ('peak_job_memory', ctypes.c_size_t)]
            self.kernel = ctypes.WinDLL('kernel32', use_last_error=True)
            self.kernel.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
            self.kernel.CreateJobObjectW.restype = wintypes.HANDLE
            self.kernel.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
            self.kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
            self.kernel.CloseHandle.argtypes = [wintypes.HANDLE]
            self.job = self.kernel.CreateJobObjectW(None, None)
            limits = ExtendedLimits()
            limits.basic.flags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (not self.job or not self.kernel.SetInformationJobObject(self.job, 9, ctypes.byref(limits), ctypes.sizeof(limits))
                    or not self.kernel.AssignProcessToJobObject(self.job, wintypes.HANDLE(int(self.process._handle)))):
                error = ctypes.get_last_error()
                self.process.terminate()
                self.process.wait(timeout=5)
                self.release_job()
                raise OSError(error, 'Cannot establish private native-process cleanup job')
        self.inbox = queue.Queue()
        self.responses = {}
        self.events = []
        self.diagnostics = []
        self.methods = collections.Counter()
        self.next_id = 1

        def reader():
            try:
                for line in self.process.stdout:
                    self.inbox.put(json.loads(line))
            except ValueError:
                self.inbox.put({'transportError': 'invalid_json'})
            self.inbox.put({'transportError': 'closed'})

        def discard_diagnostics():
            for line in self.process.stderr:
                if any(word in line.lower() for word in ('access_token', 'authorization:', 'bearer', 'api_key', 'password', 'secret')):
                    line = '[redacted diagnostic]'
                self.diagnostics.append(line.rstrip()[:400])

        threading.Thread(target=reader, daemon=True).start()
        threading.Thread(target=discard_diagnostics, daemon=True).start()
        try:
            self.request('initialize', {'clientInfo': {'name': 'linger_isolated_wait_compat',
                'title': 'Linger isolated wait compatibility', 'version': '1'},
                'capabilities': {'experimentalApi': True}})
            self.write({'method': 'initialized'})
        except BaseException:
            try:
                try:
                    self.close()
                except Exception:
                    pass
            finally:
                self.release_job()
            raise

    def write(self, value):
        self.process.stdin.write(json.dumps(value) + '\n')
        self.process.stdin.flush()

    def send(self, method, params):
        assert method != 'turn/start', 'This probe cannot start model turns'
        request_id = self.next_id
        self.next_id += 1
        self.methods[method] += 1
        self.write({'id': request_id, 'method': method, 'params': params})
        return request_id

    def response(self, request_id, timeout=30):
        deadline = time.monotonic() + timeout
        while request_id not in self.responses:
            value = self.inbox.get(timeout=max(.01, deadline-time.monotonic()))
            if 'transportError' in value:
                raise RuntimeError('native transport ' + value['transportError'] + ': ' + ' | '.join(self.diagnostics[-3:]))
            if value.get('method'):
                self.events.append({'method': value['method']})
                if 'id' in value:
                    self.write({'id': value['id'], 'error': {'code': -32601,
                        'message': 'No interactive or host requests in this isolated wait probe'}})
            elif 'id' in value:
                self.responses[value['id']] = value
            if time.monotonic() >= deadline and request_id not in self.responses:
                raise TimeoutError('native RPC response timeout')
        value = self.responses.pop(request_id)
        if 'error' in value:
            raise RuntimeError('native RPC ' + json.dumps(value['error'])[:300])
        return value.get('result', {})

    def request(self, method, params):
        return self.response(self.send(method, params))

    def call_wait(self, thread_id, arguments):
        return self.send('mcpServer/tool/call', {'threadId': thread_id,
            'server': 'linger_isolated', 'tool': 'wait_for_user_input', 'arguments': arguments})

    def close(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=5)
                raise AssertionError('native app-server did not exit on EOF')
        assert self.process.returncode == 0, 'native app-server exit '+str(self.process.returncode)

    def release_job(self):
        if self.job:
            self.kernel.CloseHandle(self.job)
            self.job = None


def native_wait_check(executable, node_executable, output, source_hash):
    """Real native MCP calls, isolated fake app bridge, and zero model turns."""
    directory = output / 'native-app-server'
    directory.mkdir()
    bridge = FakeBridge(directory)
    script = directory/'linger_mcp_bridge.js'
    shutil.copyfile(SOURCE, script)
    assert hashlib.sha256(script.read_bytes()).hexdigest() == source_hash
    home = Path(os.environ.get('CODEX_HOME', str(Path.home()/'.codex')))
    tracked = {name: home/name for name in ('config.toml', 'auth.json')}
    before = {name: hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
              for name, path in tracked.items()}
    nonce = 'isolated-native-' + uuid.uuid4().hex
    config = tomllib.loads(tracked['config.toml'].read_text(encoding='utf-8')) if tracked['config.toml'].is_file() else {}
    overrides = ['web_search="disabled"', 'notify=[]', 'project_doc_max_bytes=0',
                 'allow_login_shell=false', 'features.skip_host_skill_discovery=true']
    for feature in ('apps', 'plugins', 'browser_use', 'browser_use_external', 'computer_use',
                    'hooks', 'memories', 'skill_search', 'skill_mcp_dependency_install', 'shell_snapshot'):
        overrides.append('features.'+feature+'=false')
    for name in config.get('mcp_servers', {}):
        if not name.replace('_', '').replace('-', '').isalnum():
            raise ValueError('unsupported MCP configuration key')
        overrides.append('mcp_servers.'+name+'.enabled=false')
    overrides += ['mcp_servers.linger_isolated.enabled=true',
        'mcp_servers.linger_isolated.command='+json.dumps(node_executable),
        'mcp_servers.linger_isolated.args='+json.dumps([str(script)]),
        'mcp_servers.linger_isolated.startup_timeout_sec=15',
        'mcp_servers.linger_isolated.tool_timeout_sec=10']
    for key, value in {'LINGER_BRIDGE_PORT_FILE': str(bridge.port_file),
                       'LINGER_CLIENT_ENGINE': 'chatgpt', 'LINGER_BIND_ID': nonce,
                       'LINGER_CALL_LEASE_MS': '2000', 'LINGER_RENEW_GRACE_MS': '2000',
                       'WORKSPACE_FOLDER_PATHS': str(directory)}.items():
        overrides.append('mcp_servers.linger_isolated.env.'+key+'='+json.dumps(value))
    checks = {}
    entry = {'name': 'native_app_server_real_linger_wait', 'passed': False, 'checks': checks,
             'modelTurnsStarted': 0, 'executableSha256': hashlib.sha256(Path(executable).read_bytes()).hexdigest()}
    rpc = None
    try:
        rpc = NativeRpc(executable, directory, overrides)
        account = rpc.request('account/read', {'refreshToken': False})
        checks['existingChatgptAccount'] = (account.get('account') or {}).get('type') == 'chatgpt'
        assert checks['existingChatgptAccount']
        effective = rpc.request('config/read', {'includeLayers': False}).get('config', {})
        enabled = [name for name, spec in effective.get('mcp_servers', {}).items() if spec.get('enabled', True)]
        checks['onlyIsolatedMcpEnabled'] = enabled == ['linger_isolated']
        assert checks['onlyIsolatedMcpEnabled'], 'unexpected MCP server enabled'
        threads = []
        for _ in range(2):
            started = rpc.request('thread/start', {'cwd': str(directory), 'ephemeral': True,
                'permissions': ':read-only', 'approvalPolicy': 'never', 'dynamicTools': [],
                'developerInstructions': 'This is a zero-model transport probe. No model turn will be started.'})
            threads.append(started['thread']['id'])
        checkpoint = len(bridge.events)
        call_a = rpc.call_wait(threads[0], args('native identical answer', title='native-a'))
        call_b = rpc.call_wait(threads[1], args('native identical answer', title='native-b'))
        first = bridge.wait('waitRequest', after=checkpoint, timeout=15)
        second = bridge.wait('waitRequest', after=bridge.events.index(first)+1, timeout=15)
        by_title = {event['frame']['payload']['title']: event for event in (first, second)}
        assert set(by_title) == {'native-a', 'native-b'}
        assert all(event['frame']['payload']['bindId'] == nonce for event in (first, second))
        checks['parallelNativeThreadsDistinctSessions'] = (first['frame']['payload']['sessionId'] != second['frame']['payload']['sessionId'])
        assert checks['parallelNativeThreadsDistinctSessions']
        bridge.resolve(by_title['native-b'], 'native B isolated reply')
        bridge.resolve(by_title['native-a'], 'native A reply 0', session='chatgpt-isolated-native-adopted')
        success(rpc.response(call_b), 'native B isolated reply', by_title['native-b']['frame']['payload']['sessionId'])
        success(rpc.response(call_a), 'native A reply 0', 'chatgpt-isolated-native-adopted')
        checks['nativeReverseRepliesAndAdoptedSession'] = True
        for round_number in (1, 2):
            checkpoint = len(bridge.events)
            call = rpc.call_wait(threads[0], args('native A answer '+str(round_number), 'chatgpt-isolated-native-adopted'))
            pending = bridge.wait('waitRequest', after=checkpoint, timeout=10)
            assert pending['frame']['payload']['sessionId'] == 'chatgpt-isolated-native-adopted'
            assert pending['frame']['payload']['sessionAuto'] is False
            bridge.resolve(pending, 'native A reply '+str(round_number))
            success(rpc.response(call), 'native A reply '+str(round_number), 'chatgpt-isolated-native-adopted')
        checks['nativeTwoFollowupsPreserveSession'] = True
        value = args('native keep-alive answer', 'chatgpt-isolated-native-renew')
        checkpoint = len(bridge.events)
        call = rpc.call_wait(threads[0], value)
        pending = bridge.wait('waitRequest', after=checkpoint)
        handback = rpc.response(call)
        assert handback['structuredContent']['renew'] is True
        assert handback['structuredContent']['text'] == '__TIMEOUT_RENEW__'
        assert not handback.get('isError')
        call = rpc.call_wait(threads[0], value)
        reattached = bridge.wait('waitRenew', request=pending['frame']['payload']['requestId'])
        assert reattached['connection'] == pending['connection']
        bridge.resolve(pending, 'native reply after renewal')
        success(rpc.response(call), 'native reply after renewal', value['sessionId'])
        checks['nativeLeaseRenewalSameSocket'] = True
        checkpoint = len(bridge.events)
        call = rpc.call_wait(threads[0], args('native app refusal', 'chatgpt-isolated-native-cancel'))
        pending = bridge.wait('waitRequest', after=checkpoint)
        bridge.cancel(pending, 'isolated-native-app-cancel')
        refused = rpc.response(call)
        assert refused['isError'] is True and 'isolated-native-app-cancel' in refused['content'][0]['text']
        checks['nativeAppCancelIsError'] = True
        checkpoint = len(bridge.events)
        call = rpc.call_wait(threads[0], args('native deadline', 'chatgpt-isolated-native-deadline', deadlineMs=150))
        pending = bridge.wait('waitRequest', after=checkpoint)
        expired = rpc.response(call)
        assert expired['isError'] is True and 'deadline' in expired['content'][0]['text']
        bridge.wait('waitCancel', request=pending['frame']['payload']['requestId'])
        checks['nativeDeadlineCancelsBridgeWait'] = True
        checks['noModelTurnApiCalled'] = rpc.methods['turn/start'] == 0
    except Exception as error:
        entry['error'] = type(error).__name__ + ': ' + str(error)[:400]
    finally:
        if rpc:
            entry['nativeRequestMethods'] = dict(rpc.methods)
            entry['nativeEventMethods'] = dict(collections.Counter(event['method'] for event in rpc.events))
            try:
                rpc.close()
                checks['nativeProcessExitedNormally'] = True
            except Exception as error:
                entry['cleanupError'] = type(error).__name__ + ': ' + str(error)[:200]
                checks['nativeProcessExitedNormally'] = False
            checks['nativeMcpSocketsClosedOnEOF'] = bridge.all_closed(timeout=5)
            rpc.release_job()
            checks['ownedNativeTreeSocketsClosedAfterCleanup'] = bridge.all_closed(timeout=3)
        checks['configAndAuthUnchanged'] = all(
            (hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None) == before[name]
            for name, path in tracked.items())
        entry['bridgeFrameCounts'] = dict(collections.Counter(e['frame'].get('type') for e in bridge.events))
        (directory/'bridge-frames.json').write_text(json.dumps(bridge.events, ensure_ascii=False, indent=2), encoding='utf-8')
        bridge.stop()
        entry['passed'] = bool(checks) and all(checks.values()) and 'error' not in entry and 'cleanupError' not in entry
    return entry


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', default=str(DEFAULT_OUT))
    parser.add_argument('--node', default=shutil.which('node'))
    parser.add_argument('--native-executable', help='Also wrap the real Linger MCP in a private native app-server; zero model turns')
    parser.add_argument('--native-only', action='store_true', help='Only run the zero-model native wrapper stage')
    cli = parser.parse_args()
    if not cli.node:
        parser.error('node executable not found')
    if cli.native_only and not cli.native_executable:
        parser.error('--native-only requires --native-executable')
    output = Path(cli.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    run = output / ('run-' + uuid.uuid4().hex[:10])
    run.mkdir()
    probe_source = Path(__file__).resolve().read_bytes()
    (run/'probe-source.py').write_bytes(probe_source)
    report = {'schemaVersion': 1, 'sourceScript': str(SOURCE),
        'sourceSha256': hashlib.sha256(SOURCE.read_bytes()).hexdigest(),
        'probeSourceSha256': hashlib.sha256(probe_source).hexdigest(),
        'modelTurnsStarted': 0, 'productionBridgeConnections': 0,
        'productionFilesChanged': False, 'tests': [], 'limitations': [
            'Uses actual Linger MCP stdio bytes and a fake private app-side TCP bridge.',
            'Does not exercise the real Linger Rust store/session adoption/phone transport or current production waits.',
            'Model behavior is not exercised. Native app-server transport is tested only when --native-executable is provided.',
            'EOF confirms socket closure; cleanup of production Rust queue entries is outside this fake-bridge test.']}
    for name, check, overrides in ([] if cli.native_only else CASES):
        directory = run / name
        directory.mkdir()
        bridge = FakeBridge(directory)
        node = None
        started = time.monotonic()
        entry = {'name': name, 'passed': False}
        try:
            node = Stdio(cli.node, directory, bridge, overrides)
            assert hashlib.sha256(node.script.read_bytes()).hexdigest() == report['sourceSha256']
            check(node, bridge)
            node.close()
            assert bridge.all_closed(), 'owned stdio sockets remained open'
            entry['passed'] = True
        except Exception as error:
            entry['error'] = type(error).__name__ + ': ' + str(error)[:400]
        finally:
            if node:
                try:
                    node.close()
                except Exception as error:
                    entry['passed'] = False
                    entry['cleanupError'] = type(error).__name__ + ': ' + str(error)[:200]
                entry['stdioExitCode'] = node.process.poll()
                (directory/'stdio-frames.json').write_text(json.dumps(node.frames, ensure_ascii=False, indent=2), encoding='utf-8')
                (directory/'stdio-stderr.txt').write_text('\n'.join(node.stderr), encoding='utf-8')
            entry['bridgeConnections'] = len(bridge.connections)
            entry['bridgeFrameCounts'] = dict(collections.Counter(e['frame'].get('type') for e in bridge.events))
            (directory/'bridge-frames.json').write_text(json.dumps(bridge.events, ensure_ascii=False, indent=2), encoding='utf-8')
            bridge.stop()
            entry['durationMs'] = round((time.monotonic()-started)*1000)
            report['tests'].append(entry)
            print(json.dumps(entry, ensure_ascii=False), flush=True)
    if cli.native_executable:
        entry = native_wait_check(cli.native_executable, cli.node, run, report['sourceSha256'])
        report['tests'].append(entry)
        print(json.dumps(entry, ensure_ascii=False), flush=True)
    report['passed'] = all(test['passed'] for test in report['tests'])
    report['passedCount'] = sum(test['passed'] for test in report['tests'])
    report['totalCount'] = len(report['tests'])
    destination = run/'result.json'
    destination.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
    (output/'latest-result.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
    print(json.dumps({'report': str(destination), 'passed': report['passed'],
        'passedCount': report['passedCount'], 'totalCount': report['totalCount'], 'modelTurnsStarted': 0}), flush=True)
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
