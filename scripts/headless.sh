#!/bin/sh
# Run Ghidra headless with the project-local JDK. Usage: scripts/headless.sh <analyzeHeadless args>
R=$(cd "$(dirname "$0")/.." && pwd)
J=$(ls -d "$R"/tools/jdk-25*)
export JAVA_HOME="$J" PATH="$J/bin:$PATH"
exec "$R/tools/ghidra_12.2_PUBLIC/support/analyzeHeadless" "$@"
