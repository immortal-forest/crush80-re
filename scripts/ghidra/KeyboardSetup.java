// Pre-script for the keyboard (Telink B91, Andes D25F). Raw flash image loaded at 0x20000000.
// Reads the startup copy table (auipc/addi triples at 0x8e..0x15e of V0106-style images),
// maps the copied ILM/DLM segments and the two zeroed BSS ranges, sets gp, names entry points.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.mem.*;
import java.math.BigInteger;
public class KeyboardSetup extends GhidraScript {
  static final long F = 0x20000000L;
  int w(long off) throws Exception { return getInt(toAddr(F + off)); }  // little-endian per language
  long sx12(int v) { long x = (v >>> 20) & 0xfff; return x >= 0x800 ? x - 4096 : x; }
  long au(long o) throws Exception {   // auipc rd,hi ; addi rd,rd,lo  at flash offset o
    int w1 = w(o), w2 = w(o + 4);
    return (F + o + (w1 & 0xfffff000L) + sx12(w2)) & 0xffffffffL;
  }
  long li(long o) throws Exception { return sx12(w(o)); }
  void seg(String n, long src, long dst, long end) throws Exception {
    Memory m = currentProgram.getMemory(); int len = (int)(end - dst);
    MemoryBlock b = m.createInitializedBlock(n, toAddr(dst), len, (byte)0, monitor, false);
    b.setRead(true); b.setWrite(true); b.setExecute(true);
    if (src != 0) m.setBytes(toAddr(dst), getBytes(toAddr(src), len));
    println(String.format("SEG %s %08x-%08x from %08x", n, dst, end, src));
  }
  public void run() throws Exception {
    long[][] c = { {au(0x8e), au(0x96), au(0x9e)}, {au(0xb8), li(0xc0), au(0xc4)},
                   {au(0xde), au(0xe6), au(0xee)}, {au(0x108), au(0x110), au(0x118)} };
    for (int i = 0; i < c.length; i++) seg("copy" + i, c[i][0], c[i][1], c[i][2]);
    if (c[3][2] < au(0x136)) seg("gap", 0, c[3][2], au(0x136));   // unmapped hole between .data and .bss
    seg("bss", 0, au(0x136), au(0x13e));
    seg("bss2", 0, au(0x156), au(0x15e));
    // rest of the 128 KB DLM (unused by stock code; holds the stack from 0xA0000 down and the patch host buffer)
    long bssEnd = au(0x13e);
    if (bssEnd < 0xA0000L) seg("dlm_free", 0, bssEnd, 0xA0000L);
    var gp = currentProgram.getRegister("gp");
    for (var r : currentProgram.getMemory().getAddressRanges())
      currentProgram.getProgramContext().setValue(gp, r.getMinAddress(), r.getMaxAddress(), BigInteger.valueOf(0x80800));
    long[] at = { F, au(0x174) }; String[] nm = { "reset", "main" };
    for (int i = 0; i < at.length; i++) { disassemble(toAddr(at[i])); createFunction(toAddr(at[i]), nm[i]); println("ENTRY " + nm[i] + " " + Long.toHexString(at[i])); }
    // mtvec (vectored mode) points at a table of 64 handler pointers, entry 0 = exceptions.
    long vt = au(0x60); createLabel(toAddr(vt), "vector_table", true);
    for (int i = 0; i < 64; i++) {
      var a = toAddr(vt + 4 * i);
      long h = getInt(a) & 0xffffffffL; var ha = toAddr(h);
      if (currentProgram.getMemory().getBlock(ha) == null) continue;
      createData(a, new ghidra.program.model.data.PointerDataType());
      disassemble(ha); if (getFunctionAt(ha) == null) createFunction(ha, i == 0 ? "trap_exception" : "irq_" + i);
    }
    println("VECTORS at " + Long.toHexString(vt));
  }
}
