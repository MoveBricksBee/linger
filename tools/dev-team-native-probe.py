"""Read-only installed-client proxy probe. No login/token export/thread/turn creation."""
import argparse
import hashlib
import json
from pathlib import Path
import queue
import subprocess
import threading
import time


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', required=True)
    parser.add_argument('--socket')
    parser.add_argument('--transport',choices=['proxy','stdio'],default='proxy')
    args = parser.parse_args()
    executable = Path(args.executable).resolve(strict=True)
    command = [str(executable), 'app-server'] + (['proxy'] if args.transport=='proxy' else ['--listen','stdio://'])
    if args.socket:
        command += ['--sock', args.socket]
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True, encoding='utf-8',
                               creationflags=subprocess.CREATE_NO_WINDOW)
    inbox = queue.Queue()

    def reader():
        for line in process.stdout:
            if len(line) > 2 * 1024 * 1024:
                inbox.put({'probeError': 'oversized_protocol_line'})
                break
            try:
                inbox.put(json.loads(line))
            except ValueError:
                inbox.put({'probeError': 'invalid_protocol_line'})
        inbox.put({'probeError': 'proxy_closed'})

    threading.Thread(target=reader, daemon=True).start()

    def request(message, request_id):
        process.stdin.write(json.dumps(message) + '\n')
        process.stdin.flush()
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            response = inbox.get(timeout=max(0.01, deadline-time.monotonic()))
            if response.get('probeError'):
                raise RuntimeError(response['probeError'])
            if response.get('id') == request_id:
                if 'error' in response:
                    raise RuntimeError('native_rpc_error_' + str(response['error'].get('code')))
                return response.get('result', {})
        raise RuntimeError('native_rpc_timeout')

    report = {'transport': 'installed-client-'+args.transport, 'connected': False,
              'threadsCreated': 0, 'turnsStarted': 0, 'tokensExported': 0,
              'executableSha256': hashlib.sha256(executable.read_bytes()).hexdigest()}
    try:
        initialized = request({'id': 1, 'method': 'initialize', 'params': {
            'clientInfo': {'name': 'linger_team_preflight', 'title': 'Linger team preflight', 'version': '1'},
            'capabilities': {'experimentalApi': False},
        }}, 1)
        process.stdin.write(json.dumps({'method': 'initialized'}) + '\n')
        process.stdin.flush()
        account = request({'id': 2, 'method': 'account/read', 'params': {'refreshToken': False}}, 2)
        report.update(connected=True, userAgent=str(initialized.get('userAgent', ''))[:200],
                      hasAccount=bool(account.get('account')),
                      authType=(account.get('account') or {}).get('type'),
                      requiresOpenaiAuth=account.get('requiresOpenaiAuth'))
    except (RuntimeError, queue.Empty, OSError) as error:
        report['error'] = str(error) if isinstance(error, RuntimeError) else type(error).__name__
    finally:
        # Terminate only this stdio proxy. Never stop/restart the shared desktop server.
        if process.poll() is None:
            process.stdin.close()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=3)
    diagnostic=process.stderr.read(2048).strip()
    if diagnostic:
        report["proxyDiagnostic"] = "[redacted diagnostic]" if any(word in diagnostic.lower() for word in ["bearer", "access_token", "api_key", "authorization:"]) else diagnostic[-600:]
    report["proxyExitCode"]=process.returncode
    print(json.dumps(report))


if __name__ == '__main__':
    main()
