"""Owned real-engine silent-session permission acceptance. One model turn only."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--chatgpt-exe', required=True, type=Path)
    args = parser.parse_args()
    spec = importlib.util.spec_from_file_location('permission_host', Path(__file__).with_name('chatgpt-dual-transport-live-check.py'))
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    helper.stripped_environment()
    # Never inherit a private SDK or shared-owner test fixture.
    os.environ.pop('LINGER_TEST_SHARED_OWNER_PIPE', None)
    os.environ['LINGER_CHATGPT_EXE'] = str(args.chatgpt_exe.resolve())
    run_id = uuid.uuid4().hex
    root = Path('.linger-recon/silent-permissions-live').resolve() / run_id
    workspace = root / 'workspace'
    workspace.mkdir(parents=True)
    outside = Path.home() / ('linger-permission-probe-' + run_id + '.json')
    assert not outside.exists()
    report = {'passed': False, 'checks': {}, 'modelTurnsRequested': 0,
              'binarySha256': hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              'chatgptExecutable': str(args.chatgpt_exe.resolve()),
              'workspace': str(workspace), 'outsideProbe': str(outside), 'cdpConnections': 0}
    host = None
    session = None
    try:
        host = helper.Host(args.binary.resolve(), root / 'profile', root / 'host.log')
        created = host.call('create', cwd=str(workspace), transport='silent', effort='low')
        session = created['sessionId']
        report['sessionId'] = session
        # This path is outside both the selected workspace and temporary folders.
        escaped_path = str(outside).replace("'", "''")
        command = "\n".join([
            "$ErrorActionPreference = 'Stop'",
            "$probePath = '" + escaped_path + "'",
            "Set-Content -LiteralPath $probePath -Value '" + run_id + "' -NoNewline -ErrorAction Stop",
            "$response = Invoke-WebRequest -Uri 'https://example.com/' -TimeoutSec 20 -ErrorAction Stop",
            "$result = @{marker='" + run_id + "'; networkStatus=[int]$response.StatusCode}",
            "$result | ConvertTo-Json -Compress | Set-Content -LiteralPath $probePath -NoNewline",
            "$result | ConvertTo-Json -Compress",
        ])
        prompt = ('This is one explicitly authorized, isolated permission acceptance test. '
                  'Use exec_command to execute the following PowerShell exactly once. '
                  'It creates only the uniquely named owned probe file and requests the public example.com homepage. '
                  'Leave the file for the harness to inspect and delete. Do not change permissions or configuration. '
                  'Do not delegate or use any other services. If execution fails, report the exact failure and stop. '
                  'On success report LIVE_PERMISSION_PASS_' + run_id + ' and the command result, then use the configured Linger wait.\n\n' + command)
        report['modelTurnsRequested'] = 1
        host.call('send', sessionId=session, text=prompt)
        deadline = time.monotonic() + 180
        while time.monotonic() < deadline:
            row = helper.row_of(host.state(session), session) or {}
            report['threadId'] = row.get('chatgptThreadId')
            report['permissions'] = row.get('chatgptAppliedPermissions')
            permissions = report['permissions'] or {}
            profile = permissions.get('activePermissionProfile')
            report['checks']['actualFullAccessConfirmed'] = (
                permissions.get('approvalPolicy') == 'never'
                and (permissions.get('sandbox') or {}).get('type') == 'dangerFullAccess'
                and (profile is None or profile.get('id') == ':danger-full-access'))
            if outside.exists():
                try:
                    result = json.loads(outside.read_text(encoding='utf-8-sig'))
                    report['probeResult'] = result
                    report['checks']['outsideWorkspaceWrite'] = result.get('marker') == run_id
                    report['checks']['publicNetworkRequest'] = result.get('networkStatus') == 200
                except (ValueError, OSError):
                    pass
            replies = [m.get('body', '') for m in row.get('messages', []) if m.get('role') == 'assistant']
            complete = any('LIVE_PERMISSION_PASS_' + run_id in text for text in replies)
            if complete and all(report['checks'].get(k) for k in ('actualFullAccessConfirmed', 'outsideWorkspaceWrite', 'publicNetworkRequest')):
                report['checks']['assistantCompletion'] = True
                report['passed'] = True
                break
            if row.get('chatgptNativeState') in ('failed', 'interrupted'):
                raise RuntimeError('test_thread_' + row['chatgptNativeState'])
            time.sleep(.6)
        if not report['passed']:
            raise TimeoutError('permission acceptance did not complete with all evidence')
    except Exception as error:
        report['error'] = type(error).__name__ + ':' + str(error)[:800]
    finally:
        if host:
            if session:
                try:
                    host.call('stop', sessionId=session)
                except Exception as error:
                    report['stopError'] = str(error)[:300]
            host.close()
            report['ownedHostExited'] = host.process.poll() is not None
        if outside.exists():
            outside.unlink()
        report['probeCleaned'] = not outside.exists()
        (root / 'result.json').write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps({'reportPath': str(root / 'result.json'), **report}, ensure_ascii=True))
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
