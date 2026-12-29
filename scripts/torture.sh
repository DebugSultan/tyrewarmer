#!/bin/bash
# Runs the coherence tests on many random seeds in parallel: torture.sh [first seed] [processes]
cd "$(dirname "$0")/.." || exit 1
N=${2:-4}
B=$(cargo test --no-run -p tyrewarmer --test coherence 2>&1) || { echo "$B"; exit 1; }
T=$(sed -n 's/^ *Executable.*(\(.*\))$/\1/p' <<< "$B")
[ -x "$T" ] || { echo "no test program in: $B"; exit 1; }
O=$(mktemp -d); trap 'rm -rf "$O"' EXIT
for i in $(seq 0 $((N - 1))); do FROM=$((${1:-0} + i * 4)) SEEDS=4 "$T" -q --test-threads 2 random_use concurrent_use --nocapture > "$O/$i" 2>&1 & done
"$T" -q a_ > "$O/a" 2>&1 &
wait
grep -hE 'test result|panicked|seed [0-9]|kept|wrong|assert|waited' "$O"/*
# Every process must have said that all went well: silence is not success.
[ "$(grep -l 'test result: ok' "$O"/* | wc -l)" = $((N + 1)) ] && echo "ALL GOOD" || { echo FAILED; exit 1; }
