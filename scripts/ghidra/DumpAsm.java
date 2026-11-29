// Post-script: print disassembly for ranges. Args: start:end [start:end ...] (hex)
import ghidra.app.script.GhidraScript;
import ghidra.program.model.listing.*;
public class DumpAsm extends GhidraScript {
  public void run() throws Exception {
    for (String r : getScriptArgs()) {
      if (r.startsWith("refs=")) { var t = toAddr(Long.parseLong(r.substring(5), 16)); for (var ref : getReferencesTo(t)) { Function f = getFunctionContaining(ref.getFromAddress()); println("REF " + t + " <- " + ref.getFromAddress() + " " + ref.getReferenceType() + " in " + (f == null ? "?" : f.getName())); } continue; }
      String[] p = r.split(":"); var a = toAddr(Long.parseLong(p[0], 16)); var e = toAddr(Long.parseLong(p[1], 16));
      if (getInstructionAt(a) == null) disassemble(a);
      Function f = getFunctionContaining(a); println("RANGE " + r + " in " + (f == null ? "?" : f.getName() + "@" + f.getEntryPoint()));
      for (Instruction i = getInstructionAt(a) != null ? getInstructionAt(a) : getInstructionAfter(a); i != null && i.getAddress().compareTo(e) < 0; i = i.getNext()) {
        StringBuilder b = new StringBuilder(); for (byte x : i.getBytes()) b.append(String.format("%02x", x));
        println(String.format("ASM %s %-8s %s", i.getAddress(), b, i));
      }
    }
  }
}
