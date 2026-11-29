// Post-script: writes one .c per function plus an index (name, entry, size) to <outdir>.
import ghidra.app.script.GhidraScript;
import ghidra.app.decompiler.*;
import ghidra.program.model.listing.*;
import java.io.*;
public class ExportDecomp extends GhidraScript {
  public void run() throws Exception {
    File out = new File(getScriptArgs()[0]); out.mkdirs();
    DecompInterface di = new DecompInterface(); di.openProgram(currentProgram);
    PrintWriter idx = new PrintWriter(new File(out, "index.tsv"));
    PrintWriter all = new PrintWriter(new File(out, "all.c"));
    int ok = 0, fail = 0;
    for (Function f : currentProgram.getFunctionManager().getFunctions(true)) {
      DecompileResults r = di.decompileFunction(f, 60, monitor);
      String c = r.decompileCompleted() ? r.getDecompiledFunction().getC() : "/* FAILED: " + r.getErrorMessage() + " */\n";
      if (r.decompileCompleted()) ok++; else fail++;
      idx.printf("%s\t%s\t%d\n", f.getEntryPoint(), f.getName(), f.getBody().getNumAddresses());
      all.printf("\n// ===== %s @ %s =====\n%s", f.getName(), f.getEntryPoint(), c);
    }
    idx.close(); all.close();
    long code = 0; for (Instruction i : currentProgram.getListing().getInstructions(true)) code += i.getLength();
    int bad = currentProgram.getBookmarkManager().getBookmarkCount("Error");
    for (java.util.Iterator<ghidra.program.model.listing.Bookmark> it = currentProgram.getBookmarkManager().getBookmarksIterator("Error"); it.hasNext();) { ghidra.program.model.listing.Bookmark b = it.next(); println("ERRBM " + b.getAddress() + " " + b.getComment()); }
    println(String.format("SUMMARY functions=%d ok=%d fail=%d code_bytes=%d error_bookmarks=%d", ok+fail, ok, fail, code, bad));
  }
}
