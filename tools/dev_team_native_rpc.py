"""Bounded stdio client for the installed native engine. Never manages login tokens."""
import collections
import json
import os
import queue
import subprocess
import threading
import time


class NativeRpc:
    def __init__(self, executable, overrides=(), experimental=False, env_extra=None):
        argv = [str(executable), 'app-server', '--listen', 'stdio://']
        for override in overrides:
            argv += ['-c', override]
        self.process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.PIPE, text=True, encoding='utf-8',
                                        creationflags=subprocess.CREATE_NO_WINDOW,env={**os.environ,**(env_extra or {})})
        self.inbox = queue.Queue(maxsize=1024)
        self.events = collections.deque(maxlen=4096)
        self.sequence = 0
        self.diagnostics=collections.deque(maxlen=4)
        def stderr_reader():
            for line in self.process.stderr:
                self.diagnostics.append('[redacted]' if any(word in line.lower() for word in ['access_token','authorization:','bearer','api_key']) else line[-500:].strip())
        threading.Thread(target=stderr_reader,daemon=True).start()

        def reader():
            while True:
                line = self.process.stdout.readline(2*1024*1024+1)
                if not line:
                    break
                if len(line) > 2*1024*1024:
                    self.inbox.put({'rpcTransportError': 'oversized_line'})
                    break
                try:
                    self.inbox.put(json.loads(line))
                except ValueError:
                    self.inbox.put({'rpcTransportError': 'invalid_json'})
                    break
            self.inbox.put({'rpcTransportError': 'closed'})

        threading.Thread(target=reader, daemon=True).start()
        self.request('initialize', {'clientInfo': {
            'name': 'linger_team_certification', 'title': 'Linger team certification', 'version': '1'},
            'capabilities': {'experimentalApi': experimental}})
        self.write({'method': 'initialized'})

    def write(self, message):
        self.process.stdin.write(json.dumps(message, ensure_ascii=False) + '\n')
        self.process.stdin.flush()

    def next(self, timeout):
        message = self.inbox.get(timeout=timeout)
        if message.get('rpcTransportError'):
            raise RuntimeError('native_transport_' + message['rpcTransportError'] + ': ' + ' '.join(self.diagnostics)[-700:])
        if 'method' in message and 'id' in message:
            # No undeclared local tools, permission requests or external effects.
            self.write({'id': message['id'], 'error': {'code': -32601, 'message': 'No interactive tools in this certification probe'}})
        return message

    def request(self, method, params, timeout=15):
        self.sequence += 1
        request_id = self.sequence
        self.write({'id': request_id, 'method': method, 'params': params})
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            message = self.next(max(.01, deadline-time.monotonic()))
            if message.get('id') == request_id and 'method' not in message:
                if 'error' in message:
                    raise RuntimeError('native_rpc_error: ' + str(message['error'].get('message', ''))[:400])
                return message.get('result', {})
            self.events.append(message)
        raise RuntimeError('native_rpc_timeout')

    def close(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=3)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
