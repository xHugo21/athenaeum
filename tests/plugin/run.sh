#!/bin/sh
# Runs the plugin Lua tests under LuaJIT, the interpreter KOReader embeds.
# Usage: tests/plugin/run.sh
set -e
cd "$(dirname "$0")/../.."

for file in athenaeum.koplugin/*.lua; do
  luajit -e "assert(loadfile('$file'))" || { echo "syntax error: $file"; exit 1; }
done
echo "syntax ok"

for test in tests/plugin/*_test.lua; do
  echo "== $test"
  luajit "$test"
done
