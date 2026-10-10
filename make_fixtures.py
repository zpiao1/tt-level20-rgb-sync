"""Write tests/fixtures.json from the Python implementation, so the Rust port
can be held to byte-identical output (src/parity.rs). Run: python make_fixtures.py"""
import json
import random

import ledcolor as lc
import render
import tt_level20
from leds import ALL_INDEXES, DECORATIVE, KEYS, OUTER_FRAME

random.seed(20261010)
rgb = lambda: [random.randrange(256) for _ in range(3)]
edge = [[0, 0, 0], [255, 255, 255], [128, 128, 128], [1, 0, 0], [255, 0, 0], [0, 255, 255], [105, 37, 12], [254, 254, 255]]

normalize = [[c, list(lc.normalize_for_leds(tuple(c)))] for c in edge + [rgb() for _ in range(5000)]]
scale = []
for _ in range(5000):
    c, f = rgb(), random.choice([random.uniform(0, 3), 0.5, 1.5, 2.5, 1.0])
    scale.append([c, f, list(lc.scale(tuple(c), f))])
blend = []
for i in range(20000):
    a, b = (edge[i % len(edge)] if i < 64 else rgb()), rgb()
    t = random.choice([random.random(), 0.0, 1.0, 0.5, -0.1, 1.1]) if i % 7 == 0 else random.random()
    blend.append([a, b, t, list(lc.blend(tuple(a), tuple(b), t))])
ease = [[t, lc.ease(t)] for t in [random.uniform(-0.5, 1.5) for _ in range(2000)]]


def frame_list(frame):
    return [list(frame[i]) for i in ALL_INDEXES]


frames = []
for _ in range(100):
    base, level, amount = rgb(), random.choice([0.0, random.random(), 1.0]), random.choice([render.PULSE_BOOST, random.uniform(0, 3)])
    frames.append([base, level, amount, frame_list(render.frame_for(tuple(base), level, amount))])


class Capture:
    def __init__(self):
        self.reports = []

    def write(self, data):
        self.reports.append(bytes(data).hex())
        return len(data)

    def read(self, n):
        return b""


tt_level20.time.sleep = lambda s: None
kb = object.__new__(tt_level20.Level20)
kb.dev = Capture()
kb.state = {i: (0, 0, 0) for i in ALL_INDEXES}
kb.enter_software_mode()
sequence = []
shown = (0xAE, 0x5F, 0x42)
for step in range(120):
    kind = step % 4
    if kind == 0:
        shown = tuple(rgb())
        level = 0.0
    else:
        level = random.random()
    sequence.append([list(shown), level, render.PULSE_BOOST])
    kb.set_leds(render.frame_for(shown, level, render.PULSE_BOOST))

with open("tests/fixtures.json", "w") as f:
    json.dump({
        "groups": {"all": ALL_INDEXES, "keys": KEYS, "decorative": DECORATIVE, "outer_frame": OUTER_FRAME},
        "normalize": normalize, "scale": scale, "blend": blend, "ease": ease, "frames": frames,
        "reports": {"sequence": sequence, "bytes": kb.dev.reports},
    }, f, separators=(",", ":"))
print("fixtures: normalize %d, scale %d, blend %d, ease %d, frames %d, reports %d" % (
    len(normalize), len(scale), len(blend), len(ease), len(frames), len(kb.dev.reports)))
