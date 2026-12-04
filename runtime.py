#!/usr/bin/env python3
import fcntl
import json
import math
import re
from threading import Event
import signal
import tomllib
from collections import deque
from pathlib import Path
import visuals as v

STATE=Path('/var/lib/neon-core-v4')
ICONS=Path('/etc/tiny-dfr/neon-core-v4')
CONFIG=Path('/etc/tiny-dfr/config.toml')
INTERVAL = 2
HISTORY_SAMPLES = 60


def inline(key):
    return '{ ' + ', '.join(f'{name} = {json.dumps(value)}' for name, value in key.items()) + ' }'


def cell_width(panel,slots,stretch=1,shift=True):
    width,height=panel
    count=slots+(1 if width>=2170 else 0)
    unit=(width-(22 if shift else 0)-16*(count-1))/count
    return max(48,int(unit+math.floor((stretch-1)*(unit+16)))-4),height-8

def graph_svg(kind,history,interval,width,height):
    color='#00edff' if kind=='cpu' else '#ed54ff'
    capacity=max(2,getattr(history,'maxlen',None) or 60)
    values=[max(0,min(100,float(x))) for x in history][-capacity:]
    value=round(values[-1]) if values else 0
    content=v.fit_text(kind.upper(),8,2,65,12,color,proportional=True)
    content+=v.fit_text(f'{round(capacity*interval)}s',width/2-35,2,70,10,'#567384',proportional=True)
    content+=v.fit_text(f'{value}%',width-100,2,90,12,'#efffff',proportional=True)
    plot_y,plot_h=19,height-23
    for level in (0,.5,1):
        content+=f'<rect x="8" y="{plot_y+plot_h*level:g}" width="{width-16}" height=".6" fill="#13232c"/>'
    points=[]
    if len(values)==1:values=[values[0],values[0]]
    for i,val in enumerate(values):
        points.append((8+(i+capacity-len(values))*(width-16)/(capacity-1),plot_y+plot_h*(1-val/100)))
    # Solid filled quadrilaterals avoid librsvg's clipped stroke/opacity layers.
    for (x1,y1),(x2,y2) in zip(points,points[1:]):
        length=max(.001,math.hypot(x2-x1,y2-y1));nx=-(y2-y1)/length;ny=(x2-x1)/length
        pts=[(x1+nx,y1+ny),(x2+nx,y2+ny),(x2-nx,y2-ny),(x1-nx,y1-ny)]
        content+='<polygon fill="'+color+'" points="'+' '.join(f'{x:g},{y:g}' for x,y in pts)+'"/>'
    return v.frame(content,width,height,color)

def render_config(base, bank):
    config = tomllib.loads(base)
    keys = config['MediaLayerKeys']
    for key in keys:
        match = re.fullmatch(r'neon-core-v3/(cpu|ram|clock)-[01]', key.get('Icon', ''))
        if match:
            key['Icon'] = f'neon-core-v4/{match[1]}-{bank}'
    start, end, _ = v.array_bounds(base)
    media = ''.join(f'    {inline(key)},\n' for key in keys)
    graphs = [inline({'Icon': f'neon-core-v4/graph-{kind}-{bank}', 'Action': [], 'Stretch': 6})
              for kind in ('cpu', 'ram')]
    return (base[:start + 1] + '\n' + media + base[end:]
            + '\nNeonFnToggle = true\nNeonExtraLayers = [\n'
            + '    [' + ', '.join(graphs) + '],\n]\n').encode()


def paint(base, panel, bank, cpu, ram, history):
    v.configure(base,*panel)
    for kind,value in [('cpu',cpu),('ram',ram)]:v.atomic(ICONS/f'{kind}-{bank}.svg',v.svg(kind,value))
    v.atomic(ICONS/f'clock-{bank}.svg',v.clock_svg())
    shift=tomllib.loads(base).get('EnablePixelShift',True)
    width,height=cell_width(panel,12,stretch=6,shift=shift)
    for kind in ('cpu','ram'):
        v.atomic(ICONS/f'graph-{kind}-{bank}.svg',graph_svg(kind,history[kind],INTERVAL,width,height))

def active_bank(config, frames):
    try:
        return frames.index(config)
    except ValueError:
        raise ValueError('Config changed externally; refusing to overwrite it') from None


def run():
    stopping = Event()
    signal.signal(signal.SIGTERM, lambda *_: stopping.set())
    with (STATE / 'runtime.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = json.loads((STATE / 'state.json').read_text())
        base = (STATE / 'base.toml').read_text()
        if v.digest(base.encode()) != state['base_sha256']:
            raise ValueError('Base checksum changed')
        frames = [render_config(base, bank) for bank in (0, 1)]
        bank = active_bank(CONFIG.read_bytes(), frames)
        history = {key: deque(maxlen=HISTORY_SAMPLES) for key in ('cpu', 'ram')}
        previous = v.sample()
        while not stopping.wait(INTERVAL):
            current = v.sample()
            elapsed, idle = current[0] - previous[0], current[1] - previous[1]
            previous = current
            cpu = max(0, min(100, round(100 * (1 - idle / elapsed)))) if elapsed > 0 else 0
            ram = v.ram()
            history['cpu'].append(cpu)
            history['ram'].append(ram)
            next_bank = 1 - bank
            paint(base, state['panel'], next_bank, cpu, ram, history)
            v.commit_config(CONFIG, frames[next_bank], v.digest(frames[bank]))
            bank = next_bank


if __name__ == '__main__':
    run()
