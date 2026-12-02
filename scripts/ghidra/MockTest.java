// Post-script: run the same scenarios on the loaded image in Ghidra's p-code emulator and dump state.
// Arg: output file. Calls into mask ROM (0x4000xxxx, not in the image) return 0. MMIO reads return 0.
import ghidra.app.script.GhidraScript;
import ghidra.app.emulator.EmulatorHelper;
import ghidra.pcode.memstate.MemoryFaultHandler;
import ghidra.program.model.address.Address;
import java.io.*;
import java.math.BigInteger;
import java.util.*;
public class MockTest extends GhidraScript {
  static final long SENT = 0x0ffffff0L, GP = 0x80800, PKT = 0x80B98, RES = 0x9FD60, PALA = 0x9FD30, FLAG = 0x9FFF0, MAIN = 0x36D4;
  EmulatorHelper emu; PrintWriter out; String scen; int rom, fences; Set<Long> mmio = new TreeSet<>();
  BigInteger B(long v) { return BigInteger.valueOf(v); }
  void w(long a, int... v) { byte[] b = new byte[v.length]; for (int i = 0; i < v.length; i++) b[i] = (byte) v[i]; emu.writeMemory(toAddr(a), b); }
  void wb(long a, byte[] b) { emu.writeMemory(toAddr(a), b); }
  String hex(long a, int n) { StringBuilder s = new StringBuilder(); for (byte x : emu.readMemory(toAddr(a), n)) s.append(String.format("%02x", x)); return s.toString(); }
  void magic(int mask) { if (mask > 0) w(FLAG, mask, 0x42, 0x47, 0x52); else w(FLAG, 0, 0, 0, 0); }   // MAGIC_BASE | mask

  void fresh(String name) {
    if (emu != null) emu.dispose();
    emu = new EmulatorHelper(currentProgram); scen = name; rom = 0; fences = 0;
    emu.setMemoryFaultHandler(new MemoryFaultHandler() {
      public boolean uninitializedRead(Address a, int size, byte[] buf, int off) { long v = a.getOffset(); if (v >= 0x80000000L) mmio.add(v); Arrays.fill(buf, off, off + size, (byte) 0); return true; }
      public boolean unknownAddress(Address a, boolean write) { return true; }
    });
    emu.writeRegister("gp", B(GP)); emu.writeRegister("sp", B(0x9FC00));   // below the reserved area (0x9FD60)
    // baseline lighting state: static effect, full brightness, colour 10/20/30, sat 0, ready counters
    w(0x80875, 6); w(0x80876, 9); w(0x80877, 2); w(0x8087A, 10, 20, 30); w(0x80892, 0); w(0x80879, 0);
    w(0x80893, 0); w(0x80B95, 8); w(0x80B1B, 0); w(0x80B1C, 0); w(0x8088F, 0); w(0x8089C, 0);
    w(0x80953, 2);                       // connection mode at gp+0x153 (2 = USB)
    w(0x80AE9, 1);                       // USB configured (renderer blanks everything while 0)
    magic(0);
  }
  String run(long pc, long stop, long ra) throws Exception {
    emu.writeRegister(emu.getPCRegister(), B(pc)); emu.writeRegister("ra", B(ra));
    long n = 0;
    while (n < 3_000_000) {
      long p = emu.getExecutionAddress().getOffset();
      if (p == stop || p == SENT) return "stop@" + Long.toHexString(p) + " steps=" + n + " rom=" + rom + " fences=" + fences;
      if (p >= 0x40000000L && p < 0x50000000L) { rom++; emu.writeRegister("a0", B(0)); emu.writeRegister(emu.getPCRegister(), emu.readRegister("ra")); n++; continue; }
      byte[] ib = emu.readMemory(toAddr(p), 4);
      if ((ib[0] & 0x7f) == 0x0f) { fences++; emu.writeRegister(emu.getPCRegister(), B(p + 4)); n++; continue; }  // fence / fence.i: no-op here
      if (!emu.step(monitor)) return "FAULT@" + Long.toHexString(p) + " " + emu.getLastError() + " steps=" + n;
      n++;
    }
    return "TIMEOUT@" + Long.toHexString(emu.getExecutionAddress().getOffset());
  }
  void dump(String tag, String status) {
    out.println(scen + "|" + tag + "|status|" + status.replaceAll(" steps=\\d+", ""));
    out.println(scen + "|" + tag + "|sp|" + emu.readRegister("sp").toString(16));
    out.println(scen + "|" + tag + "|state80800|" + hex(0x80800, 0x400));
    out.println(scen + "|" + tag + "|frame|" + hex(0x81C74, 327));
    out.println(scen + "|" + tag + "|spi|" + hex(0x81DBC, 2616));
    out.println(scen + "|" + tag + "|host|" + hex(RES, 0x2A0));
    out.println(scen + "|" + tag + "|pal|" + hex(PALA, 0x30));
    out.println(scen + "|" + tag + "|pkt|" + hex(PKT, 32));
    out.println(scen + "|" + tag + "|steps|" + status.replaceAll(".*steps=(\\d+).*", "$1"));
  }
  // stop at the stock exit 0x2000D930, before the reply (sent from gp+0x398 = PKT) goes out
  String via(int... p) throws Exception { byte[] b = new byte[32]; for (int i = 0; i < p.length; i++) b[i] = (byte) p[i]; wb(PKT, b); emu.writeRegister("s1", B(PKT)); return run(0x2000DBAC, 0x2000D930, SENT); }
  static final long FRAME_RET = 0x2000C9F0L;   // the regular frame's call to the encoder returns here
  String enc() throws Exception { return run(0x2001518C, FRAME_RET, FRAME_RET); }
  String encFrom(long ret) throws Exception { return run(0x2001518C, ret, ret); }
  static final String[] REGS = "ra sp gp tp t0 t1 t2 s0 s1 a0 a1 a2 a3 a4 a5 a6 a7 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 t3 t4 t5 t6".split(" ");
  // Regular frame interrupted after `after` steps by the sleep routine's encoder call (timer IRQ: it zeroes the
  // frame, then encodes from 0x2000F8A8). The IRQ entry saves every register and runs on the same stack.
  String nested(int after) throws Exception {
    emu.writeRegister(emu.getPCRegister(), B(0x2001518C)); emu.writeRegister("ra", B(FRAME_RET));
    for (int i = 0; i < after; i++) if (!emu.step(monitor)) return "FAULT before IRQ";
    long pc = emu.getExecutionAddress().getOffset(); BigInteger[] r = new BigInteger[REGS.length];
    for (int i = 0; i < REGS.length; i++) r[i] = emu.readRegister(REGS[i]);
    emu.writeRegister("sp", r[1].subtract(B(0x80)));
    byte[] frameNow = emu.readMemory(toAddr(0x81C74), 327);
    wb(0x81C74, new byte[327]); String irq = encFrom(0x2000F8ACL);
    String spiIrq = hex(0x81DBC, 2616);
    for (int i = 0; i < REGS.length; i++) emu.writeRegister(REGS[i], r[i]);
    String main = run(pc, FRAME_RET, r[0].longValue());
    return "irq " + irq.replaceAll(" steps=\\d+", "") + " irq_spi_black=" + spiIrq.equals(blackSpi()) + " ; main " + main;
  }
  String blackSpi() { StringBuilder b = new StringBuilder(); for (int i = 0; i < 2616; i++) b.append("c0"); return b.toString(); }
  String render() throws Exception { w(0x80B5B, 0x28); return run(0x2000A104, -1, SENT); }
  void pattern() { byte[] f = new byte[327]; for (int i = 0; i < 109; i++) { f[3*i] = (byte)(i*2+1); f[3*i+1] = (byte)(i*3+2); f[3*i+2] = (byte)(255-i); } wb(0x81C74, f); }
  void hostPattern() { byte[] h = new byte[327]; for (int i = 0; i < 327; i++) h[i] = (byte)(i * 5 + 7); wb(RES, h); }
  int[] frame(int first, int n) { int[] p = new int[4 + 3*n]; p[0] = 7; p[1] = 0x7F; p[2] = first; p[3] = n; for (int i = 0; i < n; i++) { int L = first + i; p[4+3*i] = (L*7) & 255; p[5+3*i] = (L*13+50) & 255; p[6+3*i] = 200; } return p; }
  int[] ints(String s) { return Arrays.stream(s.split(" ")).mapToInt(Integer::parseInt).toArray(); }

  public void run() throws Exception {
    out = new PrintWriter(new FileWriter(getScriptArgs()[0]));
    // ---- both startup paths up to main, with garbage in the reserved bytes
    byte[] junk = new byte[0x2D0]; Arrays.fill(junk, (byte) 0xAA);
    fresh("boot_cold"); wb(PALA, junk); dump("main", run(0x20000000L, MAIN, SENT));
    fresh("boot_wake"); wb(PALA, junk); dump("main", run(0x0L, MAIN, SENT));
    // ---- VIA command 0x07, both protocol selector values
    String[][] viaCases = {
      {"bri5", "7 3 1 5"}, {"eff6", "7 3 2 6"}, {"eff18", "7 3 2 18"}, {"eff19", "7 3 2 19"}, {"eff0", "7 3 2 0"},
      {"speed", "7 3 3 1"}, {"colour", "7 3 4 64 128"}, {"ch2", "7 2 1 5"}, {"ch5", "7 5 1 5"}, {"ch126", "7 126 1 5"},
      {"rgb3", "7 127 0 3 255 0 0 0 255 0 0 0 255"}, {"rgb_keys_end", "7 127 89 3 1 2 3 4 5 6 7 8 9"},
      {"rgb_side", "7 127 92 9 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27"},
      {"rgb_end", "7 127 106 3 1 2 3 4 5 6 7 8 9"}, {"rgb_over", "7 127 107 3 1 2 3 4 5 6 7 8 9"},
      {"rgb_n0", "7 127 0 0"}, {"rgb_n10", "7 127 0 10 1 1 1"},
      {"rgb_first255", "7 127 255 1 9 9 9"}, {"rgb_first252", "7 127 252 1 9 9 9"},
      {"mode_keys", "7 127 254 1"}, {"mode_side", "7 127 254 2"}, {"mode_all", "7 127 254 3"},
      {"mode_bad", "7 127 254 4"}, {"mode_bad255", "7 127 254 255"}, {"query", "7 127 253"} };
    for (int sel : new int[]{0, 9})
      for (String[] c : viaCases) { fresh("via" + (sel == 9 ? "9_" : "_") + c[0]); w(0x80893, sel); dump("after", via(ints(c[1]))); }
    fresh("via_disable"); magic(3); dump("after", via(7, 127, 254, 0));
    fresh("via_query_keys"); magic(1); dump("after", via(7, 127, 253));
    fresh("via_query_all"); magic(3); dump("after", via(7, 127, 253));
    fresh("via_query_junk"); w(FLAG, 7, 0x42, 0x47, 0x52); dump("after", via(7, 127, 253));
    // ---- encoder alone
    // columns: mask, brightness, extra (0 none, 1 lights-off flag, 2 indicator flag, 3 junk word mask 4, 4 junk word other)
    String[][] encCases = { {"enc_off", "0 9 0"}, {"enc_keys", "1 9 0"}, {"enc_side", "2 9 0"}, {"enc_all", "3 9 0"},
                            {"enc_all_bri4", "3 4 0"}, {"enc_all_bri0", "3 0 0"}, {"enc_all_blank", "3 9 1"},
                            {"enc_all_indicator", "3 9 2"}, {"enc_junk_mask4", "0 9 3"}, {"enc_junk_word", "0 9 4"} };
    for (String[] c : encCases) {
      fresh(c[0]); int[] v = ints(c[1]); pattern(); hostPattern(); w(0x80876, v[1]); magic(v[0]);
      if (v[2] == 1) w(0x80B1B, 2); if (v[2] == 2) w(0x80B1C, 2);
      if (v[2] == 3) w(FLAG, 4, 0x42, 0x47, 0x52); if (v[2] == 4) w(FLAG, 0x32, 0x42, 0x47, 0x53);
      dump("after", enc());
    }
    // ---- end to end: all 109 LEDs in 13 packets, both groups on, render static, encode; keys only; then off
    fresh("e2e"); pattern();
    String s = via(7, 127, 254, 3); dump("enable", s);
    for (int first = 0; first < 109; first += 9) s = via(frame(first, Math.min(9, 109 - first)));
    dump("frames_sent", s);
    s = render(); s = enc(); dump("encode", s);
    s = via(7, 127, 254, 1); s = render(); s = enc(); dump("keys_only_encode", s);
    s = via(7, 127, 254, 2); s = render(); s = enc(); dump("side_only_encode", s);
    s = via(7, 127, 254, 3);
    s = via(7, 3, 1, 4); s = render(); s = enc(); dump("bri4_encode", s);
    s = via(7, 3, 2, 0); s = render(); s = enc(); dump("effect_off_encode", s);
    w(0x80AE9, 0); s = via(7, 3, 2, 6); s = render(); s = enc(); dump("usb_unconfigured_encode", s); w(0x80AE9, 1);
    s = via(7, 127, 254, 0); s = render(); s = enc(); dump("disabled_encode", s);
    // ---- encoder called from every non-frame site with direct mode on: must stay stock
    long[][] sites = { {0x2000CA40L}, {0x2000D2C8L}, {0x2000F8ACL}, {0x20011110L}, {0x20011130L} };
    for (long[] st : sites) {
      fresh("site_" + Long.toHexString(st[0])); pattern(); hostPattern(); magic(3); dump("after", encFrom(st[0]));
    }
    // ---- sleep IRQ landing inside a regular frame, early / middle / late, direct mode on and off
    for (int m : new int[]{0, 3}) for (int at : new int[]{3, 40, 2000, 20000}) {
      fresh("nested_m" + m + "_" + at); pattern(); hostPattern(); magic(m); dump("after", nested(at));
    }
    // ---- v3.3 palette + packed frames. Palette entry k = (16k+1, 255-10k, 7k); packed byte j = (37j+11) & 255.
    // compare.py checks the palette, every host LED = palette[nibble] and the encoded output independently.
    fresh("pal"); pattern(); hostPattern(); magic(3);
    int[] p1 = new int[5 + 27], p2 = new int[5 + 21];
    p1[0] = 7; p1[1] = 127; p1[2] = 252; p1[3] = 0; p1[4] = 9;
    p2[0] = 7; p2[1] = 127; p2[2] = 252; p2[3] = 9; p2[4] = 7;
    for (int k = 0; k < 16; k++) { int[] q = k < 9 ? p1 : p2; int o = 5 + 3 * (k < 9 ? k : k - 9); q[o] = (16*k+1) & 255; q[o+1] = 255 - 10*k; q[o+2] = 7*k; }
    dump("pal_lo", via(p1)); dump("pal_hi", via(p2));
    int[] k0 = new int[32], k1 = new int[32];
    k0[0] = 7; k0[1] = 127; k0[2] = 251; k0[3] = 0; k1[0] = 7; k1[1] = 127; k1[2] = 251; k1[3] = 56;
    for (int j = 0; j < 28; j++) { k0[4+j] = (37*j+11) & 255; k1[4+j] = (37*(j+28)+11) & 255; }
    dump("pk0", via(k0)); dump("pk56", via(k1));
    s = render(); s = enc(); dump("encode", s);
    w(0x80876, 4); s = render(); s = enc(); dump("bri4_encode", s); w(0x80876, 9);
    // must all be ignored: palette and host colours stay as they are (compare.py checks against pk56)
    String[][] bad = { {"pal_n0", "7 127 252 0 0"}, {"pal_n10", "7 127 252 0 10 1 1 1"}, {"pal_over", "7 127 252 8 9 1 1 1"},
                       {"pal_first16", "7 127 252 16 1 1 1 1"}, {"pal_first255", "7 127 252 255 1 1 1 1"},
                       {"pk_first109", "7 127 251 109 255 255"}, {"pk_first255", "7 127 251 255 255 255"} };
    for (String[] c : bad) dump(c[0], via(ints(c[1])));
    // last LED alone, then the last palette entry alone
    dump("pk108", via(7, 127, 251, 108, 0xF3)); dump("pal15", via(7, 127, 252, 15, 1, 9, 8, 7));
    fresh("pal_query"); dump("after", via(7, 127, 253));
    fresh("render_eff6"); pattern(); s = render(); dump("render", s); s = enc(); dump("encode", s);
    out.println("meta|mmio_reads|" + mmio.size());
    out.close(); emu.dispose(); println("MOCKTEST done");
  }
}
