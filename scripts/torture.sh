#!/bin/bash
# Runs the tests of the engine on many random seeds in parallel: torture.sh [first seed] [processes]
cd "$(dirname "$0")/.." || exit 1
N=${2:-4}
B=$(cargo test --no-run -p tyrewarmer --test coherence --test behind 2>&1) || { echo "$B"; exit 1; }
O=$(mktemp -d); trap 'rm -rf "$O"' EXIT
for t in coherence behind; do
    T=$(sed -n "s/^ *Executable tests\/$t.rs (\(.*\))$/\1/p" <<< "$B")
    [ -x "$T" ] || { echo "no test program in: $B"; exit 1; }
    for i in $(seq 0 $((N - 1))); do FROM=$((${1:-0} + i * 4)) SEEDS=4 "$T" -q --test-threads 2 random_use concurrent_use a_ssd_can_die --nocapture > "$O/$t$i" 2>&1 & done
    "$T" -q --test-threads 4 --skip random_use --skip concurrent_use --skip a_ssd_can_die > "$O/$t" 2>&1 &
done
wait
grep -hE 'test result|panicked|seed [0-9]|kept|wrong|assert|waited|waiting' "$O"/*
# Every process must have said that all went well: silence is not success.
[ "$(grep -l 'test result: ok' "$O"/* | wc -l)" = $((2 * N + 2)) ] && echo "ALL GOOD" || { echo FAILED; exit 1; }
