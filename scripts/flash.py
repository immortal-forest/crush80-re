"""Flash a Crush80 V0106 image over the USB cable, with hard safety checks. The OTA transfer is scripts/ota.py
(its packets are byte-identical to the transfer already proven on this keyboard).
  python3 -I scripts/flash.py IMAGE --backup BACKUP.json            dry run: every check, nothing written
  python3 -I scripts/flash.py IMAGE --backup BACKUP.json --flash    the same checks, then flash after typing FLASH
IMAGE must be images/keyboard_V0106.bin (stock, for a rehearsal) or exactly what scripts/build_patch.py builds
from it right now. Before anything is sent:
  image  Telink header (KNLT, 5D 02 at 0x06), size field == length, 16-byte aligned body, CRC trailer, <= 256 KB
  board  exactly one Crush80 interface of each kind, on the cable (unplug the dongle), firmware CRC reads back
         as stock V0106, our current build or an earlier build listed in PREVIOUS, VIA protocol 11, and BACKUP matches the board's keymap+lighting now
After: waits for the board to come back, reads the firmware CRC (must equal the image's), checks VIA, and for the
patched image asks the patch to identify itself (07 7F FD). Then restore the keymap with via_backup.py."""
import os, sys, struct, zlib, time, select, argparse
HERE = os.path.dirname(os.path.abspath(__file__)); ROOT = os.path.dirname(HERE)
sys.path[:0] = [HERE]
import via_backup, build_patch, ota

STOCK = os.path.join(ROOT, 'images', 'keyboard_V0106.bin')
STOCK_CRC = 0x071A0EAF
PREVIOUS = {0x0F374392: 'patch v2 (flashed 2026-11-29)', 0x43EB38B4: 'patch v3 first build (flashed 2026-11-29)',
            0x9DD57EFC: 'patch v3.1, no gamma (flashed 2026-11-29)',
            0xD9B507ED: 'patch v3.2, gamma (flashed 2026-11-29)'}   # earlier builds a board may still run, or a rollback image

def fail(msg): sys.exit(f'STOP: {msg}')
def ok(msg): print(f'  ok   {msg}')

def check_image(path):
    img = open(path, 'rb').read()
    stock = open(STOCK, 'rb').read()
    patched, _ = build_patch.build(stock)
    if img == stock: kind = 'stock V0106'
    elif img == patched: kind = 'patched V0106 (build_patch.py)'
    elif struct.unpack_from('<I', img, len(img) - 4)[0] in PREVIOUS: kind = 'earlier build, ' + PREVIOUS[struct.unpack_from('<I', img, len(img) - 4)[0]]
    else: fail(f'{path} is neither stock V0106, the current build_patch.py output nor an earlier build in PREVIOUS')
    if img[0x20:0x24] != b'KNLT' or img[6:8] != b'\x5d\x02': fail('Telink header missing')
    if struct.unpack_from('<I', img, 0x18)[0] != len(img): fail('size field != file length')
    if (len(img) - 4) % 16: fail('body not 16-byte aligned (OTA would end with error 0x0B)')
    crc = struct.unpack_from('<I', img, len(img) - 4)[0]
    if (~zlib.crc32(img[:-4])) & 0xffffffff != crc: fail('CRC trailer wrong')
    if len(img) > 0x40000: fail('bigger than the 256 KB OTA bank')
    ok(f'image {path}: {kind}, {len(img)} bytes, CRC {crc:#010x}')
    known = dict(PREVIOUS)
    known[STOCK_CRC] = 'stock V0106'
    known[struct.unpack_from('<I', patched, len(patched) - 4)[0]] = 'patched V0106 (current build)'
    return kind, crc, known

def fwinfo():
    path, link = via_backup.find(0xFFEF)
    if link != 'wired': fail('the update interface is not on the cable')
    fd = os.open(path, os.O_RDWR)
    try:
        while select.select([fd], [], [], 0)[0]: os.read(fd, 64)
        os.write(fd, bytes([0x05, 0x01, 0x00, 0x00]) + b'\xff' * 29 + b'\x00' * 31)   # identity query, not OTA START
        if not select.select([fd], [], [], 2)[0]: fail('no reply to the firmware identity query')
        r = os.read(fd, 64)
    finally: os.close(fd)
    if r[:4] != bytes([5, 1, 8, 0]): fail(f'unexpected identity reply {r[:12].hex()}')
    return int.from_bytes(r[8:12], 'little')

def check_board(backup, known):
    crc = fwinfo()
    if crc not in known: fail(f'board reports firmware CRC {crc:#010x}: not stock V0106 or our build, refusing')
    ok(f'board on the cable runs {known[crc]} (CRC {crc:#010x})')
    v = via_backup.Via()
    if v.link != 'wired': fail('VIA interface is on the dongle: unplug the dongle')
    v.check(); ok('VIA protocol 11')
    os.close(v.fd)
    nk, nl = via_backup.restore(backup, False, False)
    if nk or nl: fail(f'backup {backup} does not match the board now; take a fresh one with via_backup.py save')
    ok(f'backup {backup} matches the board (all {via_backup.LAYERS * via_backup.ROWS * via_backup.COLS} keys + lighting)')
    return crc

def wait_back(timeout=40):
    t = time.time()
    while time.time() - t < timeout:
        time.sleep(1)
        try:
            path, link = via_backup.find(0xFFEF)
            if link == 'wired': time.sleep(1); return True
        except SystemExit: pass
    return False

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('image'); ap.add_argument('--backup', required=True); ap.add_argument('--flash', action='store_true')
    a = ap.parse_args()
    print('Image checks'); kind, img_crc, known = check_image(a.image)
    pkts = ota.packets(open(a.image, 'rb').read())
    print('Board checks (read-only)'); cur = check_board(a.backup, known)
    if cur == img_crc: print('  note the board already runs this image (fine for a rehearsal)')
    dev, link = via_backup.find(0xFFEF)
    if link != 'wired': fail('the update interface is not on the cable')
    print(f'  {len(pkts)} packets of {ota.SIZE} bytes to {dev}: start {pkts[0][:6].hex(" ")}, '
          f'first data {pkts[1][:8].hex(" ")} ..., end {pkts[-1][:10].hex(" ")}')
    if not a.flash:
        print('\nDry run passed. Nothing was sent to the board. Add --flash to flash.'); return
    print(f'\nAbout to flash {kind} over {dev}. Keep the cable in until it says done (about 20 s).')
    if input('Type FLASH to continue: ').strip() != 'FLASH': fail('not confirmed')
    t = time.time()
    def progress(k, n):
        if k % 100 == 0 or k == n - 2: print(f'\r  {k + 1}/{n} packets, {time.time() - t:.1f} s', end='', flush=True)
    good, msg = ota.send(dev, pkts, progress)
    print(f'\n  {msg} ({time.time() - t:.1f} s)')
    if not good: fail(msg)
    print('Waiting for the board to come back...')
    if not wait_back(): fail('board did not come back within 40 s: unplug and replug the cable, then run via_backup.py fwinfo')
    crc = fwinfo()
    if crc != img_crc: fail(f'board reports CRC {crc:#010x}, expected {img_crc:#010x}')
    ok(f'board runs the new image (CRC {crc:#010x})')
    v = via_backup.Via(); v.check(); ok('VIA protocol 11')
    if kind.startswith('patched'):
        r = v.x(0x07, 0x7F, 0xFD)
        if r[4:8] != b'RGB\x03': fail(f'patch did not identify itself: {r[:11].hex()}')
        ok(f'patch answers: RGB v3, direct mask {r[8]}, {r[9]} LEDs, {r[10]} keys, gamma x10 = {r[11]}')
    print(f'\nDone. Now compare and restore the keymap:\n  python3 -I scripts/via_backup.py restore {a.backup}'
          f'\n  python3 -I scripts/via_backup.py restore {a.backup} --apply')

if __name__ == '__main__':
    main()
