"""Prepare an authentication-only guest from a pinned offline client bundle."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--base-bundle', required=True)
    args = parser.parse_args()
    base_path = Path(args.base_bundle).resolve(strict=True)
    old = json.loads(base_path.read_text(encoding='utf-8'))
    result = subprocess.run([
        sys.executable, str(Path(__file__).with_name('dev-team-chatgpt-sandbox-bundle.py')),
        '--payload', old['payload'], '--out', str(base_path.parent.parent),
        '--activation-evidence', old['activationEvidence'],
    ], check=True, capture_output=True, text=True, encoding='utf-8',
       creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
    bundle = json.loads(result.stdout)
    root = Path(bundle['root'])
    tree = ET.parse(bundle['config'])
    config = tree.getroot()
    config.find('Networking').text = 'Enable'
    folders = config.find('MappedFolders')
    for folder in list(folders):
        if folder.find('SandboxFolder').text == r'C:\TeamInput':
            folders.remove(folder)
    config.find('LogonCommand/Command').text = (
        r'powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -WindowStyle Hidden '
        r'-File C:\TeamControl\guest-login.ps1')
    source = Path(__file__).parent / 'fixtures/dev-team-certification/windows-sandbox/guest-login.ps1'
    shutil.copyfile(source, root / 'control/guest-login.ps1')
    ET.indent(config)
    tree.write(root / 'login.wsb', encoding='utf-8', xml_declaration=True)
    bundle.update(config=str(root / 'login.wsb'), purpose='manual-login',
                  network='enabled-for-user-authentication-only', modelPromptsSent=0,
                  limitations=['not-worker-certified', 'no-project-mount',
                               'ephemeral-authentication-state', 'no-automatic-model-turn'])
    bundle['files'] = {
        str(file.relative_to(root)).replace('\\', '/'): hashlib.sha256(file.read_bytes()).hexdigest()
        for file in sorted(root.rglob('*')) if file.is_file() and file.name != 'bundle.json'
    }
    (root / 'bundle.json').write_text(json.dumps(bundle, indent=2) + '\n', encoding='utf-8')
    print(json.dumps({'bundle': str(root / 'bundle.json'), 'purpose': 'manual-login', 'certified': False}))


if __name__ == '__main__':
    main()
