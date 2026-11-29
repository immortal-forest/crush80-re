"""Extract the Telink OTA image from a Crush80 USB_OTA updater .exe.
code_2M resource = 48 x 0x56, image size (BE32) at +48, image at +256.
Checks: last 4 bytes == ~CRC32(rest) LE."""
import sys, zlib, struct, hashlib
exe, out = sys.argv[1], sys.argv[2]
d = open(exe, 'rb').read()
hits = [i for i in range(len(d)) if d.startswith(b'\x56' * 48, i) and (i == 0 or d[i-1] != 0x56)]
for h in hits:
    size = struct.unpack('>I', d[h+48:h+52])[0]
    img = d[h+256:h+256+size]
    if len(img) != size or size < 1024: continue
    crc = (~zlib.crc32(img[:-4])) & 0xffffffff
    ok = crc == struct.unpack('<I', img[-4:])[0]
    print(f'resource at {h:#x} size {size} crc_trailer {struct.unpack("<I", img[-4:])[0]:#010x} ok={ok} magic@8={img[8:12]} sha256={hashlib.sha256(img).hexdigest()[:8]}')
    if ok: open(out, 'wb').write(img)
