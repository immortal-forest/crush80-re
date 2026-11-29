"""Compare MockTest dumps of original vs patched firmware. Usage: python3 -I mock/compare.py mock/original.txt mock/patched.txt"""
import sys
def load(p):
    d = {}
    for l in open(p):
        k = l.rstrip('\n').split('|')
        d['|'.join(k[:-1])] = k[-1]
    return d
o, p = load(sys.argv[1]), load(sys.argv[2])

def spi_rgb(h):
    b = bytes.fromhex(h); leds = []
    for i in range(109):
        bits = b[24 * i:24 * i + 24]
        if any(x not in (0xF0, 0xC0) for x in bits): leds.append(None); continue
        v = [int(''.join('1' if x == 0xF0 else '0' for x in bits[8 * c:8 * c + 8]), 2) for c in range(3)]
        leds.append((v[1], v[0], v[2]))          # sent G,R,B -> R,G,B
    return leds
def frame_rgb(h): b = bytes.fromhex(h); return [tuple(b[3 * i:3 * i + 3]) for i in range(109)]

scen = sorted({k.rsplit('|', 1)[0] for k in o if not k.startswith('meta')}, key=lambda s: list(o).index(s + '|status'))
for s in scen:
    diffs = []
    for f in ('status', 'sp', 'state80800', 'frame', 'spi', 'host', 'pkt'):
        a, b = o[f'{s}|{f}'], p[f'{s}|{f}']
        if a == b: continue
        if f == 'state80800':
            ba, bb = bytes.fromhex(a), bytes.fromhex(b)
            diffs.append('state ' + ', '.join(f'{0x80800 + i:#x}: {ba[i]}->{bb[i]}' for i in range(len(ba)) if ba[i] != bb[i]))
        elif f == 'spi':
            ra, rb = spi_rgb(a), spi_rgb(b)
            ch = [i for i in range(109) if ra[i] != rb[i]]
            diffs.append(f'LED output differs on {len(ch)} LEDs ({min(ch)}-{max(ch)}); e.g. LED{ch[0]} {ra[ch[0]]}->{rb[ch[0]]}, LED{ch[-1]} {ra[ch[-1]]}->{rb[ch[-1]]}')
        elif f == 'frame':
            fa, fb = frame_rgb(a), frame_rgb(b); ch = [i for i in range(109) if fa[i] != fb[i]]
            diffs.append(f'frame buffer differs on {len(ch)} LEDs ({min(ch)}-{max(ch)})')
        elif f == 'host':
            ba, bb = bytes.fromhex(a), bytes.fromhex(b); ch = [i for i in range(len(ba)) if ba[i] != bb[i]]
            diffs.append(f'host buffer bytes changed: {len(ch)} (0x{0x9FD60 + ch[0]:x}-0x{0x9FD60 + ch[-1]:x})')
        else: diffs.append(f'{f}: {a[:40]} -> {b[:40]}')
    print(f'{s:28s} ' + ('SAME' if not diffs else 'DIFF\n' + '\n'.join('      ' + x for x in diffs)))
print('steps original vs patched:', ', '.join(f"{s.split('|')[0]}:{o[s + '|steps']}/{p[s + '|steps']}" for s in scen if o[s + '|steps'] != p[s + '|steps']))

# Expected output, computed independently of the firmware: LED = gamma22[host] * BRI_TAB[brightness] >> 8 for the
# direct groups, stock output for the rest. Any mismatch fails the run.
LUT = [round(255 * (v / 255) ** 2.2) for v in range(256)]
BRI = [0, 21, 42, 63, 84, 105, 126, 147, 168, 192]
CASES = {'enc_keys': (1, 9), 'enc_side': (2, 9), 'enc_all': (3, 9), 'enc_all_bri4': (3, 4), 'enc_all_bri0': (3, 0)}
bad = 0
for name, (mask, lvl) in CASES.items():
    h = bytes.fromhex(p[f'{name}|after|host'])
    got, stock = spi_rgb(p[f'{name}|after|spi']), spi_rgb(o[f'{name}|after|spi'])
    for i in range(109):
        direct = mask & (1 if i < 92 else 2)
        want = tuple(LUT[h[3 * i + c]] * BRI[lvl] >> 8 for c in range(3)) if direct else stock[i]
        if got[i] != want:
            bad += 1
            if bad <= 5: print(f'EXPECTED FAIL {name} LED{i}: got {got[i]} want {want}')
print(f'expected-value check: {len(CASES)} cases x 109 LEDs, {bad} mismatches')
if bad: sys.exit(1)
