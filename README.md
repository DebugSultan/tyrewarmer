# TyreWarmer

**Open-source SSD cache for large games on slow HDDs.**

Keep your huge game library on a cheap hard drive and let a small SSD serve the
blocks you actually use. The first load warms the cache, the next ones run at SSD
speed. For Windows 11, with no custom kernel driver.

> Status: prototype. Tested hard, but on few computers. Do not use it on data you have no
> copy of.

On a gaming PC with a 1 TB 7200 rpm hard drive and a 256 GB M.2 SATA SSD, reading about 1 GB of each
game from cold, 4 files at a time:

| | hard drive | first time | after that |
|---|---|---|---|
| Assetto Corsa | 23.1 s | 14.5 s | 5.2 s |
| BeamNG.drive | 28.0 s | 16.1 s | 7.0 s |
| City Car Driving | 27.5 s | 16.8 s | 8.2 s |
| DiRT Rally | 15.2 s | 10.3 s | 4.2 s |
| Euro Truck Simulator 2 | 19.4 s | 9.9 s | 4.4 s |

## Use

From a terminal opened as administrator, with `E:` on the hard drive and `C:` on the
SSD:

    tyrewarmer drives            list the drives and the best cache size for each
    tyrewarmer attach E: C:      start caching, now and at every boot
    tyrewarmer status            how much comes from the SSD
    tyrewarmer fast E: on        write to the SSD first: for installing games
    tyrewarmer check             compare every copy with the hard drive
    tyrewarmer detach E:         stop, and leave the hard drive as it was
    tyrewarmer uninstall         detach everything and remove TyreWarmer

Letters and files stay the same. A dedicated SSD is best; on the one Windows runs
from, at most a quarter can be used.

## How it works

    game -> NTFS -> Microsoft iSCSI initiator -> TyreWarmer -> SSD, or hard drive

A service opens the whole hard drive and presents it to Windows again, on the local
machine only. It works on blocks: of a 100 GB file, only the parts that are read take
room on the SSD.

- **Your data is always on the hard drive.** Every write gets there before it is
  confirmed; the SSD only holds copies. If it dies, nothing is lost.
- **Unless you ask for speed.** `tyrewarmer fast E: on` confirms writes when they are on
  the SSD, and moves them to the hard drive in the background. A power cut loses nothing
  that was flushed. If the SSD dies, the last writes are lost, and the drive is as it was
  shortly before. `fast E: off` when you copy what you cannot get again.
- **The hard drive stays a plain NTFS disk**, readable without TyreWarmer.
- **A virus scan does not empty it.** What is used again is kept; what is read once
  only competes for the rest.
- **Old data is never served.** Copies have checksums, and if the drive was used
  elsewhere the cache starts again from empty.

## Build

    cargo build --release                                     on Windows
    cargo build --release --target x86_64-pc-windows-gnu      from Linux, with mingw-w64

The engine also builds and is tested on Linux: `cargo test`, and `scripts/torture.sh`
for random power failures, broken SSDs and concurrent requests. `scripts/soak.sh` does it
for hours on real disks, killing the program now and then, and `scripts/elsewhere.sh`
checks that nothing old is kept after the NTFS drivers of Linux used the drive.

## Documents (in Italian)

- [Trying it on a real PC](docs/prova.md)
- [How large the SSD should be](docs/dimensioni.md)
- [Design, choices and limits](docs/progetto.md)

MIT licence.
