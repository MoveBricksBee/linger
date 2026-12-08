"""Prepare an offline Windows Sandbox bundle. Never enables or launches it."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import uuid
import xml.etree.ElementTree as ET


def digest(file):
    return hashlib.sha256(Path(file).read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--payload', required=True, help='Complete, frozen owned ChatGPT app copy')
    parser.add_argument('--out', required=True)
    parser.add_argument('--activation-evidence', help='Optional feature enable outcome; required by the launcher')
    args = parser.parse_args()
    payload = Path(args.payload).resolve(strict=True)
    if not (payload / 'ChatGPT.exe').is_file() or not list(payload.glob('*.manifest')):
        raise RuntimeError('complete_client_payload_with_sxs_manifest_required')
    manifest_path = payload.parent / 'payload-manifest.json'
    manifest = json.loads(manifest_path.read_text(encoding='utf-8'))
    if digest(payload / 'ChatGPT.exe') != manifest.get('ChatGPT.exe'):
        raise RuntimeError('frozen_client_executable_changed')
    output = Path(args.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix='wsb-', dir=output))
    control, tools, export = root / 'control', root / 'tools', root / 'export'
    for directory in (control, tools, export):
        directory.mkdir()
    source = Path(__file__).resolve().parent / 'fixtures/dev-team-certification'
    shutil.copytree(source / 'project', root / 'input', ignore=shutil.ignore_patterns('.git','.data','node_modules'))
    for file in ['guest-bootstrap.ps1', 'boundary.checks.cjs']:
        shutil.copyfile(source / 'windows-sandbox' / file, control / file)
    node = Path(shutil.which('node')).resolve(strict=True)
    shutil.copyfile(node, tools / 'node.exe')
    owner = str(uuid.uuid4())
    policy = {'owner':owner, 'hostComputerName':os.environ['COMPUTERNAME'], 'network':'none',
              'clientExecutableSha256':manifest['ChatGPT.exe'], 'nodeSha256':digest(tools / 'node.exe')}
    (control / 'policy.json').write_text(json.dumps(policy,indent=2)+'\n',encoding='utf-8')
    config = ET.Element('Configuration')
    for key,value in [('vGPU','Disable'),('Networking','Disable'),('AudioInput','Disable'),
                      ('VideoInput','Disable'),('PrinterRedirection','Disable'),('ClipboardRedirection','Disable'),
                      ('ProtectedClient','Enable'),('MemoryInMB','4096')]:
        ET.SubElement(config,key).text=value
    folders=ET.SubElement(config,'MappedFolders')
    for host,guest,readonly in [(payload,'C:\\TeamClient',True),(root/'input','C:\\TeamInput',True),
                               (control,'C:\\TeamControl',True),(tools,'C:\\TeamTools',True),(export,'C:\\TeamExport',False)]:
        mapping=ET.SubElement(folders,'MappedFolder')
        for key,value in [('HostFolder',str(host)),('SandboxFolder',guest),('ReadOnly',str(readonly).lower())]:
            ET.SubElement(mapping,key).text=value
    logon=ET.SubElement(config,'LogonCommand')
    ET.SubElement(logon,'Command').text='powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File C:\\TeamControl\\guest-bootstrap.ps1'
    ET.indent(config)
    ET.ElementTree(config).write(root/'offline.wsb',encoding='utf-8',xml_declaration=True)
    files={str(file.relative_to(root)).replace('\\','/'):digest(file) for file in sorted(root.rglob('*')) if file.is_file()}
    report={'status':'prepared_not_run','certified':False,'owner':owner,'root':str(root),
            'config':str(root/'offline.wsb'),'payload':str(payload),'payloadManifest':str(manifest_path),
            'payloadManifestSha256':digest(manifest_path),
            'activationEvidence':str(Path(args.activation_evidence).resolve(strict=True)) if args.activation_evidence else None,
            'network':'none','modelPromptsSent':0,'featureEnabledByThisTool':False,'files':files,
            'nextPrerequisite':'Containers-DisposableClientVM must be enabled; reboot may be required',
            'limitations':['guest-startup-not-tested','online-worker-not-tested','guest-export-is-not-trusted-model-evidence']}
    (root/'bundle.json').write_text(json.dumps(report,indent=2)+'\n',encoding='utf-8')
    print(json.dumps(report))


if __name__=='__main__':
    main()
