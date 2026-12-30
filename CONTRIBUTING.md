# How to help

TyreWarmer has run on few computers. The most useful thing you can do takes three minutes and no
code: **run it, and tell how it went**.

## Your numbers

In the window choose **Measure the difference**, then **Share on GitHub**. A form opens, filled in
already, and you decide whether to send it. From a terminal opened as administrator:

    tyrewarmer bench E:                                  a game of its choice
    tyrewarmer bench E: "E:\SteamLibrary\steamapps\common\BeamNG.drive"

It reads the same files three times: from the hard drive alone, then with the cache that does not
have them, then with the cache that does. Bad numbers are welcome: they are the ones we learn from.
To make them worth comparing:

- close games, launchers and downloads, and do not use that drive meanwhile;
- choose a game that is large, and that you did not just play: Windows may have it in memory;
- if you changed something and measure again, measure the same game.

The report has the models of the drives and of the processor, the memory and the version of Windows.
It has no serial numbers, no user name and no paths. A folder that does not come from a store is not
named.

## When something goes wrong

[Tell us](https://github.com/DebugSultan/tyrewarmer/issues/new?template=bug.yml). One problem for
each issue, with what `tyrewarmer status` says and the end of the log. Look at the log before you
paste it: it can have the names of files that were in use.

**A wrong or missing file comes before everything else.** Stop making that drive quicker, do not
empty the cache, and say it in the first line.

A hole in the security goes [here, in private](https://github.com/DebugSultan/tyrewarmer/security/advisories/new).

## Code

Open an issue before writing something large: it may be in progress, or left out on purpose.

    cargo test --release                                      most of it runs on Linux too
    cargo build --release --target x86_64-pc-windows-gnu      from Linux, with mingw-w64
    scripts/torture.sh                                        power failures, broken SSDs

What is asked of a change:

- **The hard drive is always right.** A cache may forget, be slow or refuse to start. It may never
  give back something the drive does not have. When in doubt the copy is thrown away.
- **A test that fails without it.** For the engine, one that cuts the power in the middle: see
  `tests/coherence.rs` and `tests/behind.rs`.
- **Changes to `cache.rs`, `behind.rs`, `index.rs` or `witness.rs` go through `scripts/torture.sh`**
  before you send them, for some minutes at least.
- **Few dependencies.** The program runs with all the rights on the computers of others: each
  library is one more to trust.
- **What the user reads is short**, says what to do, and exists in English and in Italian.
  If you do not know one of the two, say so: someone else will write it.

What you send is under the same [MIT licence](LICENSE) as the rest.
