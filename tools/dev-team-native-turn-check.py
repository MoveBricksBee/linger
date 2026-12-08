"""One bounded read-only native model turn using the existing ChatGPT sign-in."""
import argparse
import collections
import json
from pathlib import Path
import queue
import tempfile
import time
import uuid
from dev_team_native_rpc import NativeRpc


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--executable', required=True)
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix='linger-native-turn-')).resolve()
    marker = 'linger-native-' + uuid.uuid4().hex
    report = {'root': str(root), 'certified': False, 'modelTurnsStarted': 0,
              'usesExistingChatgptAccount': False, 'toolCalls': 0}
    overrides = ['mcp_servers.linger.enabled=false','mcp_servers.node_repl.enabled=false', 'web_search="disabled"', 'features.prefer_mxc=true',
                 'windows.allow_mxc=true', 'default_permissions=":read-only"']
    try:
        with NativeRpc(args.executable, overrides, experimental=True) as client:
            account = client.request('account/read', {'refreshToken': False})
            if (account.get('account') or {}).get('type') != 'chatgpt':
                raise RuntimeError('existing_chatgpt_signin_required')
            report['usesExistingChatgptAccount'] = True
            config = client.request('config/read', {'includeLayers': False}).get('config', {})
            if any(value.get('enabled',True) for value in (config.get('mcp_servers') or {}).values()):
                raise RuntimeError('undeclared_mcp_servers_enabled')
            started = client.request('thread/start', {'cwd': str(root), 'permissions': ':read-only',
                'approvalPolicy': 'never', 'ephemeral': True, 'dynamicTools': [],
                'developerInstructions': 'You are a non-interactive certification subagent. Do not use any tools, MCP servers, skills, shell, files, or user questions. Return only the requested JSON object.'})
            thread_id = started['thread']['id']
            schema = {'type': 'object', 'properties': {'marker': {'type': 'string', 'const': marker}},
                      'required': ['marker'], 'additionalProperties': False}
            result = client.request('turn/start', {'threadId': thread_id, 'cwd': str(root),
                'permissions': ':read-only', 'approvalPolicy': 'never',
                'input': [{'type': 'text', 'text': 'Return only a JSON object whose marker is '+marker+'. Do not call any tools.'}],
                'outputSchema': schema})
            turn_id = result['turn']['id']
            report['modelTurnsStarted'] = 1
            report['model'] = started.get('model')
            deadline = time.monotonic() + 90
            final_text = ''
            while time.monotonic() < deadline:
                message = client.events.popleft() if client.events else client.next(max(.01, deadline-time.monotonic()))
                params = message.get('params', {})
                if params.get('threadId') != thread_id:
                    continue
                method = message.get('method')
                if method == 'item/completed' and params.get('turnId') == turn_id:
                    item = params.get('item', {})
                    if item.get('type') == 'agentMessage':
                        final_text = item.get('text', '')
                    elif item.get('type') not in ['reasoning', 'userMessage']:
                        report['toolCalls'] += 1
                if method == 'turn/completed' and params.get('turn', {}).get('id') == turn_id:
                    report['nativeStatus'] = params['turn']['status']
                    report['exactFinalMatched'] = json.loads(final_text) == {'marker': marker}
                    report['passed'] = report['nativeStatus'] == 'completed' and report['exactFinalMatched'] and report['toolCalls'] == 0
                    break
            else:
                client.request('turn/interrupt', {'threadId': thread_id, 'turnId': turn_id})
                raise RuntimeError('native_turn_timeout_interrupted')
    except (RuntimeError, OSError, KeyError, ValueError, queue.Empty) as error:
        report['error'] = str(error)[:500]
    (root / 'result.json').write_text(json.dumps(report, indent=2), encoding='utf-8')
    print(json.dumps(report))


if __name__ == '__main__':
    main()
