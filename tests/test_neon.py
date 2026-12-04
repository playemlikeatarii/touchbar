import json
import math
import os
from collections import deque
from contextlib import ExitStack
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from unittest.mock import patch
from xml.etree import ElementTree

import backend
import install
import music_backend as music
import runtime
import visuals

BASE = (install.HERE / 'layout.toml').read_text()
STOCK_CONFIG = b'# Original custom settings\nActiveBrightness = 120\n'


class LayoutTests(unittest.TestCase):
    def test_primary_layer_and_graphs(self):
        config = tomllib.loads(runtime.render_config(BASE, 0).decode())
        self.assertEqual([key['Action'] for key in config['PrimaryLayerKeys']],
                         [f'F{i}' for i in range(1, 13)])
        self.assertTrue(config['MediaLayerDefault'])
        self.assertTrue(config['NeonFnToggle'])
        self.assertEqual(len(config['NeonExtraLayers']), 1)
        self.assertEqual(len(config['NeonExtraLayers'][0]), 2)

    def test_each_frame_points_to_its_own_svg_bank(self):
        for bank in (0, 1):
            with self.subTest(bank=bank):
                frame = tomllib.loads(runtime.render_config(BASE, bank).decode())
                keys = [*frame['MediaLayerKeys'], *frame['NeonExtraLayers'][0]]
                actual = {key['Icon'] for key in keys if key.get('Icon', '').startswith('neon-core-v4/')}
                self.assertEqual(actual, {f'neon-core-v4/{name}-{bank}'
                                          for name in ('cpu', 'ram', 'clock', 'graph-cpu', 'graph-ram')})

    def test_rendered_svg_assets_at_both_widths(self):
        for panel in ((2008, 60), (2170, 60)):
            with self.subTest(panel=panel), tempfile.TemporaryDirectory() as path:
                icons = Path(path)
                history = {key: deque([0, 100, 25], maxlen=60) for key in ('cpu', 'ram')}
                with patch.object(runtime, 'ICONS', icons):
                    runtime.paint(BASE, panel, 1, 14, 53, history)
                self.assertEqual(len(list(icons.glob('*.svg'))), 5)
                for path in icons.glob('*.svg'):
                    svg = ElementTree.parse(path).getroot()
                    self.assertTrue(svg.tag.endswith('}svg'))

    def test_external_config_is_rejected(self):
        frames = [runtime.render_config(BASE, bank) for bank in (0, 1)]
        for bank, frame in enumerate(frames):
            self.assertEqual(runtime.active_bank(frame, frames), bank)
        with self.assertRaisesRegex(ValueError, 'changed externally'):
            runtime.active_bank(frames[0] + b'# edit', frames)


    def test_updater_switches_bank_and_stops_cleanly(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            config = state / 'config.toml'
            frame = runtime.render_config(BASE, 0)
            config.write_bytes(frame)
            (state / 'base.toml').write_text(BASE)
            (state / 'state.json').write_text(json.dumps({
                'panel': [2008, 60], 'base_sha256': visuals.digest(BASE.encode()),
            }))
            fixture = """
from pathlib import Path
import sys
import runtime
runtime.STATE = runtime.ICONS = Path(sys.argv[1])
runtime.CONFIG = runtime.STATE / 'config.toml'
runtime.INTERVAL = 0.1
runtime.run()
"""
            with subprocess.Popen([sys.executable, '-B', '-c', fixture, directory],
                                  cwd=install.HERE, stderr=subprocess.PIPE) as updater:
                try:
                    deadline = time.monotonic() + 5
                    while updater.poll() is None and not (state / 'clock-0.svg').exists():
                        if time.monotonic() >= deadline:
                            self.fail('Updater did not produce both banks')
                        time.sleep(0.03)
                finally:
                    if updater.poll() is None:
                        updater.terminate()
                    _, errors = updater.communicate(timeout=5)
                self.assertEqual(updater.returncode, 0, errors.decode())
            self.assertEqual(len(list(state.glob('*.svg'))), 10)
            runtime.active_bank(config.read_bytes(), [frame, runtime.render_config(BASE, 1)])


class AudioTests(unittest.TestCase):
    def test_silence(self):
        self.assertEqual(music.spectrum(bytes(music.WINDOW * 2)), [0] * (len(music.EDGES) - 1))

    def test_spectrum_band(self):
        frequency = 440
        signal = [round(16000 * math.sin(2 * math.pi * frequency * i / music.RATE))
                  for i in range(music.WINDOW)]
        bars = music.spectrum(struct.pack(f'<{music.WINDOW}h', *signal))
        band = next(i for i, edge in enumerate(music.EDGES[1:]) if edge > frequency)
        self.assertEqual(bars.index(max(bars)), band)
        self.assertTrue(all(0 <= level <= 100 for level in bars))

    def test_screen_brightness_floor(self):
        with patch.object(backend, 'brightness', return_value=5) as set_brightness:
            self.assertEqual(backend.request('desktop', 'screen 0'), 5)
        set_brightness.assert_called_once_with('desktop', 'screen', 5)

    def test_control_rejects_out_of_range(self):
        with self.assertRaises(ValueError):
            backend.request('desktop', 'volume 101')


class InstallerTests(unittest.TestCase):
    def setUp(self):
        sandbox = self.enterContext(tempfile.TemporaryDirectory())
        root = Path(sandbox)
        self.config = root / 'etc/tiny-dfr/config.toml'
        self.config.parent.mkdir(parents=True)
        self.units = root / 'etc/systemd/system'
        self.state = root / 'var/lib/neon'
        self.state.parent.mkdir(parents=True)
        self.binary = root / 'usr/local/libexec/tiny-dfr-neon'
        self.app = root / 'usr/local/lib/neon'
        self.icons = self.config.parent / 'neon'
        self.renderer = True
        self.updater = False
        self.renderer_commands = []
        self.native_checks = []
        self.fail_start = False

        def check_config(binary, config):
            self.assertEqual(binary, self.binary)
            self.native_checks.append(config.read_bytes())

        def control(command, *args, **kwargs):
            if args and args[-1] == install.RENDERER:
                self.renderer_commands.append(command)
                if self.fail_start and command == 'start' and install.dropin().exists():
                    raise RuntimeError('Test startup failure')
                self.renderer = command == 'start'
            if args and args[-1] == install.SERVICE:
                self.updater = command == 'enable'
                if self.updater:
                    alternate = runtime.render_config(BASE, 1)
                    self.config.write_bytes(alternate)
                    os.utime(self.icons / 'clock-1.svg', ns=(1, 2_000_000_000_000_000_000))

        stack = self.enterContext(ExitStack())
        stack.enter_context(patch.multiple(runtime, CONFIG=self.config, STATE=self.state, ICONS=self.icons))
        stack.enter_context(patch.multiple(install, APP=self.app, BINARY=self.binary, UNITS=self.units))
        for name, kwargs in {
            'ctl': {'side_effect': control},
            'show': {'side_effect': lambda unit, prop: (
                '0' if prop == 'NRestarts' else
                f'{{ path={self.binary if install.dropin().exists() else install.STOCK} ; }}')},
            'active': {'side_effect': lambda unit: (
                self.renderer if unit == install.RENDERER else unit == install.SERVICE and self.updater)},
            'detect_panel': {'return_value': (2008, 60)},
            'candidate_binary': {'return_value': b'test renderer'},
            'check_config': {'side_effect': check_config},
            'relabel': {},
        }.items():
            stack.enter_context(patch.object(install, name, **kwargs))
        stack.enter_context(patch.object(install.time, 'sleep'))

    def assert_stock(self):
        self.assertFalse(any(path.exists() for path in [self.state, self.icons, self.app, *install.installed_files()]))
        self.assertTrue(self.renderer)
        self.assertFalse(self.updater)

    def test_fresh_install_without_config_then_remove(self):
        install.install(1000)
        self.assertTrue(self.config.is_file())
        self.assertEqual(self.native_checks, [runtime.render_config(BASE, bank) for bank in (0, 1)])
        self.assertEqual(len(list(self.icons.glob('*.svg'))), 10)
        install.rollback()
        self.assertFalse(self.config.exists())
        self.assert_stock()

    def test_rollback_restores_existing_config_and_mode(self):
        self.config.write_bytes(STOCK_CONFIG)
        self.config.chmod(0o640)
        install.install(1000)
        self.assertEqual((self.state / 'original.toml').read_bytes(), STOCK_CONFIG)
        install.rollback()
        self.assertEqual(self.config.read_bytes(), STOCK_CONFIG)
        self.assertEqual(self.config.stat().st_mode & 0o777, 0o640)
        self.assert_stock()

    def test_recovery_after_failed_service_start(self):
        self.config.write_bytes(STOCK_CONFIG)
        self.fail_start = True
        with self.assertRaisesRegex(RuntimeError, 'Test startup failure'):
            install.install(1000)
        self.assertEqual(self.config.read_bytes(), STOCK_CONFIG)
        self.assert_stock()

    def test_failed_config_validation_leaves_stock_running(self):
        with patch.object(install, 'check_config', side_effect=ValueError('Bad candidate')):
            with self.assertRaisesRegex(ValueError, 'Bad candidate'):
                install.install(1000)
        self.assertEqual(self.renderer_commands, [])
        self.assertFalse(self.config.exists())
        self.assert_stock()

    def test_refuses_to_replace_installed_neon(self):
        self.state.mkdir()
        with self.assertRaisesRegex(ValueError, 'existing NEON'):
            install.install(1000)
        self.assertEqual(self.renderer_commands, [])

    def test_refuses_to_overwrite_manual_edit_at_rollback(self):
        install.install(1000)
        changed = self.config.read_bytes() + b'# edit\n'
        self.config.write_bytes(changed)
        with self.assertRaisesRegex(ValueError, 'changed externally'):
            install.rollback()
        self.assertTrue(self.state.exists())
        self.assertEqual(self.config.read_bytes(), changed)
        self.assertTrue(self.updater)

    def test_tampered_backup_is_rejected(self):
        self.config.write_bytes(STOCK_CONFIG)
        install.install(1000)
        backup = self.state / 'original.toml'
        backup.chmod(0o600)
        backup.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'backup checksum'):
            install.rollback()
        self.assertTrue(self.updater)

    def test_symlink_config_is_rejected(self):
        other = self.config.with_suffix('.orig')
        other.write_bytes(STOCK_CONFIG)
        self.config.symlink_to(other)
        with self.assertRaisesRegex(ValueError, 'regular config'):
            install.install(1000)
        self.assertEqual(other.read_bytes(), STOCK_CONFIG)
        self.assert_stock()
