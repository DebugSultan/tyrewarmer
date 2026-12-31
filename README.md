<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/banner-dark.svg">
  <img src="docs/img/banner-light.svg" alt="TyreWarmer. Keep the library on a hard drive. Play it from an SSD.">
</picture>

# TyreWarmer: a free SSD cache for hard drives, on Windows 11

**TyreWarmer makes a small SSD work as a cache for a big hard drive.** What you
use ends up on the SSD by itself, a block at a time. Nothing to move, nothing to choose:
letters, folders and games stay where they are.

It is free, open source (MIT), written in Rust, and it installs no kernel driver of its own.

> [!WARNING]
> It is a prototype, tested hard but on few computers. Do not use it on data you have no
> copy of.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/loading-dark.svg">
  <img src="docs/img/loading-light.svg" alt="Loading times with the hard drive alone, the first time with TyreWarmer, and from the second time on. The numbers are in the table below.">
</picture>

## Why

Racing teams wrap their tyres in heated blankets before a car leaves the garage. A cold tyre
needs a few laps to give grip, a warm one is ready from the first corner. A hard drive full of
games has the same problem.

**Libraries grow faster than budgets.** Assetto Corsa is 13 GB when you install it, and over
300 GB once it has the cars and tracks you want. One evening of driving uses a few of them.

**Large SSDs became expensive.** The 2 TB Samsung 990 Evo Plus went from $113 in July 2025 to
$363 a year later ([source](https://www.harddiskprices.com/articles/ssd-prices-going-up)), as
data centres for AI bought the memory chips. Hard drives got dearer too, but much less: in
December 2026 [one shop](https://pcserverandparts.com/news/when-will-ssd-prices-go-down-2026/)
sold used 12 TB hard drives at about $29 per TB, and a used 3.84 TB SSD at $128.

**Hard drives are easy to find, and slow.** Not so much with one large file: with the thousands
of small pieces a game asks for. The drive we test does 151 random reads per second. Our cheap
SSD does 4,080.

So keep the terabytes on the hard drive, and let 128 or 256 GB of SSD hold the part you really
use. We found no mature open source program that does this on Windows, so here is one.

## The numbers

A gaming PC with a Ryzen 5 2600, 16 GB of memory, a GTX 1070, a 1 TB hard drive at 7200 rpm and
a 256 GB M.2 SATA SSD for the cache. The memory of Windows is emptied before each run, so
nothing comes from there.

<!-- loads -->
**Starting BeamNG.drive straight into a map** (West Coast USA), by a script, median of three
rounds that were all alike:

| | loading the map | from the desktop to the car | read from the hard drive |
|---|---|---|---|
| hard drive alone | 45.3 s | 86.7 s | 3.2 GB |
| first time with TyreWarmer | 51.3 s | 89.7 s | 4.8 GB |
| **from the second time on** | **31.0 s** | **52.8 s** | **2 MB** |

**Loading a track in F1 24**, timed by hand, one run for each:

| | to the main menu | loading the track | read from the hard drive |
|---|---|---|---|
| hard drive alone | 70.5 s | 41.6 s | 4.7 GB |
| first time with TyreWarmer | 66.5 s | 42.8 s | 4.4 GB |
| **from the second time on** | **53.6 s** | **16.5 s** | **0.1 GB** |
<!-- /loads -->

**Reading the files of five games**, always the same ones, median of three different parts. The
SSD here was an older one, of 128 GB:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/reading-dark.svg">
  <img src="docs/img/reading-light.svg" alt="Seconds to read about 1 GB of five games. Hard drive alone: 15 to 28. First time with TyreWarmer: 10 to 17. From the second time on: 4 to 8.">
</picture>

**Writing a game to the hard drive** goes through the SSD too, if you turn on fast writes:

| | fast writes off | fast writes on |
|---|---|---|
| copy City Car Driving, 8.3 GB in 21,843 files | 80 to 119 s | **33 to 36 s** |
| 1 MB pieces in no order, as Steam writes them | 95 to 103 MB/s | **359 MB/s** |

What does not change: the first time is as slow as the hard drive, the processor and the
graphics card still have their part of the work to do, and a download is as fast as your line.
All the numbers, with their conditions and the ones that did not go well, are
[here](docs/measurements.md).

## How it works

```mermaid
flowchart LR
    G[Game] --> W[Windows<br>NTFS]
    W --> T{TyreWarmer}
    T -->|used before| S[(SSD)]
    T -->|first time| H[(Hard drive)]
    H -.->|copy for next time| S
```

A service opens the whole hard drive and presents it to Windows again, on this computer only,
through the iSCSI client that is part of every Windows 11. That client is signed by Microsoft
and always there, so no driver of ours is needed.

- **It works on blocks, not on files.** Of a 100 GB file, only the parts that are read take
  room on the SSD.
- **Your data is always on the hard drive.** Every write gets there before it is confirmed,
  and the SSD only holds copies. If it dies, nothing is lost: the drive goes on at its own
  speed. We know because we took one out.
- **Unless you ask for speed.** With fast writes on, what you write is confirmed when it is on
  the SSD, and moves to the hard drive in the background. A power cut loses nothing that was
  flushed. If the SSD dies in that moment, the last writes are lost, and the drive is as it was
  shortly before. Fine for a game you can download again, not for your photos: there is a switch.
- **The hard drive stays a plain NTFS disk.** Without TyreWarmer it reads as before, on any PC.
- **A virus scan does not empty it.** What is used again is kept. What is read once only
  competes for the rest.
- **Old data is never served.** Every copy has a checksum, and if the drive was used on another
  computer the cache starts again from empty.

## Who it is for

Anyone with **a lot of data, of which a small part is used again and again**. We built it for
games and measured it with games. The others below have the same shape, and we would love to
see numbers from them.

| | what stays on the hard drive | what ends up on the SSD |
|---|---|---|
| **Sim racing and modded games** | hundreds of cars, tracks and mods | the ones you drive this month |
| **Game libraries** | everything you own, installed | what you are playing |
| **Flight simulators** | the scenery of half the world | the airports you fly from |
| **Music production** | sample libraries and virtual instruments | the sounds of your current projects |
| **Photography** | years of raw files | the catalogue, the previews, the last shoots |
| **Video editing** | footage and finished work | proxies, titles and assets you use everywhere |
| **3D, CAD and maps** | textures, parts, point clouds, tiles | those of the open project |
| **Game and software development** | engines, assets, repositories, virtual machines | what every build reads again |
| **Local AI models** | dozens of models, tens of GB each | the two or three you load every day |
| **Research** | data sets | the one every run goes through |
| **Schools, labs, gaming cafés** | the same large software on every PC | the lesson, or the game, of the day |
| **Older PCs** | the disk that is already there | an upgrade with nothing to reinstall |

**It does not help** with what is read only once (films, backups), with the drive Windows itself
starts from, or on Linux servers, that have `bcache` and `lvmcache` already.

## Try it

You need Windows 11, a hard drive that is not the one Windows starts from, and some room on an
SSD formatted as NTFS. Download `TyreWarmer-Setup.exe` from the
[releases](https://github.com/DebugSultan/tyrewarmer/releases) and open it: it finds the drives,
suggests a size, and installs with one permission. From then on it starts with Windows, and stays in
an icon near the clock. It goes away from Settings > Apps, as any other program.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/window-dark.png">
  <img src="docs/img/window-light.png" width="720" alt="The window of TyreWarmer. On the left, the first time: a hard drive, an SSD, how much of it to use, and a button. On the right, a drive that is on: a tyre whose band shows that 69% of what was read came from the SSD, the room taken by the cache, the switch for fast writes, and a link to measure the difference.">
</picture>

**First, a copy of the data you do not want to lose**: it is tested hard, but on few computers.
[The guide](docs/guide.md) has the rest, and what to do if something goes wrong.

The same from a terminal opened as administrator, with `E:` on the hard drive and `C:` on the
SSD:

    tyrewarmer drives            list the drives and the best cache size for each
    tyrewarmer attach E: C:      start caching, now and at every boot
    tyrewarmer status            how much comes from the SSD
    tyrewarmer fast E: on        write to the SSD first: for installing games
    tyrewarmer bench E:          measure how much quicker it became
    tyrewarmer empty E:          forget all the copies
    tyrewarmer check             compare every copy with the hard drive
    tyrewarmer detach E:         stop, and leave the hard drive as it was
    tyrewarmer uninstall         detach everything and remove TyreWarmer

| hard drive | at least | **best** | more is wasted |
|---|---|---|---|
| up to 500 GB | 32 GB | **64 GB** | 128 GB |
| 1 TB and more | 64 GB | **256 GB** | 512 GB |

These sizes come from [a simulation](docs/sizes.md) of 240 evenings of play. An SSD of its own is
best. On the one Windows starts from, TyreWarmer suggests a quarter at most, and you can choose
otherwise.

## Your numbers

All the numbers above come from one PC. Yours are the most useful thing you can give to the project,
good or bad. **Measure the difference**, in the window, reads the same parts of one of your games from
the hard drive alone and then from the SSD, in a few minutes:

| reading 1 GB of City Car Driving | time | speed |
|---|---|---|
| hard drive alone | 26.8 s | 38 MB/s |
| **with the cache** | **2.7 s** | 379 MB/s |

**Share on GitHub** opens a form that is filled in already: the models of drives and processor, no
names, no serial numbers, no paths. Nothing is sent until you press the button there. The rest is in
[how to help](CONTRIBUTING.md), and all the numbers so far are
[here](https://github.com/DebugSultan/tyrewarmer/issues?q=label%3Ameasurements). Without an account,
**Send without a name** gives us the same numbers.

There are also anonymous reports, once a week, with what works and what fails. They are **off** until
you turn them on, and you see [exactly what is sent](docs/guide.md#anonymous-reports) before.

## Questions

### Can I use a small SSD as a cache for a hard drive on Windows 11?
Yes, this is what TyreWarmer does. You choose the hard drive, the SSD, and how much of it to use. It is
free and open source, and it needs no special motherboard, processor or brand of SSD.

### Will my games load faster from the hard drive?
From the second time on, yes. On our PC a track of F1 24 went from 41.6 to 16.5 seconds, and BeamNG.drive
from 86.7 to 52.8. The first time is as slow as before, or a little slower.

### Do I have to move or reinstall my games?
No. Letters, folders and launchers stay as they are. It works below the files, so Steam and the others do
not know that it is there.

### How large does the SSD have to be?
For a hard drive of 1 TB or more, 256 GB is best and 64 GB is the least that makes sense.
[Here is why](docs/sizes.md). A part of the SSD that you already have is enough to begin.

### Is it like moving a game to the SSD?
It is less work, and takes less room. Only the parts that are really read are copied, for all your games
together, and what you stop using leaves room by itself. A game that is all on a good SSD is still quicker.

### What happens if the SSD dies, or if I remove TyreWarmer?
The hard drive goes on alone, with all your files: the SSD only has copies. The exception is fast writes,
that are off until you turn them on: with them, the last things you wrote can be lost if the SSD dies.

### Is it an alternative to PrimoCache?
Yes, if what you want is an SSD that makes a hard drive quicker on Windows 11, for free and with the code in
the open. PrimoCache has been around for years and does more: it also caches in memory, and works on older
versions of Windows. We have not measured one against the other. Here is
[a comparison](https://tyrewarmer.laserpollo.com/#primocache); PrimoCache is a product of Romex Software, that
has nothing to do with this project.

### Does it use the memory of the PC as a cache?
No, only the SSD, so what is there is still there after a restart. Windows goes on using the free memory in
its own way.

### Does it work on Windows 10, or with the drive Windows starts from?
No. It is made for Windows 11, and for a hard drive that is not the one Windows starts from.

## How it is tested

A cache that is wrong once in a million reads is worse than no cache, so most of the work went
here: random power cuts at every point of a write, SSDs that fail or lie, drives pulled out
while in use, the disk changed by three different Linux drivers, hours of random requests with
the program killed now and then. Every block of the test library says what it should contain, so
a wrong one is noticed without trusting any other copy.

    cargo test                   the engine, on Windows and on Linux
    scripts/torture.sh           power failures, broken SSDs, concurrent requests
    scripts/soak.sh              hours of it, on real disks
    scripts/elsewhere.sh         what happens after Linux used the drive

## What comes next

- **More computers.** So far it has run on one gaming PC and on a virtual machine. That is not
  enough.
- **Online games.** The anti-cheat of EA accepts it, up to driving alone. Real matches, and the
  other anti-cheats, are still to be tried.
- **A signed program**, or Smart App Control will block it where it is on.
- **Two SSDs**: a large one for what you read, a fast one for what you write.
- **Warming up on purpose**: choose a game in the afternoon, and find it ready in the evening.

## Support the project

TyreWarmer is free. If it saved you the price of a large SSD, you can
[feed the laser chicken with PayPal](https://www.paypal.com/donate/?hosted_button_id=QXCBJ2ZUNCBQG).
[Your numbers](#your-numbers) help just as much, and cost nothing.

## Build

    cargo build --release                                     on Windows
    cargo build --release --target x86_64-pc-windows-gnu      from Linux, with mingw-w64

## Documents

- [How to use it, and what to do if something goes wrong](docs/guide.md)
- [How large the SSD should be](docs/sizes.md)
- [Measurements](docs/measurements.md)
- [How to help: numbers, problems, code](CONTRIBUTING.md)
- [Security](SECURITY.md)

MIT licence.
