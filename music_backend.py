#!/usr/bin/python3
"""Read playback state and monitor PCM as the desktop user."""
import cmath
import json
import math
import os
from pathlib import Path
import pwd
import queue
import selectors
import struct
import subprocess
import sys
import threading
import time

STATE = Path('/var/lib/neon-core-v4/state.json')
PREFIX = 'org.mpris.MediaPlayer2'
PLAYER = PREFIX + '.Player'
OBJECT = '/org/mpris/MediaPlayer2'
WINDOW = 1024
RATE = 22050
EDGES = (45, 85, 125, 180, 260, 380, 550, 800, 1200, 1800, 2700, 4200, 8500)


def spectrum(pcm):
    samples = struct.unpack(f'<{WINDOW}h', pcm)
    values = [complex(sample / 32768 * (.5 - .5 * math.cos(2 * math.pi * i / (WINDOW - 1))))
              for i, sample in enumerate(samples)]
    j = 0
    for i in range(1, WINDOW):
        bit = WINDOW >> 1
        while j & bit:
            j ^= bit
            bit >>= 1
        j ^= bit
        if i < j:
            values[i], values[j] = values[j], values[i]
    size = 2
    while size <= WINDOW:
        half = size // 2
        for k in range(half):
            phase = cmath.exp(-2j * math.pi * k / size)
            for i in range(k, WINDOW, size):
                even, odd = values[i], values[i + half] * phase
                values[i], values[i + half] = even + odd, even - odd
        size *= 2
    bars = []
    for lo, hi in zip(EDGES, EDGES[1:]):
        low, high = math.ceil(lo * WINDOW / RATE), math.ceil(hi * WINDOW / RATE)
        amplitude = max((abs(v) for v in values[low:high]), default=0) / (WINDOW / 4)
        db = 20 * math.log10(max(amplitude, 1e-8))
        bars.append(round(100 * max(0, min(1, (db + 65) / 60))))
    return bars


def clean(value):
    return ''.join(char if char.isprintable() else ' ' for char in str(value))[:160]


class Media:
    def __init__(self, bus, dbus):
        self.bus = bus
        self.dbus = dbus
        self.current = None
        self.track_id = None
        self.duration = 0
        self.can_seek = False

    def status(self):
        candidates = []
        for name in self.bus.list_names():
            if not name.startswith(PREFIX + '.'):
                continue
            try:
                obj = self.bus.get_object(name, OBJECT, introspect=False)
                props = self.dbus.Interface(obj, 'org.freedesktop.DBus.Properties')
                values = props.GetAll(PLAYER, timeout=.35)
                if values.get('Metadata', {}).get('xesam:title'):
                    candidates.append((values.get('PlaybackStatus') == 'Playing', name, values))
            except self.dbus.DBusException:
                continue
        if not candidates:
            self.current = None
            self.track_id, self.duration, self.can_seek = None, 0, False
            return ('idle', '', '', 0, 0, 0)
        playing, self.current, values = max(
            candidates, key=lambda item: (item[0], item[1] == self.current))
        meta = values['Metadata']
        self.track_id = meta.get('mpris:trackid')
        self.duration = max(0, int(meta.get('mpris:length', 0)))
        self.can_seek = bool(values.get('CanSeek') and self.track_id and self.duration)
        position = max(0, int(values.get('Position', 0)))
        return ('playing' if playing else 'paused', meta.get('xesam:title', ''),
                ' / '.join(meta.get('xesam:artist', [])), position, self.duration, int(self.can_seek))

    def command(self, command):
        if self.current is None:
            return
        try:
            obj = self.bus.get_object(self.current, OBJECT, introspect=False)
            api = self.dbus.Interface(obj, PLAYER)
            if command.startswith('seek '):
                if self.can_seek and self.track_id and self.duration > 0:
                    fraction = int(command.split()[1])
                    if 0 <= fraction <= 1000:
                        api.SetPosition(self.dbus.ObjectPath(self.track_id),
                                        self.dbus.Int64(self.duration * fraction // 1000), timeout=.35)
            else:
                {'prev': api.Previous, 'toggle': api.PlayPause, 'next': api.Next}[command](timeout=.35)
        except (self.dbus.DBusException, ValueError, IndexError):
            pass


def pactl(*args):
    return subprocess.check_output(['/usr/bin/pactl', *args], text=True, timeout=1.0,
                                   stderr=subprocess.DEVNULL, env={**os.environ, "LC_ALL": "C"}).strip()


def devices(kind):
    return [item for item in json.loads(pactl('-f', 'json', 'list', kind + 's'))
            if item.get('name') and not item['name'].endswith('.monitor')]


def cycle_device(kind):
    items = devices(kind)
    if len(items) < 2:
        return
    names = [item['name'] for item in items]
    old = pactl('get-default-' + kind)
    index = names.index(old) if old in names else -1
    new = names[(index + 1) % len(names)]
    if kind == 'sink':
        old_index = next((item.get('index') for item in items if item['name'] == old), None)
        streams = json.loads(pactl('-f', 'json', 'list', 'sink-inputs'))
        pactl('set-default-sink', new)
        for stream in streams:
            if old_index is not None and str(stream.get('sink')) == str(old_index):
                try:
                    pactl('move-sink-input', str(stream['index']), new)
                except subprocess.SubprocessError:
                    pass  # The application may have already moved or closed.
    else:
        pactl('set-default-source', new)


def audio_action(command):
    if command == b'audio-out':
        cycle_device('sink')
    elif command == b'audio-in':
        cycle_device('source')
    elif command == b'audio-mic':
        pactl('set-source-mute', '@DEFAULT_SOURCE@', 'toggle')
    output = pactl('get-default-sink')
    source = pactl('get-default-source')
    label = lambda kind, name: next((item.get('description', name)
                                    for item in devices(kind) if item['name'] == name), name)
    muted = pactl('get-source-mute', source).lower().endswith('yes')
    return label('sink', output), label('source', source), 'muted' if muted else 'live'


def metadata_worker(dbus, requests, emit, playing):
    media = None
    visible = False
    refresh = 0.0
    while True:
        delay = max(0.0, refresh - time.monotonic()) if visible else None
        try:
            command = requests.get(timeout=delay)
        except queue.Empty:
            command = b''
        if command in (b'show', b'idle'):
            visible, refresh = True, 0.0
        elif command == b'hide':
            visible = False
            playing.clear()
        elif command in (b'audio', b'audio-out', b'audio-in', b'audio-mic'):
            try:
                status = audio_action(command)
            except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
                status = ('Unavailable', 'Unavailable', 'unknown')
            emit('audio\t' + '\t'.join(map(clean, status)))
        elif command and visible and media:
            media.command(command.decode('ascii'))
            refresh = 0.0
        if visible and time.monotonic() >= refresh:
            refresh = time.monotonic() + 0.8
            try:
                if media is None:
                    media = Media(dbus.SessionBus(), dbus)
                status = media.status()
            except (dbus.DBusException, ValueError, TypeError):
                media = None
                status = ('idle', '', '', 0, 0, 0)
            if status[0] == 'playing':
                playing.set()
            else:
                playing.clear()
            emit('track\t' + '\t'.join(map(clean, status)))


def main():
    user = pwd.getpwuid(json.loads(STATE.read_text())['uid'])
    if user.pw_uid == 0:
        raise ValueError('Expected desktop account')
    os.initgroups(user.pw_name, user.pw_gid)
    os.setgid(user.pw_gid)
    os.setuid(user.pw_uid)
    runtime = f'/run/user/{user.pw_uid}'
    os.environ.update(XDG_RUNTIME_DIR=runtime, DBUS_SESSION_BUS_ADDRESS=f'unix:path={runtime}/bus',
                      PULSE_SERVER=f"unix:{runtime}/pulse/native", HOME=user.pw_dir)
    import dbus
    output_lock = threading.Lock()

    def emit(line):
        with output_lock:
            print(line, flush=True)

    requests = queue.Queue()
    playing = threading.Event()
    threading.Thread(target=metadata_worker, args=(dbus, requests, emit, playing), daemon=True).start()
    events = selectors.DefaultSelector()
    events.register(sys.stdin, selectors.EVENT_READ, 'command')
    process = None
    mode = b'hide'
    command_buffer = b''
    audio_buffer = b''
    audio_tail = b''
    next_audio_attempt = 0.0
    last_bars = 0.0

    def stop_audio():
        nonlocal process, audio_buffer, audio_tail
        if process is not None:
            events.unregister(process.stdout)
            if process.poll() is None:
                process.kill()
            process.wait()
            process.stdout.close()
            process = None
        audio_buffer = b''
        audio_tail = b''

    try:
        while True:
            for key, _ in events.select(.1):
                data = os.read(key.fd, 8192)
                if key.data == 'audio':
                    if not data:
                        stop_audio()
                        emit('bars')
                        continue
                    # Use overlapping windows so a frame can be computed
                    # before another full 1024 samples have arrived.
                    data = audio_tail + data
                    even = len(data) & ~1
                    audio_tail = data[even:]
                    audio_buffer = (audio_buffer + data[:even])[-WINDOW * 2:]
                    if len(audio_buffer) == WINDOW * 2 and time.monotonic() - last_bars >= .030:
                        emit('bars\t' + '\t'.join(map(str, spectrum(audio_buffer))))
                        last_bars = time.monotonic()
                    continue
                if not data:
                    return
                command_buffer += data
                while b'\n' in command_buffer:
                    command, command_buffer = command_buffer.split(b'\n', 1)
                    if command in (b'show', b'idle', b'hide'):
                        mode, next_audio_attempt = command, 0.0
                        if mode == b'hide':
                            stop_audio()
                    if command in (b'show', b'idle', b'hide', b'audio', b'audio-out',
                                   b'audio-in', b'audio-mic', b'prev', b'toggle', b'next') or command.startswith(b'seek '):
                        requests.put(command)
            capture = mode == b'show' or (mode == b'idle' and playing.is_set())
            if not capture and process is not None:
                stop_audio()
                emit('bars')
            if capture and process is None and time.monotonic() >= next_audio_attempt:
                next_audio_attempt = time.monotonic() + 1.0
                try:
                    process = subprocess.Popen(
                        ['/usr/bin/parec', '--raw', '--device=@DEFAULT_MONITOR@',
                         '--format=s16le', f'--rate={RATE}', '--channels=1', '--latency-msec=20'],
                        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
                    events.register(process.stdout, selectors.EVENT_READ, 'audio')
                except OSError:
                    emit('bars')
    finally:
        stop_audio()


if __name__ == '__main__':
    main()
