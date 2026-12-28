#!/bin/bash
# Runs the coherence tests on many random seeds in parallel: torture.sh [first seed] [processes]
set -e
cd "$(dirname "$0")/.."
T=$(cargo test --no-run -p tyrewarmer --test coherence 2>&1 | sed -n 's/^ *Executable.*(\(.*\))$/\1/p')
O=$(mktemp -d); trap 'rm -rf "$O"' EXIT
for i in $(seq 0 $((${2:-4} - 1))); do FROM=$((${1:-0} + i * 4)) SEEDS=4 "$T" -q --test-threads 2 random_use concurrent_use --nocapture > "$O/$i" 2>&1 & done
"$T" -q a_ > "$O/a" 2>&1 || true
wait
grep -hE 'test result|panicked|seed [0-9]|kept|wrong|assert' "$O"/* || true
! grep -lqE 'FAILED|panicked' "$O"/*
