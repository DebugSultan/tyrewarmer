# Measurements

All on one gaming PC: Ryzen 5 2600, 16 GB of memory, GTX 1070, Windows 11 on an NVMe SSD, a 1 TB
hard drive at 7200 rpm. The memory of Windows is emptied before each run, so nothing comes from
there. When reading and copying files, their content was compared with the original, and was
always the same.

Unless it says otherwise the cache is on a 256 GB M.2 SATA SSD, that can keep writing at
460 MB/s.

## Loading a level

**BeamNG.drive**, the map West Coast USA. A script starts it from the desktop straight into the
map, and reads the times in the log of the game. Median of three rounds of the three states:

| | until the map starts loading | loading the map | until you can drive | from the hard drive |
|---|---|---|---|---|
| hard drive alone | 35.9 s | 45.3 s | 86.7 s | 3.2 GB |
| first time with TyreWarmer | 33.1 s | 51.3 s | 89.7 s | 4.8 GB |
| **from the second time on** | **18.2 s** | **31.0 s** | **52.8 s** | 0.002 GB |

The three rounds, until you can drive: 93.7, 86.6 and 86.7 s with the hard drive alone, 92.8,
89.7 and 89.1 s the first time, 52.4, 52.9 and 52.8 s from the second time on. The first time is a little
slower than the hard drive alone, because TyreWarmer reads ahead more than the game asks for.

**F1 24**, a track. One round, timed by hand by who was playing:

| | to the main menu | loading the track | read in all | from the hard drive |
|---|---|---|---|---|
| hard drive alone | 70.5 s | 41.6 s | 4.7 GB | 4.7 GB |
| first time with TyreWarmer | 66.5 s | 42.8 s | 4.6 GB | 4.4 GB |
| **from the second time on** | **53.6 s** | **16.5 s** | 4.5 GB | 0.1 GB |

## Reading the files of the games

About 1 GB of whole files for each game, always the same ones. Median of three different parts.
Here the cache was on an older and slower SATA SSD, of 128 GB.

| 4 files at a time | hard drive alone | first time with TyreWarmer | from the second time on |
|---|---|---|---|
| Assetto Corsa (890 files) | 23.1 s | 14.5 s | 5.2 s |
| BeamNG.drive (1,316) | 28.0 s | 16.1 s | 7.0 s |
| City Car Driving (2,823) | 27.5 s | 16.8 s | 8.2 s |
| DiRT Rally (309) | 15.2 s | 10.3 s | 4.2 s |
| Euro Truck Simulator 2 (16) | 19.4 s | 9.9 s | 4.4 s |

| one file at a time | hard drive alone | first time with TyreWarmer | from the second time on |
|---|---|---|---|
| Assetto Corsa | 18.9 s | 18.3 s | 10.2 s |
| BeamNG.drive | 18.5 s | 16.6 s | 9.5 s |
| City Car Driving | 44.9 s | 30.3 s | 21.0 s |
| DiRT Rally | 10.2 s | 12.2 s | 6.9 s |
| Euro Truck Simulator 2 | 6.0 s | 6.8 s | 4.0 s |

The first time, one file at a time, two games were a little slower than with the hard drive
alone.

## The limits of the disks

With the 128 GB SSD:

| | hard drive alone | from the copies on the SSD |
|---|---|---|
| reading in sequence | 196 MB/s | 465 MB/s |
| random reads of 4 KB, one at a time | 151 per second | 4,080 per second |
| random reads of 4 KB, 32 together | 370 per second | 9,013 per second |
| writing in sequence over a file that has copies | 195 MB/s | 187 MB/s |

The processor works 1.6 s for each GB read in pieces of 1 MB, against 0.6 s with the SSD alone.

## Writing, with fast writes on

What you gain depends on how fast the SSD can keep writing:

| | off | SATA SSD, 160 MB/s | SATA SSD, 460 MB/s | NVMe SSD |
|---|---|---|---|---|
| City Car Driving, 8.3 GB in 21,843 files | 80 to 119 s | 61 to 62 s | 33 to 36 s | 22.5 s |
| 1 MB pieces in no order, like Steam | 95 to 103 MB/s | 156 to 160 MB/s | 359 MB/s | 629 MB/s |

With the slower SSD, copying a game made of a few large files does not change: 41 s off, 42 s
on. For a download the limit is almost always the line: F1 24, 65.8 GB, was downloaded at
69.5 MB/s instead of 62.5.

## Doing it again

`tyrewarmer bench E:`, or **Measure the difference** in the window, does it on any PC. The hard drive
alone is measured with the cache put aside: on this PC it gives 26.1 to 26.8 s for 1 GB of City Car
Driving, against the 27.5 s measured without TyreWarmer.

`twbench`, in `crates/bench`, reads the same parts of a game with and without TyreWarmer:

    twbench purge                              empty the memory of Windows
    twbench game D:\Games\Game 1 3 1000 4      a third of the game, 1000 MB, 4 files at a time
    twbench same D:\Game E:\Copy               compare two folders, byte by byte
