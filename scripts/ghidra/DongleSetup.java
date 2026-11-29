// Pre-script for the dongle (Telink B85, TC32). Raw flash image at 0 (ramcode at low
// addresses is copied to SRAM by the boot ROM and runs at the same addresses).
// Adds the register window and SRAM, turns on Aggressive Instruction Finder.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.mem.*;
import ghidra.program.model.address.*;
public class DongleSetup extends GhidraScript {
  public void run() throws Exception {
    Memory m = currentProgram.getMemory();
    for (MemoryBlock b : m.getBlocks()) println("BLOCK " + b.getName() + " " + b.getStart() + "-" + b.getEnd());
    if (m.getBlock(toAddr(0x840000)) == null) {
      MemoryBlock s = m.createInitializedBlock("SRAM", toAddr(0x840000), 0x10000, (byte)0, monitor, false);
      s.setRead(true); s.setWrite(true); s.setExecute(true);
    }
    // Values read from the V0101 startup literal pool (0x160-0x1bc):
    // ramcode window 0x1c00 (reg 0x80060c), .data flash 0x57d4 -> SRAM 0x842500..0x8427bc.
    MemoryBlock sb = m.getBlock(toAddr(0x840000));
    if (!sb.isInitialized()) m.convertToInitialized(sb, (byte)0);
    byte[] ram = getBytes(toAddr(0x0), 0x1c00);
    m.setBytes(toAddr(0x840000), ram);
    byte[] data = getBytes(toAddr(0x57d4), 0x8427bc - 0x842500);
    m.setBytes(toAddr(0x842500), data);
    sb.setExecute(false);  // SRAM is only the data-bus view; code runs at 0..0x1c00
    setAnalysisOption(currentProgram, "Aggressive Instruction Finder", "true");
    createFunction(toAddr(0x0), "reset_vector");
    createFunction(toAddr(0x10), "irq_vector");
  }
}
