"""Back up / restore the Crush80 VIA keymap + lighting, and read the firmware CRC. Linux hidraw, stdlib only.
  python3 -I scripts/via_backup.py save    [file.json]      read-only
  python3 -I scripts/via_backup.py restore  file.json [--apply] [--save-lighting]
        without --apply: only prints what differs. --apply writes changed keys one at a time (VIA 0x05,
        the same write usevia.app does) and re-reads all of them; --save-lighting also stores lighting (0x09).
  python3 -I scripts/via_backup.py fwinfo                   firmware version + CRC (wired only, read-only)
Opens only the interface whose HID usage page is 0xFF60 (VIA) or, for fwinfo, 0xFFEF report 5 with command
0x01. Never touches the 0xFF1C interface. V0106 has no 0x13 bulk write and 0x04 is unimplemented."""
import os, sys, glob, json, select, time
VID = '0000320F'; PIDS = {'00005055': 'wired', '00005088': '2.4G dongle'}
LAYERS, ROWS, COLS = 4, 8, 16
LIGHT_IDS = {1: 'brightness', 2: 'effect', 3: 'speed', 4: 'hue_sat'}

def find(usage_page):
    hits = []
    for h in sorted(glob.glob('/sys/class/hidraw/hidraw*')):
        ue = open(h + '/device/uevent').read()
        hid = next((l.split('=')[1] for l in ue.splitlines() if l.startswith('HID_ID=')), '')
        parts = hid.split(':')
        if len(parts) != 3 or parts[1] != VID or parts[2] not in PIDS: continue
        desc = open(h + '/device/report_descriptor', 'rb').read()
        if b'\x06\x1c\xff' in desc: continue          # never the 0xFF1C wireless-control interface
        if bytes([0x06, usage_page & 0xFF, usage_page >> 8]) in desc:   # 0xFFEF sits mid-descriptor on interface 2
            hits.append(('/dev/' + os.path.basename(h), PIDS[parts[2]]))
    if len(hits) != 1: sys.exit(f'expected exactly one Crush80 interface with usage page {usage_page:#06x}, found {hits}')
    return hits[0]

class Via:
    def __init__(s):
        s.path, s.link = find(0xFF60); s.fd = os.open(s.path, os.O_RDWR)
    def x(s, *b, wait=2.0):
        while select.select([s.fd], [], [], 0)[0]: os.read(s.fd, 64)
        os.write(s.fd, b'\x00' + bytes(b) + b'\x00' * (32 - len(b)))
        if not select.select([s.fd], [], [], wait)[0]: sys.exit(f'no reply to {bytes(b[:4]).hex()}')
        r = os.read(s.fd, 64)
        if r[0] != b[0]: sys.exit(f'unexpected reply {r[:8].hex()} to {bytes(b[:4]).hex()}')
        return r
    def check(s):
        r = s.x(0x01)
        if r[1:3] != b'\x00\x0b': sys.exit(f'VIA protocol {r[1:3].hex()}, expected 000b')
    def keymap(s):
        out = bytearray()
        for row_off in range(0, LAYERS * ROWS * COLS * 2, 32):        # aligned reads: 28 + 4 bytes per row
            for o, n in ((row_off, 28), (row_off + 28, 4)):
                r = s.x(0x12, o >> 8, o & 0xFF, n)
                if r[1:4] != bytes([o >> 8, o & 0xFF, n]): sys.exit(f'bad 0x12 reply at {o}')
                out += r[4:4 + n]
        return [[[int.from_bytes(out[((l * ROWS + r) * COLS + c) * 2:][:2], 'big') for c in range(COLS)]
                 for r in range(ROWS)] for l in range(LAYERS)]
    def lighting(s):
        v = {}
        for i, name in LIGHT_IDS.items():
            r = s.x(0x08, 3, i); v[name] = list(r[3:5]) if i == 4 else r[3]
        return v

def save(path):
    v = Via(); v.check()
    data = {'saved': time.strftime('%Y-%m-%dT%H:%M:%S'), 'link': v.link, 'keymap': v.keymap(), 'lighting': v.lighting()}
    with open(path, 'x') as f: json.dump(data, f, indent=1)      # refuses to overwrite an existing backup
    print(f'saved {path} over {v.link}: {LAYERS} layers x {ROWS}x{COLS} keys, lighting {data["lighting"]}')

def restore(path, apply, save_lighting):
    want = json.load(open(path)); v = Via(); v.check()
    have = v.keymap()
    diff = [(l, r, c) for l in range(LAYERS) for r in range(ROWS) for c in range(COLS) if want['keymap'][l][r][c] != have[l][r][c]]
    for l, r, c in diff: print(f'  layer {l} ({r},{c}): {have[l][r][c]:#06x} -> {want["keymap"][l][r][c]:#06x}')
    lh = v.lighting(); ld = {k: (lh[k], want['lighting'][k]) for k in LIGHT_IDS.values() if lh[k] != want['lighting'][k]}
    for k, (a, b) in ld.items(): print(f'  lighting {k}: {a} -> {b}')
    print(f'{len(diff)} keys and {len(ld)} lighting values differ over {v.link}')
    if not apply or (not diff and not ld): return len(diff), len(ld)
    for l, r, c in diff:
        k = want['keymap'][l][r][c]; v.x(0x05, l, r, c, k >> 8, k & 0xFF)
    for i, name in LIGHT_IDS.items():
        if name in ld: b = ld[name][1]; v.x(0x07, 3, i, *(b if isinstance(b, list) else [b]))
    if save_lighting and ld: v.x(0x09, 3)
    after = v.keymap(); bad = [(l, r, c) for l, r, c in diff if after[l][r][c] != want['keymap'][l][r][c]]
    full = after == want['keymap']
    print(f'wrote {len(diff)} keys; read back: {"all 512 keys match the backup" if full else f"MISMATCH ({len(bad)} written keys wrong)"}')
    if not full: sys.exit(1)
    return 0, 0

def fwinfo():
    path, link = find(0xFFEF)
    if link != 'wired': sys.exit('fwinfo needs the cable')
    fd = os.open(path, os.O_RDWR)
    while select.select([fd], [], [], 0)[0]: os.read(fd, 64)
    os.write(fd, bytes([0x05, 0x01, 0x00, 0x00]) + b'\xff' * 29 + b'\x00' * 31)
    if not select.select([fd], [], [], 2)[0]: sys.exit('no reply')
    r = os.read(fd, 64)
    if r[:4] != bytes([5, 1, 8, 0]): sys.exit(f'unexpected reply {r[:12].hex()}')
    print(f'firmware version {int.from_bytes(r[4:8], "little"):#x}  CRC {int.from_bytes(r[8:12], "little"):#010x}')

if __name__ == '__main__':
    a = sys.argv[1:]
    if a[:1] == ['save']: save(a[1] if len(a) > 1 else time.strftime('crush80-via-%Y%m%d-%H%M%S.json'))
    elif a[:1] == ['restore'] and len(a) >= 2: restore(a[1], '--apply' in a, '--save-lighting' in a)
    elif a[:1] == ['fwinfo']: fwinfo()
    else: sys.exit(__doc__)
