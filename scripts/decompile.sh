#!/bin/sh
# Re-decompile both firmwares into decomp/. Usage: scripts/decompile.sh [keyboard|dongle]  (default: both)
set -e
R=$(cd "$(dirname "$0")/.." && pwd); cd "$R"
H=scripts/headless.sh; S="-scriptPath scripts/ghidra -postScript ExportDecomp.java"
case "${1:-both}" in keyboard|both)
  python3 -I scripts/patch_sleigh.py
  J=$(ls -d tools/jdk-25*); L=tools/ghidra_12.2_PUBLIC/Ghidra/Processors/RISCV/data/languages
  [ "$L/andestar_v5.sla" -nt "$L/riscv.rv32p.sinc" ] || JAVA_HOME=$PWD/$J PATH=$PWD/$J/bin:$PATH tools/ghidra_12.2_PUBLIC/support/sleigh $L/andestar_v5.slaspec
  rm -rf decomp/keyboard_V0106
  $H ghidra-projects crush80 -import images/keyboard_V0106.bin -overwrite -loader BinaryLoader -loader-baseAddr 0x20000000 \
     -processor RISCV:LE:32:AndeStar_v5 -cspec gcc -preScript KeyboardSetup.java $S decomp/keyboard_V0106 </dev/null 2>&1 | grep -E 'SUMMARY|ERROR' ;;
esac
case "${1:-both}" in dongle|both)
  rm -rf decomp/dongle_V0101
  $H ghidra-projects crush80 -import images/dongle_V0101.bin -overwrite -loader BinaryLoader -loader-baseAddr 0 \
     -processor TC32:LE:32:default -preScript DongleSetup.java $S decomp/dongle_V0101 </dev/null 2>&1 | grep -E 'SUMMARY|ERROR' ;;
esac
