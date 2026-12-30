# How to use it

**First, a copy of the data you do not want to lose.** This is young software: tested hard, but
on few computers.

## What you need
- Windows 11 and an administrator account.
- A hard drive with your games. Not the one Windows starts from: TyreWarmer refuses it.
- Room on an SSD formatted as NTFS. How much: [sizes.md](sizes.md).
- Smart App Control off, or it blocks the program because it is not signed yet. It is in Windows
  Security > App & browser control. If it is in evaluation mode the program works, but Windows
  could turn it on by itself later.

## Turning it on
Download `TyreWarmer-Setup.exe` from the [releases](https://github.com/DebugSultan/tyrewarmer/releases).
It is not signed yet, so Windows says that it does not know who made it: **More info**, then
**Run anyway**. To check that you have the file that was published, compare its hash with the one
next to the download:

    Get-FileHash TyreWarmer-Setup.exe

Open it with a double click. It proposes a hard drive, an SSD and a size: change
them if you like, and press **Install**. Windows asks for your permission, the drive disappears
for a few seconds, and it comes back with the same letter and the same files.

The bar shows how much of the SSD the cache takes, in hundredths and in GB, and where the
suggested size is. On the SSD Windows runs from, more than that is possible but not a good idea.

If a program is using the drive you are told which one: close it and try again. It can be the
antivirus too, after installing a lot: wait a few minutes. **Do it anyway** goes on in any case,
but what those programs did not save is lost.

From then on it starts with Windows, and you can delete the file you downloaded: the program is
in the Start menu, and its icon is near the clock.

In Disk Management the original drive is now "Offline", and there is a new one, "TyreWarm". That
is how it works: **do not put the original online** while the cache is on.

## Seeing whether it works
Load a game, close it, restart the PC and load it again. The first time is as always, the second
is the quick one. The tyre in the window shows how much of what you read came from the SSD.

**Measure the difference** puts a number on it. It reads three parts of a game from the hard drive
alone, then with the cache, and tells how many times quicker it is: a few minutes, better if nothing
else uses that drive. Meanwhile the cache is put aside, not emptied. A game also has work to do for
the processor and the graphics card, so a level does not become as much quicker as its files.
[Your numbers are useful to everyone](../CONTRIBUTING.md#your-numbers).

## Installing faster
Turn on **Fast writes** before you install or update a game. It is written to the SSD, and then
to the hard drive in the background. How much you gain depends on the SSD: a game of 8 GB was
copied in 22 seconds instead of 119 with the cache on an NVMe SSD, and in 65 to 69 instead of 80
to 115 with a cheap SATA one. With a download, your line decides.

**Until they are moved, the last writes are only on the SSD: if it dies then, they are lost.** A
game can be downloaded again. For photos, documents and saved games turn it off first: it is for
the whole drive.

The window says how much is still to be moved. If you turn off the PC before the end, the rest
waits on the SSD and goes on at the next start: **do not take out the SSD, and do not use the hard
drive elsewhere, before you turn fast writes off** and nothing is left.

## Emptying the cache
Everything on the SSD is only a copy, so you lose no file. But all of it has to be read again
from the hard drive, once. You never need to do it: when it is full, what you use less leaves
room for the rest.

## Going back
In the settings: **Stop making it quicker** gives the drive back to Windows as it was, and
**Remove TyreWarmer** does the same for all of them and removes the program. It is the same as
removing it from Settings > Apps of Windows. No file is lost.

## If something goes wrong
Your data is on the hard drive, on a plain NTFS disk (except, with fast writes on, what is still
to be moved). The window says what is wrong, and the icon gets a red dot.

- **The SSD failed, was taken out, or the file of the cache was deleted**: the hard drive goes on
  alone, at its own speed. If the SSD comes back the cache starts again. If it is gone, stop
  making the drive quicker and turn it on again.
- **The hard drive was taken out while in use**: it disappears like any other, and starts again
  when you connect it. It has to be connected when you go back, or it would stay offline.
- **It stays offline after you moved it to another port**: Windows remembers this for each port.
  Put it online from Disk Management.
- **Nothing answers**: in a terminal opened as administrator, `tyrewarmer.exe uninstall --force`
  gives the drives back even without the service.

If not even that works, the drive can be taken back by hand, from PowerShell as administrator:

    Stop-Service TyreWarmer
    Set-Service TyreWarmer -StartupType Disabled
    Get-Disk                              find the number of the drive that is offline
    Set-Disk -Number N -IsOffline $false
    Set-Disk -Number N -IsReadOnly $false

The log is in `C:\ProgramData\TyreWarmer\log.txt`: attach it when you report a problem.

## Anonymous reports
They are **off**, and stay off unless you turn them on in the settings. They help to know on which
drives TyreWarmer works well, and where it fails. **See what is sent**, there, shows the whole report
before you decide.

- **What is in them**, once a week: the version of TyreWarmer and of Windows, the models and sizes of
  the drives it uses, how much came from the SSD, whether fast writes are on, whether an SSD failed,
  and at which lines of the program there were errors.
- **After a measurement** you can also send that one alone, with **Send without a name**: the same
  models, the processor, the memory, the name of the game and the times. The reports stay off.
- **What is not in them**: names, files, paths, serial numbers, or any code that tells one computer
  from another. If your drives are a rare pair, two reports of yours may look like they come from the
  same computer, but nothing says whose it is. This also means that we cannot find the ones you sent
  to delete them.
- **Where they go**: to `tyrewarmer.laserpollo.com`, encrypted. It is run by who makes TyreWarmer, on
  Cloudflare, with the database in the European Union. We keep the report and the day it came, and
  not the address it came from. Cloudflare sees that address, as anyone who carries the traffic does.
- **What for**: only to make TyreWarmer better. If we publish something, it is sums and averages.

You turn them off in the same place, at any time. A program that you build yourself has no address to
send them to, so it does not offer them. All of it can be read: [the server](../collector), and
[what it accepts](../collector/check.js).

## From a terminal
All of this can be done from a terminal opened as administrator, in the folder of the program.
Here `E:` is the hard drive and `C:` the SSD.

    .\tyrewarmer.exe drives             the drives, and the best size for each
    .\tyrewarmer.exe attach E: C:       turn it on with the suggested size
    .\tyrewarmer.exe attach E: C: 64G   or with yours
    .\tyrewarmer.exe status             how it is going
    .\tyrewarmer.exe fast E: on         fast writes, and "off" to stop them
    .\tyrewarmer.exe bench E:           measure how much quicker it became
    .\tyrewarmer.exe empty E:           empty the cache
    .\tyrewarmer.exe resize E: 128G     change its size
    .\tyrewarmer.exe check              compare every copy with the hard drive (minutes)
    .\tyrewarmer.exe detach E:          give the drive back to Windows
    .\tyrewarmer.exe uninstall          the same for all, and remove the program

`check` must say that all the copies are the same. If it does not, detach the drive and tell us.

## Limits
- The hard drive appears a few seconds after Windows starts: a program that starts from there at
  once may not find it.
- The first time you read something, it comes at the speed of the hard drive.
- With the cache the hard drive works less, so Windows may stop its motor more often. What is in
  the cache comes anyway. The first read that is not has to wait for it to start, even several
  seconds. To keep it always on: `powercfg /change disk-timeout-ac 0`.
- Without fast writes, writing is not faster: everything gets to the hard drive before it is
  confirmed. Writing in sequence over files that have copies can be a few percent slower.
- Some anti-cheats might not like an iSCSI disk. The one of EA, with F1 24, lets you play alone.
  Online matches are still to be tried.
- Fast startup of Windows has not been tried. Sleep has, and so has hibernation, that works in the
  same way.
- A hard drive with BitLocker works, but you might have to unlock it again after turning the
  cache on or off. The copies are kept once it was unlocked, and are lost if the power goes.
- A hard drive used by Linux or by another PC too: you can, with Windows completely off. If
  something changed there, the cache starts again from empty.
- Volumes that are not NTFS, and logical partitions: they are quicker too, but the cache is
  emptied at every restart. The window says so.
- Refused: dynamic disks, Storage Spaces, hard drives with native sectors of 4096 bytes.
