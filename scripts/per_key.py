"""RGB control of all 109 LEDs the stock firmware drives, on a Crush80 running the direct-mode patch v3
(build/keyboard_V0106_direct.bin). Linux hidraw, stdlib only.
  python3 -I scripts/per_key.py info                          patch version, which groups are in direct mode
  python3 -I scripts/per_key.py fill ff0000 [keys|side|all]   one colour (default all), that group goes direct
  python3 -I scripts/per_key.py set 0=ff0000 1-12=00ff00 92-108=0000ff   LEDs or ranges; their groups go direct
  python3 -I scripts/per_key.py rainbow [keys|side|all]        hue sweep across the group
  python3 -I scripts/per_key.py walk [first-last] [ms]         light one LED at a time (default 0-108)
  python3 -I scripts/per_key.py frame file.json                JSON list of 92 or 109 [R, G, B]
  python3 -I scripts/per_key.py on|off [keys|side|all]         direct mode on / back to the stock effect
Groups: keys = LEDs 0-91 (row by row, left to right; Caps Lock 51+52, Enter 63+64, Space 83 with 82/84 beside
it), side = LEDs 92-108 (side bar and logo). A group not in direct mode keeps the stock effect.
Colours go through the firmware's gamma 2.2 table (send normal sRGB-like values; no host gamma), then are scaled
by the keyboard's own brightness (max 192/255). Works on the cable or the dongle.
Nothing is written to flash: after a power cycle everything is stock. Refuses to send anything unless the
patch identifies itself as v3."""
import os, sys, json, time, colorsys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import via_backup

NLED, KEYS, PER = 109, 92, 9
GROUPS = {'keys': (1, range(0, KEYS)), 'side': (2, range(KEYS, NLED)), 'all': (3, range(0, NLED))}

def group_of(led): return 1 if led < KEYS else 2

def packets_for(colours):
    """colours: {led: (r, g, b)} -> list of 07 7F first n RGB... packets, consecutive runs of <= 9 LEDs."""
    out, leds = [], sorted(colours)
    for led in leds:
        if not 0 <= led < NLED: raise ValueError(f'LED {led} out of range 0-{NLED - 1}')
    i = 0
    while i < len(leds):
        run = [leds[i]]
        while i + len(run) < len(leds) and leds[i + len(run)] == run[-1] + 1 and len(run) < PER: run.append(leds[i + len(run)])
        p = [0x07, 0x7F, run[0], len(run)]
        for led in run: p += [v & 0xFF for v in colours[led]]
        out.append(p); i += len(run)
    return out

def parse_rgb(s):
    s = s.lstrip('#')
    if len(s) != 6: raise ValueError(f'colour {s!r}: use RRGGBB')
    return tuple(int(s[k:k + 2], 16) for k in (0, 2, 4))

def parse_range(s):
    lo, _, hi = s.partition('-'); return range(int(lo), int(hi or lo) + 1)

def parse_set(args):
    c = {}
    for a in args:
        where, col = a.split('=')
        for led in parse_range(where): c[led] = parse_rgb(col)
    return c

class Keyboard:
    def __init__(s):
        s.v = via_backup.Via(); s.v.check()
        r = s.v.x(0x07, 0x7F, 0xFD)
        if r[4:8] != b'RGB\x03': sys.exit(f'the v3 direct-mode patch is not installed (reply {r[:11].hex()}); nothing sent')
        s.mask, s.nled, s.gamma = r[8], r[9], r[11]
    def send(s, p):
        r = s.v.x(*p)
        if r[1:4] != bytes(p[1:4]): sys.exit(f'bad reply {r[:6].hex()} to {bytes(p[:4]).hex()}')
    def colours(s, c):
        for p in packets_for(c): s.send(p)
    def set_mask(s, m): s.send([0x07, 0x7F, 0xFE, m]); s.mask = m

def describe(mask): return ', '.join(f'{n} {"direct" if mask & b else "stock"}' for n, b in (('keys', 1), ('side bar + logo', 2)))

def main(a):
    cmds = ('info', 'fill', 'set', 'rainbow', 'walk', 'frame', 'on', 'off')
    if not a or a[0] not in cmds: sys.exit(__doc__)
    cmd, kb = a[0], Keyboard()
    grp = lambda i: GROUPS[a[i]] if len(a) > i else GROUPS['all']
    if cmd == 'info':
        g = f'gamma {kb.gamma / 10:g}' if kb.gamma else 'no gamma (first v3 builds)'
        print(f'patch v3 on {kb.v.link}: {describe(kb.mask)}; {kb.nled} LEDs; {g}'); return
    if cmd in ('on', 'off'):
        bit = grp(1)[0]; kb.set_mask(kb.mask | bit if cmd == 'on' else kb.mask & ~bit); print(describe(kb.mask)); return
    t = time.time()
    if cmd == 'fill':
        bit, leds = grp(2); c = {i: parse_rgb(a[1]) for i in leds}
    elif cmd == 'set':
        c = parse_set(a[1:]); bit = 0
        for led in c: bit |= group_of(led)
    elif cmd == 'rainbow':
        bit, leds = grp(1); leds = list(leds)
        c = {i: tuple(round(255 * x) for x in colorsys.hsv_to_rgb(k / len(leds), 1, 1)) for k, i in enumerate(leds)}
    elif cmd == 'frame':
        f = json.load(open(a[1]))
        if len(f) not in (KEYS, NLED) or any(len(x) != 3 or not all(0 <= v <= 255 for v in x) for x in f):
            sys.exit(f'need {KEYS} or {NLED} [R,G,B] triplets 0-255')
        c = {i: tuple(x) for i, x in enumerate(f)}; bit = 3 if len(f) == NLED else 1
    elif cmd == 'walk':
        leds = parse_range(a[1]) if len(a) > 1 else range(NLED)
        ms = int(a[2]) if len(a) > 2 else 400
        bit = 0
        for led in leds: bit |= group_of(led)
        kb.colours({i: (0, 0, 0) for i in leds}); kb.set_mask(kb.mask | bit)
        for i in leds:
            kb.colours({i: (255, 255, 255)}); print(f'LED {i}', flush=True); time.sleep(ms / 1000)
            kb.colours({i: (0, 0, 0)})
        return
    kb.colours(c)
    if kb.mask | bit != kb.mask: kb.set_mask(kb.mask | bit)
    print(f'sent {len(c)} LEDs in {(time.time() - t) * 1000:.0f} ms over {kb.v.link}; {describe(kb.mask)}')

if __name__ == '__main__':
    main(sys.argv[1:])
