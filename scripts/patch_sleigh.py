"""Patch Ghidra 12.2's RISC-V/AndeStar Sleigh so it decodes the Crush80 keyboard (Telink B91, Andes D25F).
Idempotent. Recompile afterwards: tools/ghidra_12.2_PUBLIC/support/sleigh <lang>/andestar_v5.slaspec
1. P-extension major opcode is 0x7F (OP-P), Ghidra has 0x3F.
2. subf5 (sub-function of the funct7=0x56 group) is bits 20-24, Ghidra has 15-19.
3. Andes bbs (branch if bit set) tests '== 1', which is only true for bit 0. Must be '!= 0'.
4. Semantics for the 8 P-ops this firmware uses (stock Ghidra marks them unimpl)."""
import re, sys, os
L = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), '..',
    'tools/ghidra_12.2_PUBLIC/Ghidra/Processors/RISCV/data/languages')

def edit(name, fn):
    p = os.path.join(L, name); s = open(p).read(); t = fn(s)
    if t != s: open(p, 'w').write(t); print('patched', name)
    else: print('already ok', name)

edit('riscv.reg.sinc', lambda s: s.replace('  subf5=(15,19)\n', '  subf5=(20,24)\n'))
edit('andestar_v5.instr.sinc', lambda s: s.replace('tst:1 = (rs1 & (1 << cimm)) == 1;', 'tst:1 = (rs1 & (1 << cimm)) != 0;'))

SEM = {
 'maddr32':   '{ rd = rd + rs1 * rs2; }',
 'msubr32':   '{ rd = rd - rs1 * rs2; }',
 'minw':      '{ local a:4 = rs1; local b:4 = rs2; rd = a; if (a s<= b) goto <done>; rd = b; <done> }',
 'maxw':      '{ local a:4 = rs1; local b:4 = rs2; rd = a; if (a s>= b) goto <done>; rd = b; <done> }',
 'mulsr64':   '{ local dst:$(XLEN) = &rd; local p:8 = sext(rs1) * sext(rs2); *[register]:8 dst = p; }',
 'zunpkd831': '{ local a:4 = rs1; local hi:2 = zext(a[24,8]); local lo:2 = zext(a[8,8]); rd = (zext(hi) << 16) | zext(lo); }',
 'sunpkd832': '{ local a:4 = rs1; local b3:1 = a[24,8]; local b2:1 = a[16,8]; local hi:2 = sext(b3); local lo:2 = sext(b2); rd = (zext(hi) << 16) | zext(lo); }',
 'swap8':     '{ local a:4 = rs1; rd = ((a & 0x00ff00ff) << 8) | ((a >> 8) & 0x00ff00ff); }',
}
def p_ext(s):
    s = s.replace('op0006=0x3f', 'op0006=0x7f')
    for m, body in SEM.items():
        s, n = re.subn(r'^(:' + m + r' [^\n]*?)\s+unimpl\s*$', lambda mo: mo.group(1) + '\n' + body, s, flags=re.M)
        if n == 0 and ('\n:' + m + ' ') in s and body not in s: sys.exit(f'{m}: pattern not found')
    return s
edit('riscv.rv32p.sinc', p_ext)
