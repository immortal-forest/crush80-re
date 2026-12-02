"""Build the V0106 direct-mode RGB patch, v3: host control of all 109 LEDs the stock firmware drives.
Usage: python3 -I scripts/build_patch.py [in.bin] [out.bin]

Host protocol: normal 32-byte VIA reports, command 0x07, channel 0x7F. Nothing is ever written to flash.
  07 7F FD          query -> reply bytes 4..11 = 'R' 'G' 'B' <version 3> <mask> <109> <92> <gamma x 10 = 22>
  07 7F FE <mask>   direct mode per group: bit 0 = keys (LEDs 0-91), bit 1 = side bar + logo (LEDs 92-108),
                    0 = all stock. RAM only; a magic word, so power-on RAM junk reads as off. mask > 3 is ignored.
  07 7F <first> <n> R G B ...   set n (1..9) LED colours from LED <first>, first + n <= 109
  07 7F FC <first> <n> R G B ...   set palette entries first .. first+n-1 (n 1..9, first + n <= 16). RAM only
  07 7F FB <first> <28 bytes>      up to 56 LEDs from LED <first> (< 109), each a 4-bit palette index (low nibble
                    first), stopping at LED 108: each LED gets the palette colour as it is when the packet arrives,
                    so a later palette change doesn't recolour it. The query's reply byte 12 = 1 says these exist
                    (v3.2 echoes the host's own byte 12, 0, and ignores FB/FC: first 251/252 fails its range check).
A group in direct mode is overwritten with the host colours (gamma 2.2 table, then times the stock brightness table) in the regular
frame only (the encoder call at 0x2000C9EC); blanking for lights-off, power-off and sleep and the indicator
blinks stay stock; the stock effect keeps running underneath and owns the other group, lights-off, sleep and
indicator states. The stock effect, brightness etc. are untouched.

Patch sites (V0106 only, checked byte for byte):
  0x2000DBAC  VIA cmd 0x07 entry (addigp a5,0x74) -> j stubA   (before the protocol-9 selector check)
  0x2001518C  LED encoder entry                  -> j stubB
  0x20000044 / 0x200001CE  both startup paths: stack top 0xA0000 -> 0x9FD30 (reserves 720 bytes)
No new code runs before main: the only startup change is those two immediates. With direct mode off, or for any
caller but the regular frame, the hook is read-only: no stack, no stores, 2 scratch registers the encoder clobbers.
The encoder hook saves the stock frame, overwrites the chosen groups, and points the encoder's return at stub C,
which puts the stock frame back: stock effects never see host colours, and turning a group off returns it to
the stock effect at once.
Reserved RAM: 0x9FD30 palette (16 x RGB, junk until the host sets it), 0x9FD60 host colours (109 x RGB), 0x9FEA8 stock frame shadow, 0x9FFF0 mode word = MAGIC_BASE | mask,
0x9FFF4 saved return address. Not cleared at boot: after a warm reset old colours may come back until the host
sends a frame or turns direct mode off."""
import struct, sys, zlib, os

R = {n: i for i, n in enumerate('zero ra sp gp tp t0 t1 t2 s0 s1 a0 a1 a2 a3 a4 a5 a6 a7 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 t3 t4 t5 t6'.split())}
def rtype(f7, rs2, rs1, f3, rd, op): return f7 << 25 | R[rs2] << 20 | R[rs1] << 15 | f3 << 12 | R[rd] << 7 | op
def itype(imm, rs1, f3, rd, op):
    assert -2048 <= imm < 2048, imm
    return (imm & 0xfff) << 20 | R[rs1] << 15 | f3 << 12 | R[rd] << 7 | op
def stype(imm, rs2, rs1, f3):
    assert -2048 <= imm < 2048; i = imm & 0xfff
    return (i >> 5) << 25 | R[rs2] << 20 | R[rs1] << 15 | f3 << 12 | (i & 31) << 7 | 0x23
def btype(off, rs1, rs2, f3):
    assert -4096 <= off < 4096 and off % 2 == 0, off; i = off & 0x1fff
    return ((i >> 12) & 1) << 31 | ((i >> 5) & 0x3f) << 25 | R[rs2] << 20 | R[rs1] << 15 | f3 << 12 | ((i >> 1) & 0xf) << 8 | ((i >> 11) & 1) << 7 | 0x63
def jal(off, rd='zero'):
    assert -(1 << 20) <= off < (1 << 20) and off % 2 == 0, off; i = off & 0x1fffff
    return ((i >> 20) & 1) << 31 | ((i >> 1) & 0x3ff) << 21 | ((i >> 11) & 1) << 20 | ((i >> 12) & 0xff) << 12 | R[rd] << 7 | 0x6f
def split(v):
    lo = v & 0xfff; lo = lo - 4096 if lo & 0x800 else lo
    return ((v - lo) >> 12) & 0xfffff, lo
def lui(rd, hi): return (hi & 0xfffff) << 12 | R[rd] << 7 | 0x37

class Asm:
    """Two-pass: each instruction is a lambda of (pc, labels) so branches resolve after layout."""
    def __init__(s, base): s.base, s.items, s.labels = base, [], {}
    def L(s, name): s.labels[name] = s.base + 4 * len(s.items)
    def __getattr__(s, op):
        def g(*a): s.items.append(lambda pc, lab, op=op, a=a: s.enc(op, a, pc, lab))
        return g
    def enc(s, op, a, pc, lab):
        t = lambda x: lab[x] if isinstance(x, str) else x
        B = {'beq': 0, 'bne': 1, 'blt': 4, 'bge': 5, 'bltu': 6, 'bgeu': 7}
        if op in B: return btype(t(a[2]) - pc, a[0], a[1], B[op])
        if op == 'beqz': return btype(t(a[1]) - pc, a[0], 'zero', 0)
        if op == 'bnez': return btype(t(a[1]) - pc, a[0], 'zero', 1)
        if op == 'j': return jal(t(a[0]) - pc)
        if op == 'jr': return itype(0, a[0], 0, 'zero', 0x67)
        I = {'lbu': (4, 3), 'lw': (2, 3), 'addi': (0, 0x13), 'andi': (7, 0x13), 'sltiu': (3, 0x13), 'slli': (1, 0x13), 'srli': (5, 0x13)}
        if op in I: return itype(a[2], a[1], I[op][0], a[0], I[op][1])
        if op == 'li': return itype(a[1], 'zero', 0, a[0], 0x13)
        if op == 'sb': return stype(a[2], a[0], a[1], 0)
        if op == 'sw': return stype(a[2], a[0], a[1], 2)
        Rr = {'add': (0, 0), 'sub': (0x20, 0), 'mul': (1, 0)}
        if op in Rr: return rtype(Rr[op][0], a[2], a[1], Rr[op][1], a[0], 0x33)
        if op == 'lui': return lui(a[0], a[1])
        raise KeyError(op)
    def li32(s, rd, v):
        if isinstance(v, str):      # a label: resolved after layout
            s.items.append(lambda pc, lab, rd=rd, v=v: lui(rd, split(lab[v])[0]))
            s.items.append(lambda pc, lab, rd=rd, v=v: itype(split(lab[v])[1], rd, 0, rd, 0x13)); return
        hi, lo = split(v); s.lui(rd, hi); s.addi(rd, rd, lo)
    def build(s): return b''.join(struct.pack('<I', f(s.base + 4 * i, s.labels)) for i, f in enumerate(s.items))

FLASH = 0x20000000
NLED, KEYS = 109, 92                          # LEDs the stock firmware drives; 0-91 keys, 92-108 side bar + logo
RES = 0x2D0                                   # bytes reserved at the old stack top
PAL = 0xA0000 - RES                           # 0x9FD30: palette, 16 x RGB (v3.3)
HB = PAL + 0x30                               # 0x9FD60: host colours, 109 x RGB
NPAL, PACKED = 16, 56                         # palette entries; LEDs in one packed report (28 bytes of nibbles)
SHADOW = HB + 0x148                           # 0x9FEA8: stock frame, saved while the encoder runs
FLAG, RA_SAVE = HB + 0x290, HB + 0x294        # 0x9FFF0 mode word, 0x9FFF4 encoder return address
GAMMA_X10 = 22                                # host colours go through a gamma 2.2 table before brightness
GAMMA_LUT = bytes(round(255 * (v / 255) ** (GAMMA_X10 / 10)) for v in range(256))
MAGIC_BASE = 0x52474200                       # mode word = MAGIC_BASE | mask (1..3)
FRAME, BRI_GP = 0x81C74, 0x76                 # gp = 0x80800
BRI_TAB, MAIN = 0x2001C198, 0x36D4
VIA_SITE, VIA_NEXT, VIA_EXIT = 0x2000DBAC, 0x2000DBB0, 0x2000D930
ENC_SITE, ENC_RESUME = 0x2001518C, 0x20015190
FRAME_CALL, FRAME_RET = 0x2000C9EC, 0x2000C9F0       # the regular frame's call to the encoder (in FUN_2000c978)
SP1, SP2 = 0x20000044, 0x200001CE
EXPECT = {VIA_SITE: '8b174007', ENC_SITE: '411122c6', SP1: '938202fc', SP2: '938262fc', FRAME_CALL: 'ef80007a'}

def stubs(base):
    a = Asm(base)
    # ---- stub A: VIA command 0x07. s1 = packet (also the reply buffer). Non-0x7F path touches only a4,
    # which the stock code reloads at 0x2000DBB0. The 0x7F path ends at the stock reply/exit 0x2000D930.
    a.L('stubA')
    a.lbu('a4', 's1', 1); a.addi('a4', 'a4', -0x7F); a.beqz('a4', 'A7F')
    a.addi('a5', 'gp', 0x74)                                          # displaced: addigp a5,0x74
    a.j(VIA_NEXT)
    a.L('A7F')
    a.lbu('a2', 's1', 2); a.lbu('a3', 's1', 3)
    a.li('t0', 0xFE); a.beq('a2', 't0', 'Amode')
    a.li('t0', 0xFD); a.beq('a2', 't0', 'Aquery')
    a.li('t0', 0xFC); a.beq('a2', 't0', 'Apal')
    a.li('t0', 0xFB); a.beq('a2', 't0', 'Apk')
    a.addi('t0', 'a3', -1); a.sltiu('t0', 't0', 9); a.beqz('t0', 'Aexit')    # 1 <= n <= 9
    a.add('t1', 'a2', 'a3'); a.sltiu('t1', 't1', NLED + 1); a.beqz('t1', 'Aexit')  # first + n <= 109
    a.li32('a6', HB); a.slli('t2', 'a2', 1); a.add('t2', 't2', 'a2'); a.add('a6', 'a6', 't2')
    a.slli('t2', 'a3', 1); a.add('t2', 't2', 'a3'); a.addi('a4', 's1', 4)
    a.L('Aloop'); a.lbu('t0', 'a4', 0); a.sb('t0', 'a6', 0); a.addi('a4', 'a4', 1); a.addi('a6', 'a6', 1)
    a.addi('t2', 't2', -1); a.bnez('t2', 'Aloop'); a.j('Aexit')
    a.L('Amode'); a.sltiu('t0', 'a3', 4); a.beqz('t0', 'Aexit')            # mask 0..3 only
    a.li32('a6', FLAG); a.beqz('a3', 'Aoff')
    a.li32('t1', MAGIC_BASE); a.add('t1', 't1', 'a3'); a.sw('t1', 'a6', 0); a.j('Aexit')
    a.L('Aoff'); a.sw('zero', 'a6', 0); a.j('Aexit')
    a.L('Aquery')
    for k, v in enumerate(b'RGB\x03'): a.li('t0', v); a.sb('t0', 's1', 4 + k)
    a.li('t0', GAMMA_X10); a.sb('t0', 's1', 11)                                 # byte 11: gamma x 10
    a.li32('a6', FLAG); a.lw('t1', 'a6', 0); a.li32('t2', MAGIC_BASE); a.sub('t0', 't1', 't2')
    a.sltiu('t2', 't0', 4); a.bnez('t2', 'Aq1'); a.li('t0', 0)                   # junk word reads as mask 0
    a.L('Aq1'); a.sb('t0', 's1', 8); a.li('t0', NLED); a.sb('t0', 's1', 9); a.li('t0', KEYS); a.sb('t0', 's1', 10)
    a.li('t0', 1); a.sb('t0', 's1', 12)                                         # byte 12: palette + packed
    a.j('Aexit')
    # FC <first> <n> RGB..: palette entries, then the colour copy loop above (a4 src, a6 dst, t2 bytes)
    a.L('Apal'); a.lbu('t1', 's1', 4)                                           # t1 = n
    a.addi('t0', 't1', -1); a.sltiu('t0', 't0', 9); a.beqz('t0', 'Aexit')    # 1 <= n <= 9
    a.add('t2', 'a3', 't1'); a.sltiu('t2', 't2', NPAL + 1); a.beqz('t2', 'Aexit')   # first + n <= 16
    a.li32('a6', PAL); a.slli('t2', 'a3', 1); a.add('t2', 't2', 'a3'); a.add('a6', 'a6', 't2')
    a.slli('t2', 't1', 1); a.add('t2', 't2', 't1'); a.addi('a4', 's1', 5); a.j('Aloop')
    # FB <first> <28 B>: t1 = LEDs to set = min(109 - first, 56), a6 = HB + 3 first, a4 = index bytes
    a.L('Apk'); a.sltiu('t0', 'a3', NLED); a.beqz('t0', 'Aexit')             # first < 109
    a.li('t1', NLED); a.sub('t1', 't1', 'a3')
    a.sltiu('t0', 't1', PACKED + 1); a.bnez('t0', 'Apk1'); a.li('t1', PACKED)
    a.L('Apk1')
    a.li32('a6', HB); a.slli('t2', 'a3', 1); a.add('t2', 't2', 'a3'); a.add('a6', 'a6', 't2')
    a.addi('a4', 's1', 4)
    def put_entry():                                                            # HB[a6..a6+2] = PAL[t2]; a6 += 3
        a.li32('a2', PAL); a.slli('a3', 't2', 1); a.add('a3', 'a3', 't2'); a.add('a2', 'a2', 'a3')
        for k in range(3): a.lbu('a3', 'a2', k); a.sb('a3', 'a6', k)
        a.addi('a6', 'a6', 3); a.addi('t1', 't1', -1)
    a.L('Apkl'); a.lbu('t0', 'a4', 0)
    a.andi('t2', 't0', 15); put_entry(); a.beqz('t1', 'Aexit')                 # low nibble: even LED
    a.srli('t2', 't0', 4); put_entry(); a.beqz('t1', 'Aexit')                  # high nibble: odd LED
    a.addi('a4', 'a4', 1); a.j('Apkl')
    a.L('Aexit'); a.j(VIA_EXIT)
    # ---- stub B: encoder entry. Saves every register it touches, then runs the 2 displaced instructions.
    a.L('stubB')
    # Off path (every frame from boot while direct mode is off): read-only, no stack, no stores. It uses only
    # t1/t3, which the encoder itself sets unconditionally (0x200151AE/B2) before reading them, so no caller can
    # expect them preserved. Then the 2 displaced instructions and straight back, as stock.
    # Host colours only for the regular frame (called from FRAME_CALL, returns to FRAME_RET). Every other caller
    # (boot/lights-off/power-off/sleep blanking, indicator blinks) runs stock; one of them, sleep, runs from the
    # timer interrupt and can land in the middle of a regular frame, so it must not touch RA_SAVE or SHADOW.
    a.li32('t3', FRAME_RET); a.bne('ra', 't3', 'Boff')
    a.li32('t1', FLAG); a.lw('t1', 't1', 0); a.li32('t3', MAGIC_BASE); a.sub('t1', 't1', 't3')
    a.addi('t1', 't1', -1); a.sltiu('t1', 't1', 3); a.bnez('t1', 'Bon')    # 1 <= mask <= 3
    a.L('Boff')
    a.addi('sp', 'sp', -16); a.sw('s0', 'sp', 12); a.j(ENC_RESUME)
    a.L('Bon')
    regs = ['t0', 't1', 't2', 'a0', 'a1', 'a2', 'a3']
    a.addi('sp', 'sp', -32)
    for i, r in enumerate(regs): a.sw(r, 'sp', 4 * i)
    a.lbu('t1', 'gp', 0x31B); a.andi('t1', 't1', 2); a.bnez('t1', 'Bdone')   # lights off / blanking
    a.lbu('t1', 'gp', 0x31C); a.andi('t1', 't1', 2); a.bnez('t1', 'Bdone')   # stock indicator display
    a.lbu('t1', 'gp', 0x8F); a.bnez('t1', 'Bdone')
    a.lbu('t1', 'gp', 0x9C); a.bnez('t1', 'Bdone')
    # mask last: t1 must survive until the group choice below
    a.li32('a1', FLAG); a.lw('t1', 'a1', 0); a.li32('t2', MAGIC_BASE); a.sub('t1', 't1', 't2')   # t1 = mask
    a.addi('t2', 't1', -1); a.sltiu('t2', 't2', 3); a.beqz('t2', 'Bdone')                 # 1 <= mask <= 3
    a.lbu('a0', 'gp', BRI_GP); a.li32('a1', BRI_TAB); a.add('a1', 'a1', 'a0'); a.lbu('a0', 'a1', 0)
    a.li32('a1', FRAME); a.li32('a2', SHADOW); a.li('a3', NLED * 3)      # save the stock frame
    a.L('Bsv'); a.lbu('t0', 'a1', 0); a.sb('t0', 'a2', 0); a.addi('a1', 'a1', 1); a.addi('a2', 'a2', 1)
    a.addi('a3', 'a3', -1); a.bnez('a3', 'Bsv')
    a.li32('a1', RA_SAVE); a.sw('ra', 'a1', 0); a.li32('ra', 'stubC')     # encoder's ret lands in stub C
    a.li32('a2', FRAME); a.li32('a1', HB)
    a.andi('t2', 't1', 1); a.beqz('t2', 'Bnokeys')                     # keys: LEDs 0-91
    a.li('a3', KEYS * 3); a.li32('t2', 'LUT')
    a.L('Bk'); a.lbu('t0', 'a1', 0); a.add('t0', 't0', 't2'); a.lbu('t0', 't0', 0); a.mul('t0', 't0', 'a0'); a.srli('t0', 't0', 8); a.sb('t0', 'a2', 0)
    a.addi('a1', 'a1', 1); a.addi('a2', 'a2', 1); a.addi('a3', 'a3', -1); a.bnez('a3', 'Bk'); a.j('Bside')
    a.L('Bnokeys'); a.addi('a1', 'a1', KEYS * 3); a.addi('a2', 'a2', KEYS * 3)
    a.L('Bside'); a.andi('t2', 't1', 2); a.beqz('t2', 'Bdone')           # side bar + logo: LEDs 92-108
    a.li('a3', (NLED - KEYS) * 3); a.li32('t2', 'LUT')
    a.L('Bs'); a.lbu('t0', 'a1', 0); a.add('t0', 't0', 't2'); a.lbu('t0', 't0', 0); a.mul('t0', 't0', 'a0'); a.srli('t0', 't0', 8); a.sb('t0', 'a2', 0)
    a.addi('a1', 'a1', 1); a.addi('a2', 'a2', 1); a.addi('a3', 'a3', -1); a.bnez('a3', 'Bs')
    a.L('Bdone')
    for i, r in enumerate(regs): a.lw(r, 'sp', 4 * i)
    a.addi('sp', 'sp', 32)
    a.addi('sp', 'sp', -16); a.sw('s0', 'sp', 12)                 # displaced: c.addi sp,-16 ; c.swsp s0,12
    a.j(ENC_RESUME)
    # ---- stub C: the encoder (a leaf, ends in ret at 0x20015280) returns here; put the stock frame back so
    # the stock renderer never sees host colours, then return to the real caller.
    a.L('stubC')
    cregs = ['t0', 'a0', 'a1', 'a2', 'a3']
    a.addi('sp', 'sp', -32)
    for i, r in enumerate(cregs): a.sw(r, 'sp', 4 * i)
    a.li32('a1', SHADOW); a.li32('a2', FRAME); a.li('a3', NLED * 3)
    a.L('Crs'); a.lbu('t0', 'a1', 0); a.sb('t0', 'a2', 0); a.addi('a1', 'a1', 1); a.addi('a2', 'a2', 1)
    a.addi('a3', 'a3', -1); a.bnez('a3', 'Crs')
    a.li32('a1', RA_SAVE); a.lw('ra', 'a1', 0)
    for i, r in enumerate(cregs): a.lw(r, 'sp', 4 * i)
    a.addi('sp', 'sp', 32)
    a.jr('ra')
    a.L('LUT')                                                        # GAMMA_LUT follows the code
    return a

def build(src):
    b = bytearray(src)
    assert len(b) == struct.unpack_from('<I', b, 0x18)[0], 'size field mismatch'
    assert (~zlib.crc32(b[:-4])) & 0xffffffff == struct.unpack_from('<I', b, len(b) - 4)[0], 'input CRC bad'
    assert b[6:8] == b'\x5d\x02' and b[0x20:0x24] == b'KNLT', 'not a Telink OTA image'
    for ad, hx in EXPECT.items(): assert b[ad - FLASH:ad - FLASH + len(hx) // 2].hex() == hx, f'not V0106 at {ad:#x}'
    base = FLASH + len(b) - 4                                         # code replaces the old CRC slot
    a = stubs(base); code = a.build() + GAMMA_LUT
    body = b[:-4] + code
    while len(body) % 16: body += b'\xff'                             # OTA needs a 16-byte aligned body
    def put(ad, data): body[ad - FLASH:ad - FLASH + len(data)] = data
    w = lambda *x: b''.join(struct.pack('<I', i) for i in x)
    put(VIA_SITE, w(jal(a.labels['stubA'] - VIA_SITE)))
    put(ENC_SITE, w(jal(a.labels['stubB'] - ENC_SITE)))
    put(SP1, w(itype(-0x40 - RES, 't0', 0, 't0', 0x13)))
    put(SP2, w(itype(-0x3a - RES, 't0', 0, 't0', 0x13)))
    struct.pack_into('<I', body, 0x18, len(body) + 4)
    assert len(body) + 4 <= 0x40000, 'over the 256 KB OTA bank'
    out = bytes(body) + struct.pack('<I', (~zlib.crc32(body)) & 0xffffffff)
    return out, a.labels

if __name__ == '__main__':
    R0 = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..')
    i = sys.argv[1] if len(sys.argv) > 1 else os.path.join(R0, 'images/keyboard_V0106.bin')
    o = sys.argv[2] if len(sys.argv) > 2 else os.path.join(R0, 'build/keyboard_V0106_direct.bin')
    os.makedirs(os.path.dirname(o), exist_ok=True)
    out, lab = build(open(i, 'rb').read())
    open(o, 'wb').write(out)
    print(f'{os.path.normpath(o)}: {len(out)} bytes, stubA={lab["stubA"]:#x} '
          f'stubB={lab["stubB"]:#x} crc={struct.unpack("<I", out[-4:])[0]:#010x}')
