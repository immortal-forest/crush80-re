"""Telink USB OTA transfer for the Crush80 (receiver in V0106 at 0x2000EA48), written from the protocol of the
vendor updater (USB_OTA.exe, method ota_write). Use it through scripts/flash.py, which does the safety checks.

Every packet is one 64-byte write on the 0xFFEF interface: report ID 05, 02, payload length, 00, payload,
unused bytes 0xFF. The board answers each packet before the next one is sent.
  start  payload 01 FF                         the receiver erases the inactive bank
  data   payload = up to 3 chunks of 20 bytes  chunk = index LE16 + 16 image bytes (0xFF past the end)
                                               + CRC-16/MODBUS of those 18 bytes, LE16
  end    payload 02 FF + last LE16 + (0x10000 - last) LE16
         reply 05 02 03 00 06 FF <result>, 0 = success; the board may reboot before it replies.
Like the vendor updater, a last data packet with fewer than 3 chunks also carries the chunk after the last one
in its next slot, outside the payload length; the receiver ignores it."""
import os, select, struct

CHUNK, PER_PACKET, SIZE = 16, 3, 64

def crc16_modbus(data):
    crc = 0xFFFF
    for b in data:
        crc ^= b
        for _ in range(8): crc = (crc >> 1) ^ 0xA001 if crc & 1 else crc >> 1
    return crc

def chunk(buf, i):
    c = struct.pack('<H', i & 0xFFFF) + buf[CHUNK * i:CHUNK * i + CHUNK].ljust(CHUNK, b'\xff')
    return c + struct.pack('<H', crc16_modbus(c))

def report(payload, length=None, extra=b''):
    r = bytearray(b'\xff' * SIZE)
    body = payload + extra
    r[0:4] = bytes([0x05, 0x02, len(payload) if length is None else length, 0x00]); r[4:4 + len(body)] = body
    return bytes(r)

def packets(image):
    """The whole transfer for one image: start, data packets, end."""
    n = (len(image) + CHUNK - 1) // CHUNK                  # chunks; the last one is padded with 0xFF
    out = [report(b'\x01\xff')]
    for first in range(0, n, PER_PACKET):
        idx = range(first, min(first + PER_PACKET, n))
        body = b''.join(chunk(image, i) for i in idx)
        extra = chunk(image, n) if len(idx) < PER_PACKET else b''
        out.append(report(body, extra=extra))
    last = n - 1
    out.append(report(b'\x02\xff' + struct.pack('<HH', last, (0x10000 - last) & 0xFFFF)))
    return out

def send(path, pkts, progress=None):
    """Send a transfer; returns (ok, message). Waits for the board's answer to every packet."""
    fd = os.open(path, os.O_RDWR)
    try:
        while select.select([fd], [], [], 0)[0]: os.read(fd, 512)          # drop stale input
        for k, p in enumerate(pkts):
            os.write(fd, p)
            end = k == len(pkts) - 1
            if not select.select([fd], [], [], 5.0 if k == 0 else 10.0)[0]:
                if end: return True, 'no reply to END (the board rebooted into the new image)'
                return False, f'no answer to packet {k} of {len(pkts)}: the old firmware should still be running'
            r = os.read(fd, 512)
            if progress and not end: progress(k, len(pkts))
        if len(r) >= 7 and r[0] == 0x05 and r[1] == 0x02 and r[4] == 0x06:
            return (r[6] == 0, 'OTA success' if r[6] == 0 else f'OTA failed, result {r[6]}')
        return True, f'END answered {r[:8].hex()} (the board is likely rebooting)'
    finally:
        os.close(fd)
