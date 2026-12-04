#!/usr/bin/python3
"""Install NEON Audio Wide over a working stock tiny-dfr, or restore its configuration."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import stat
import subprocess
import tempfile
import time
import tomllib

import runtime as rt
import visuals as v

HERE = Path(__file__).resolve().parent
APP = Path('/usr/local/lib/neon-core-v4')
BINARY = Path('/usr/local/libexec/tiny-dfr-neon')
HELPERS = {'backend.py': 'neon-controls-backend.py', 'music_backend.py': 'neon-music-backend.py'}
UNITS = Path('/etc/systemd/system')
RENDERER = 'tiny-dfr.service'
SERVICE = 'neon-core-v4.service'
STOCK = '/usr/bin/tiny-dfr'
LOCK = Path('/run/neon-core-v3-install.lock')
DROPIN_DATA = f'''[Service]
ExecStart=
ExecStart={BINARY}
ProtectHome=read-only
InaccessiblePaths=/home /root
'''.encode()


def dropin():
    return UNITS / f'{RENDERER}.d/90-neon-core-v4.conf'


def installed_files():
    return [UNITS / SERVICE, dropin(), BINARY, *(BINARY.with_name(name) for name in HELPERS.values())]


def ctl(*args, check=True):
    try:
        return subprocess.run(['systemctl', *args], check=check, text=True, capture_output=True)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(f"systemctl {' '.join(args)}: {error.stderr.strip()}") from error


def show(unit, prop):
    return ctl('show', '-p', prop, '--value', unit).stdout.strip()


def active(unit):
    return ctl('is-active', '--quiet', unit, check=False).returncode == 0


def verify_renderer(expected):
    if not active(RENDERER) or f'path={expected} ;' not in show(RENDERER, 'ExecStart'):
        raise RuntimeError(f'{RENDERER} must be running {expected}')


def detect_panel():
    found = set()
    for path in Path('/sys/class/drm').glob('card*-*/modes'):
        for line in path.read_text().splitlines():
            match = re.fullmatch(r'(\d+)x(\d+)', line)
            if match:
                width, height = sorted(map(int, match.groups()), reverse=True)
                if 1800 <= width <= 2400 and 40 <= height <= 100:
                    found.add((width, height))
    if len(found) != 1:
        raise ValueError('Could not identify one supported Touch Bar DRM resolution')
    return found.pop()


def check_config(binary, config):
    subprocess.run([binary.resolve(), '--neon-check-config', config], check=True, timeout=8)


def check_layout(binary):
    base = (HERE / 'layout.toml').read_text()
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / 'config.toml'
        for bank in (0, 1):
            path.write_bytes(rt.render_config(base, bank))
            check_config(binary, path)


def candidate_binary():
    binary = HERE / 'source/target/release/tiny-dfr'
    receipt = HERE / 'build-receipt.sha256'
    if not binary.is_file() or not receipt.is_file():
        raise ValueError('Run bash build.sh as your regular user first')
    data = binary.read_bytes()
    if v.digest(data) != receipt.read_text().strip():
        raise ValueError('Build checksum mismatch. Run bash build.sh again')
    return data


def config_snapshot():
    path = rt.CONFIG
    if path.is_symlink() or (path.exists() and not path.is_file()):
        raise ValueError(f'Expected a regular config file at {path}')
    if not path.exists():
        return None, None
    with path.open('rb') as file:
        info = os.fstat(file.fileno())
        metadata = {'mode': stat.S_IMODE(info.st_mode), 'owner': [info.st_uid, info.st_gid],
                    'xattrs': {name: os.getxattr(file.fileno(), name).hex()
                               for name in os.listxattr(file.fileno())}}
        return file.read(), metadata


def relabel(*paths):
    restorecon = shutil.which('restorecon')
    if restorecon:
        subprocess.run([restorecon, '-R', *map(str, paths)], check=True)


def install(uid):
    if uid == 0:
        raise ValueError('Select a non-root desktop user')
    verify_renderer(STOCK)
    if active('neon-core-v3.service') or any(
        p.exists() or p.is_symlink()
        for p in (rt.STATE, rt.ICONS, APP, *installed_files())
    ):
        raise ValueError('An existing NEON installation or backup was found')
    panel = detect_panel()
    renderer = candidate_binary()
    original, metadata = config_snapshot()
    if original is not None:
        config = tomllib.loads(original.decode())
        if any(key.startswith('Neon') for key in config) or '# NEON_CORE' in original.decode():
            raise ValueError('An existing NEON layout was found. Restore stock tiny-dfr first')
    base = (HERE / 'layout.toml').read_text()
    frames = [rt.render_config(base, bank) for bank in (0, 1)]
    state = {
        'uid': uid, 'panel': panel, 'base_sha256': v.digest(base.encode()),
        'original_sha256': v.digest(original) if original is not None else None,
        'original_metadata': metadata,
    }

    rt.STATE.mkdir(mode=0o700)
    try:
        if original is not None:
            v.atomic(rt.STATE / 'original.toml', original, 0o400)
        v.atomic(rt.STATE / 'base.toml', base.encode(), 0o400)
        v.atomic(rt.STATE / 'state.json', json.dumps(state, indent=2).encode(), 0o600)
    except BaseException:
        shutil.rmtree(rt.STATE)
        raise

    renderer_touched = False
    try:
        for directory in (APP, BINARY.parent, rt.CONFIG.parent, dropin().parent):
            directory.mkdir(parents=True, exist_ok=True)
        for name in ('install.py', 'runtime.py', 'visuals.py'):
            v.atomic(APP / name, (HERE / name).read_bytes())
        v.atomic(BINARY, renderer, 0o755)
        for source, name in HELPERS.items():
            v.atomic(BINARY.with_name(name), (HERE / source).read_bytes())
        rt.ICONS.mkdir()
        ram = v.ram()
        for bank, frame in enumerate(frames):
            rt.paint(base, panel, bank, 0, ram, {'cpu': [0], 'ram': [ram]})
            config = rt.STATE / f'candidate-{bank}.toml'
            v.atomic(config, frame, 0o600)
            check_config(BINARY, config)
            config.unlink()

        if config_snapshot() != (original, metadata):
            raise ValueError('tiny-dfr config changed during setup')
        renderer_touched = True
        ctl('stop', RENDERER)
        if original is None:
            if rt.CONFIG.exists() or rt.CONFIG.is_symlink():
                raise ValueError('tiny-dfr config appeared during setup')
            v.atomic(rt.CONFIG, frames[0])
            relabel(rt.CONFIG)
        else:
            v.commit_config(rt.CONFIG, frames[0], v.digest(original))
        v.atomic(UNITS / SERVICE, (HERE / SERVICE).read_bytes())
        v.atomic(dropin(), DROPIN_DATA)
        relabel(APP, rt.ICONS, rt.STATE, *installed_files())
        ctl('daemon-reload')
        ctl('start', RENDERER)
        restarts = show(RENDERER, 'NRestarts')
        first_frame = (rt.ICONS / 'clock-1.svg').stat().st_mtime_ns
        ctl('enable', '--now', SERVICE)
        time.sleep(5)
        verify_renderer(BINARY)
        if not active(SERVICE) or show(RENDERER, 'NRestarts') != restarts:
            raise RuntimeError('NEON service health check failed')
        rt.active_bank(rt.CONFIG.read_bytes(), frames)
        if (rt.ICONS / 'clock-1.svg').stat().st_mtime_ns <= first_frame:
            raise RuntimeError('NEON updater did not refresh the panel')
    except BaseException as error:
        try:
            if renderer_touched:
                rollback()
            else:
                remove_files()
                remove_state()
        except Exception as recovery_error:
            raise RuntimeError(f'{error}. Automatic recovery failed: {recovery_error}. Backup: {rt.STATE}') from recovery_error
        raise


def rollback():
    state = json.loads((rt.STATE / 'state.json').read_text())
    base = (rt.STATE / 'base.toml').read_text()
    if v.digest(base.encode()) != state['base_sha256']:
        raise ValueError('Layout backup checksum mismatch')
    checksum = state['original_sha256']
    original = (rt.STATE / 'original.toml').read_bytes() if checksum is not None else None
    if original is not None and v.digest(original) != checksum:
        raise ValueError('Original config backup checksum mismatch')
    frames = [rt.render_config(base, bank) for bank in (0, 1)]
    current, _ = config_snapshot()
    if current != original and current not in frames:
        raise ValueError(f'Config changed externally. Backup retained at {rt.STATE}')
    if (UNITS / SERVICE).exists():
        ctl('disable', '--now', SERVICE)
    ctl('stop', RENDERER)
    current, _ = config_snapshot()
    if current != original:
        rt.active_bank(current, frames)
        if original is None:
            rt.CONFIG.unlink()
        else:
            meta = state['original_metadata']
            attrs = {key: bytes.fromhex(value) for key, value in meta['xattrs'].items()}
            v.atomic(rt.CONFIG, original, meta['mode'], meta['owner'], attrs)
    remove_files()
    ctl('daemon-reload')
    ctl('start', RENDERER)
    verify_renderer(STOCK)
    remove_state()


def remove_files():
    for path in installed_files():
        path.unlink(missing_ok=True)


def remove_state():
    for path in (rt.ICONS, APP, rt.STATE):
        if path.exists():
            shutil.rmtree(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    commands.add_parser('install').add_argument('--user', default=os.environ.get('SUDO_USER'))
    commands.add_parser('rollback')
    commands.add_parser('check-config').add_argument('binary', type=Path)
    args = parser.parse_args()
    if args.command == 'check-config':
        check_layout(args.binary)
        return
    if os.geteuid() != 0:
        parser.error('Run install or rollback with sudo')
    with LOCK.open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.command == 'install':
            if not args.user:
                parser.error('Pass --user with the desktop account name')
            install(pwd.getpwnam(args.user).pw_uid)
            print('NEON Audio Wide installed')
        else:
            rollback()
            print('Stock tiny-dfr configuration restored')


if __name__ == '__main__':
    try:
        main()
    except (OSError, KeyError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        raise SystemExit(f'NEON Audio Wide: {error}')
