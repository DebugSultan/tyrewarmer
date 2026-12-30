# How large the SSD should be

| hard drive | at least | **best** | more is wasted |
|---|---|---|---|
| up to 500 GB | 32 GB | **64 GB** | 128 GB |
| 1 TB | 64 GB | **256 GB** | 512 GB |
| 2 TB | 64 GB | **256 GB** | 512 GB |
| 4 TB | 64 GB | **256 GB** | 512 GB |
| 8 TB | 64 GB | **256 GB** | 512 GB |

- **Best**: beyond this, twice the SSD adds 2 or 3 points at most to the share of data read
  from it.
- **At least**: below this, one evening of play does not fit. With 16 GB on a drive of 1 TB or
  more the share falls to 25%: the cache is emptied while it is being filled.

## Twice the hard drive does not need twice the SSD
The cache has to hold what you use in a few weeks, and that does not grow with the drive: who
has 4 TB of games does not play twice as much as who has 2. Between 500 GB and 1 TB there is a
difference.

Share of data read from the SSD, with average habits:

| hard drive | 16 GB | 32 | 64 | 128 | 256 | 512 | 1024 |
|---|---|---|---|---|---|---|---|
| 500 GB | 84% | 86% | 89% | 90% | 90% | 90% | 90% |
| 1 TB | 25% | 68% | 80% | 85% | 90% | 91% | 91% |
| 2 TB | 27% | 63% | 73% | 79% | 84% | 86% | 86% |
| 4 TB | 25% | 59% | 71% | 75% | 79% | 82% | 82% |
| 8 TB | 24% | 60% | 70% | 74% | 77% | 79% | 79% |

It never gets to 100%, because the first time everything comes from the hard drive.

## Antivirus, file checks and backups
They read everything once, and could push out what you really use. So what is used again after
at least 10 minutes is kept apart, and the rest competes for the room that is left. The same
simulation, with a whole game read every 8 evenings and the whole drive every 30:

| 1 TB hard drive | 64 GB | 128 GB | 256 GB |
|---|---|---|---|
| keeping what was used last | 59% | 71% | 79% |
| **as TyreWarmer does** | **75%** | **79%** | **87%** |

## How far to trust this
It is a **simulation**, not a measurement: 240 evenings, with the real code that decides what
to keep, but with habits we made up (half Assetto Corsa with 1 to 12 cars and a track, half
other games of 20 to 140 GB, the drive 80% full). With more varied or more repetitive habits
the shares change by 2 to 6 points, and the shape of the table does not. Run it again with
`cargo run --release --example sizing`. What counts is what the window of TyreWarmer says after
a few weeks.

## An SSD of its own, or that of Windows
- **An SSD only for the cache is the best choice.** All of it can be used.
- **The one Windows runs from** works too, but the two compete for its speed and wear it
  together. TyreWarmer suggests **a quarter of it** at most: 125 GB on an SSD of 500. You can
  choose more, up to 10 GB less than what is free, which always stay for Windows.
