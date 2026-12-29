#!/bin/bash
# soak.sh <folder on a hard drive> <folder on an SSD> [minutes] [GB of the drive] [GB of the cache]
# Random use of real disks, on files of its own, killing the program now and then: everything that is
# read must be what was written last. No root needed, only mkntfs. The files are kept for the next
# time: delete tyrewarmer-soak.* when done.
set -euo pipefail
hdd=$1/tyrewarmer-soak.drive ssd=$2/tyrewarmer-soak.cache notes=$2/tyrewarmer-soak.notes
end=$((SECONDS + ${3:-30} * 60)) size=${4:-32} cache=${5:-6}
here=$(dirname "$(readlink -f "$0")")
soak=${SOAK:-$here/../target/release/examples/soak}
[ -x "$soak" ] || (cd "$here/.." && cargo build -q --release --example soak)
PATH=$PATH:/usr/sbin:/sbin

if [ ! -f "$hdd" ]; then
    rm -f "$ssd" "$notes" "$hdd".*
    # Written for real: from what was never written, a hard drive reads without moving.
    dd if=/dev/zero of="$hdd.new" bs=4M count=$((size * 256)) oflag=direct status=none
    truncate -s $((size * 1024 - 1))M "$hdd.part"
    mkntfs -q -Q -F -p 2048 -H 255 -S 63 "$hdd.part" 2>/dev/null
    dd if="$hdd.part" of="$hdd.new" bs=1M seek=1 conv=notrunc,sparse status=none
    printf 'label: dos\nstart=2048, type=7\n' | sfdisk -q "$hdd.new" >/dev/null 2>&1
    rm "$hdd.part"; mv "$hdd.new" "$hdd"
fi
[ -f "$ssd" ] || dd if=/dev/zero of="$ssd" bs=4M count=$((cache * 256)) oflag=direct status=none

killed=0 closed=0 last=
while [ $SECONDS -lt $end ]; do
    if [ $((RANDOM % 3)) = 0 ]; then
        out=$("$soak" "$hdd" "$ssd" "$notes" $((20 + RANDOM % 60))) || { echo "$out"; echo "FAILED"; exit 1; }
        this=closed closed=$((closed + 1))
    else
        out=$(timeout -s KILL $((5 + RANDOM % 60)) "$soak" "$hdd" "$ssd" "$notes" 3600) && { echo "$out"; echo "FAILED: it stopped by itself"; exit 1; }
        this=killed killed=$((killed + 1))
    fi
    echo "$(date +%T) $this: $(tr '\n' ' ' <<< "$out")"
    # Nobody else used the files, so the copies are always good.
    if [[ $out == *WRONG:* || $out != *after* || ( -n $last && $out != Kept* ) ]]; then echo "FAILED"; exit 1; fi
    last=$this
done
echo "ALL GOOD: killed $killed times, closed $closed times"
