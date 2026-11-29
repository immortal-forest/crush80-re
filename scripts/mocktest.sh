#!/bin/sh
# Build the direct-mode patch, emulate original + patched in Ghidra, print the differences. ~1 min.
set -e
R=$(cd "$(dirname "$0")/.." && pwd); cd "$R"
python3 -I scripts/build_patch.py
for t in original patched; do
  [ $t = original ] && src=images/keyboard_V0106.bin || src=build/keyboard_V0106_direct.bin
  scripts/headless.sh ghidra-projects crush80 -import $src -overwrite -loader BinaryLoader -loader-baseAddr 0x20000000 \
    -processor RISCV:LE:32:AndeStar_v5 -cspec gcc -scriptPath scripts/ghidra -preScript KeyboardSetup.java \
    -postScript MockTest.java "$R/mock/$t.txt" </dev/null 2>&1 | grep -E 'MOCKTEST|SCRIPT ERROR' 
done
python3 -I mock/compare.py mock/original.txt mock/patched.txt
