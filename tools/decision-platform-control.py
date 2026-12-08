"""Native decision diagnostics and an explicit, reversible macOS launchd entry.

No system-wide environment, signing, quarantine or client configuration changes.
Windows launch remains tools/start-linger-independent.ps1. macOS runtime needs
validation on a real Mac; mocked launchctl checks are not platform certification.
"""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess


def command(args, check=True):
    result = subprocess.run(args, capture_output=True, text=True, timeout=12)
    if check and result.returncode:
        # launchctl/codesign errors may include paths, never dump process/env data.
        raise RuntimeError(f"{Path(args[0]).name} {args[1]} failed (exit {result.returncode})")
    return result


def bundle_executable(bundle):
    bundle = Path(bundle).resolve(strict=True)
    if bundle.suffix.lower() != '.app' or not bundle.is_dir():
        raise ValueError('Select an existing Linger .app bundle')
    metadata = plistlib.loads((bundle / 'Contents/Info.plist').read_bytes())
    name = metadata.get('CFBundleExecutable')
    if not isinstance(name, str) or name.lower() != 'linger':
        raise ValueError('Bundle executable must be linger')
    executable = (bundle / 'Contents/MacOS' / name).resolve(strict=True)
    if not executable.is_relative_to(bundle) or not executable.is_file():
        raise ValueError('Bundle executable escapes the selected app')
    return bundle, executable


class MacLauncher:
    def __init__(self, directory=None, uid=None):
        self.uid = os.getuid() if uid is None else uid
        self.directory = Path(directory or Path.home() / 'Library/Application Support/Linger/decision-launch').resolve()
        self.label = f'local.linger.decision-launch.{self.uid}'
        self.domain = f'gui/{self.uid}'
        self.service = f'{self.domain}/{self.label}'
        self.plist = self.directory / 'launch.plist'

    @contextmanager
    def mutation(self):
        self.directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        lock = self.directory / 'launch.lock'
        try:
            fd = os.open(lock, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        except FileExistsError:
            raise RuntimeError(f'Another launch action owns {lock}; inspect before clearing a stale lock')
        try:
            with os.fdopen(fd, 'w') as handle:
                handle.write(str(os.getpid()))
            yield
        finally:
            lock.unlink()

    def read_owned(self):
        if not self.plist.exists():
            return None
        data = plistlib.loads(self.plist.read_bytes())
        if data.get('Label') != self.label:
            raise ValueError('Launcher plist belongs to another service')
        return data

    def status(self):
        result = command(['/bin/launchctl', 'print', self.service], check=False)
        pid = re.search(r'^\s*pid = (\d+)\s*$', result.stdout, re.M)
        return {'loaded': result.returncode == 0, 'pid': int(pid[1]) if pid else None}

    def write(self, data):
        self.directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        pending = self.plist.with_suffix('.pending')
        pending.write_bytes(plistlib.dumps(data))
        pending.chmod(0o600)
        pending.replace(self.plist)

    def bootstrap(self):
        command(['/bin/launchctl', 'bootstrap', self.domain, str(self.plist)])

    def bootout(self):
        command(['/bin/launchctl', 'bootout', self.service])

    def start(self, bundle, restart=False):
        with self.mutation():
            return self._start(bundle, restart)

    def _start(self, bundle, restart=False):
        bundle, executable = bundle_executable(bundle)
        command(['/usr/bin/codesign', '--verify', '--deep', '--strict', str(bundle)])
        previous = self.read_owned()
        loaded = self.status()['loaded']
        if loaded and (not restart or previous is None):
            raise RuntimeError('Managed service already loaded; inspect it and use --restart')
        # Do not compete with an instance launched by Finder or another test job.
        processes = command(['/bin/ps', '-axo', 'pid=,comm=']).stdout
        managed_pid = self.status()['pid'] if loaded else None
        for row in processes.splitlines():
            parts = row.strip().split(None, 1)
            if len(parts) == 2 and parts[1] == str(executable) and int(parts[0]) != managed_pid:
                raise RuntimeError('Selected executable is already running outside this launcher')
        spec = {'Label': self.label, 'ProgramArguments': [str(executable)],
                'WorkingDirectory': str(executable.parent), 'RunAtLoad': True,
                'KeepAlive': False, 'LimitLoadToSessionType': 'Aqua',
                'StandardOutPath': str(self.directory / 'stdout.log'),
                'StandardErrorPath': str(self.directory / 'stderr.log')}
        if loaded:
            self.bootout()
        try:
            self.write(spec)
            self.bootstrap()
            state = self.status()
            if not state['loaded']:
                raise RuntimeError('launchd did not retain the selected job')
        except Exception:
            if self.status()['loaded']:
                self.bootout()
            if previous is not None:
                self.write(previous)
                if loaded:
                    self.bootstrap()
            else:
                self.plist.unlink(missing_ok=True)
            raise
        return {**state, 'executable': str(executable), 'bundle': str(bundle),
                'launchMechanism': 'launchd-gui', 'automaticRestart': False,
                'sha256': hashlib.sha256(executable.read_bytes()).hexdigest(),
                'rollback': 'rollback-launch removes only this managed launch job; preserves app/data'}

    def rollback(self):
        with self.mutation():
            return self._rollback()

    def _rollback(self):
        previous = self.read_owned()
        if previous is None:
            return {'removed': False, 'reason': 'no launcher-owned plist'}
        if self.status()['loaded']:
            self.bootout()
        self.plist.unlink()
        return {'removed': True, 'preserved': ['app bundle', 'user data', 'other processes']}


def diagnostics(bundle=None):
    result = {'os': platform.system(), 'arch': platform.machine(),
              'executables': {name: shutil.which(name) for name in ['node', 'npx', 'claude', 'kiro-cli', 'grok', 'pwsh']},
              'nativeTests': 'not run; diagnostics are not native platform acceptance'}
    if platform.system() == 'Darwin':
        result['launch'] = MacLauncher().status()
        roots = [Path('/Applications'), Path.home() / 'Applications']
        result['applications'] = [str(root / name) for root in roots for name in
                                  ['Linger.app', 'ChatGPT.app', 'Cursor.app', 'Antigravity.app', 'Grok.app']
                                  if (root / name).exists()]
        if bundle:
            app, executable = bundle_executable(bundle)
            result['selected'] = {'bundle': str(app), 'executable': str(executable),
                                  'signatureValid': command(['/usr/bin/codesign', '--verify', '--deep', '--strict', str(app)], check=False).returncode == 0}
    else:
        result['launchEntry'] = 'tools/start-linger-independent.ps1' if os.name == 'nt' else 'not supported'
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['diagnose', 'start', 'rollback-launch'])
    parser.add_argument('--bundle', type=Path)
    parser.add_argument('--restart', action='store_true')
    args = parser.parse_args()
    if args.action == 'diagnose':
        result = diagnostics(args.bundle)
    else:
        if platform.system() != 'Darwin':
            parser.error('macOS launch actions require Darwin; Windows uses start-linger-independent.ps1')
        if args.action == 'start' and not args.bundle:
            parser.error('start requires --bundle')
        launcher = MacLauncher()
        result = launcher.start(args.bundle, args.restart) if args.action == 'start' else launcher.rollback()
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
