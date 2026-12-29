#!/bin/bash
# elsewhere.sh [driver...]: a volume is cached, then used by the NTFS drivers of Linux. Copies that
# are not good any more must never be kept, and those that still are should be. It needs root (sudo),
# mkntfs and ntfs-3g; the drivers that this system does not have are skipped.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")/.."
cargo build -q --release --example image
image=$PWD/target/release/examples/image; dir=$(mktemp -d); loop=
clean() { mountpoint -q "$dir/m" && sudo umount "$dir/m"; [ -z "$loop" ] || sudo losetup -d "$loop"; rm -rf "$dir"; }
trap clean EXIT
mkdir "$dir/m"

mount_with() { # driver, options
    if [ "$1" = ntfs-3g ]; then sudo ntfs-3g -o "$2" "$loop" "$dir/m"; else sudo mount -i -t "$1" -o "$2" "$loop" "$dir/m"; fi
}
open_loop() { loop=$(sudo losetup -f --show -o 1048576 "$1"); }
close_loop() {
    ! mountpoint -q "$dir/m" || sudo umount "$dir/m"
    while pgrep -f "ntfs-3g.*$loop" >/dev/null; do sleep 0.1; done
    sudo losetup -d "$loop"; loop=
}

truncate -s 200M "$dir/drive"
printf 'label: dos\nstart=2048, type=7\n' | sfdisk -q "$dir/drive"
open_loop "$dir/drive"
sudo mkntfs -q -Q -p 2048 -H 255 -S 63 "$loop" 2>/dev/null
mount_with ntfs-3g rw
sudo mkdir "$dir/m/many"
sudo bash -c "for n in {1..3000}; do echo \$n > '$dir/m/many/'\$n; done; head -c 8M /dev/urandom > '$dir/m/big'"
close_loop
truncate -s 400M "$dir/cache"
"$image" "$dir/drive" "$dir/cache" >/dev/null

failed=0
for driver in "${@:-ntfs-3g ntfs3 ntfs}"; do for driver in $driver; do
    for act in nothing look overwrite map create rename; do
        cp --reflink=auto "$dir/drive" "$dir/d"; cp --reflink=auto "$dir/cache" "$dir/c"
        open_loop "$dir/d"
        if ! mount_with "$driver" "$([ $act = look ] && echo ro || echo rw)" 2>/dev/null; then
            echo "$driver: not here"; close_loop; break
        fi
        case $act in
            nothing) ;;
            look) cat "$dir"/m/many/* "$dir/m/big" >/dev/null;;
            overwrite) sudo dd if=/dev/urandom of="$dir/m/big" bs=64k count=5 seek=30 conv=notrunc status=none;;
            map) sudo python3 -I -c "import mmap, os, sys; m = mmap.mmap(os.open(sys.argv[1], os.O_RDWR), 0); m[5000000:5100000] = os.urandom(100000); m.flush()" "$dir/m/big";;
            create) echo new | sudo tee "$dir/m/new" >/dev/null;;
            rename) sudo mv "$dir/m/many/2999" "$dir/m/many/other";;
        esac
        close_loop
        result=$("$image" "$dir/d" "$dir/c")
        verdict=ok
        [[ $result == *" 0 different" ]] || verdict=WRONG
        [ $act != look ] || [[ $result == Kept* ]] || verdict=WRONG
        [ $verdict = ok ] || failed=1
        printf '%-8s %-10s %-6s %s\n' "$driver" $act $verdict "$result"
    done
done; done
[ $failed = 0 ] && echo "ALL GOOD" || { echo "SOME COPIES ARE WRONG"; exit 1; }
