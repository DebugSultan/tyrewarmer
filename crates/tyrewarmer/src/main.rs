#[cfg(not(windows))]
fn main() {
    eprintln!("TyreWarmer runs on Windows only.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    use tyrewarmer::win::pipe;
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Started by the window, that wants to know how it goes.
    if args.len() > 2 && args[args.len() - 2] == "--tell" {
        let _ = pipe::tell(&args[args.len() - 1]);
        args.truncate(args.len() - 2);
    }
    if let Err(e) = cli::run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        pipe::complain(&e.to_string());
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod cli {
    use std::{io, time::Duration};
    use tyrewarmer::{
        bench::NUMBERS,
        config::{Answer, DiskStatus, Request},
        sizing::{advice, human, parse},
        win::{
            drive::{letters, Drive},
            error, install, measure, pipe, service,
            window::{self, Show},
        },
    };

    const HELP: &str = "TyreWarmer keeps the most used parts of a hard drive on an SSD.

  tyrewarmer drives                          drives of this computer
  tyrewarmer attach <E:> <C:> [size] [--force]
                                             speed up E: with an SSD that has a volume C:
                                             size like 64G; without it, the recommended one
  tyrewarmer status                          what is attached, and how it is going
  tyrewarmer fast <E:> on [size]             write to the SSD first, and to the drive later:
                                             good to install games. If the SSD dies, the last
                                             writes are lost
  tyrewarmer fast <E:> off                   write everything to the drive first
  tyrewarmer empty <E:>                      forget all the copies
  tyrewarmer resize <E:> <size> [--force]    change the size of the cache, that starts from empty
  tyrewarmer bench <E:> [folder]             read a part of a game from the drive alone and from
                                             the SSD, and tell how much quicker it is
  tyrewarmer check                           compare every copy with the hard drive (minutes)
  tyrewarmer detach <E:> [--force]           back to the drive alone; nothing is lost
  tyrewarmer uninstall [--force]             detach everything and remove TyreWarmer

  tyrewarmer window                          open the window, where most of this can be done

With --force it is done even if some program is using the drive: what it did not write yet is lost.

Run it from a terminal opened as administrator.";

    pub fn run(args: &[&str]) -> io::Result<()> {
        let force = args.contains(&"--force");
        let plain: Vec<&str> = args.iter().copied().filter(|a| *a != "--force").collect();
        match plain[..] {
            // Not from a terminal: someone opened the program.
            [] if !window::in_terminal() => window::run(Show::Window),
            ["window"] => window::run(Show::Window),
            // From the list of installed programs.
            ["window", "remove"] => window::run(Show::Removal),
            ["tray"] => window::run(Show::Icon),
            ["service"] => install::dispatch(),
            ["install"] => install::install(),
            ["drives"] => {
                drives();
                Ok(())
            }
            ["attach", hdd, ssd] => attach(hdd, ssd, None, force),
            ["attach", hdd, ssd, size] => attach(hdd, ssd, Some(size_of(size)?), force),
            ["detach", letter] => {
                settle(Some(letter), force)?;
                ask(&Request::Detach { letter: letter.into(), force })
            }
            ["fast", letter, "on"] => ask(&Request::Fast { letter: letter.into(), on: true, size: None }),
            ["fast", letter, "on", size] => ask(&Request::Fast { letter: letter.into(), on: true, size: Some(size_of(size)?) }),
            ["fast", letter, "off"] => {
                ask(&Request::Fast { letter: letter.into(), on: false, size: None })?;
                follow(letter)
            }
            ["empty", letter] => ask(&Request::Empty { letter: letter.into() }),
            ["resize", letter, size] => resize(letter, size_of(size)?, force),
            ["status"] => ask(&Request::Status),
            ["check"] => ask(&Request::Check),
            ["bench", letter] => bench(letter, None),
            ["bench", letter, which] => bench(letter, Some(which)),
            ["uninstall"] => {
                if !install::installed() {
                    return Err(error("TyreWarmer is not installed"));
                }
                if force && !install::running() {
                    // Without its help: the drives must come back in any case.
                    service::give_all_back()?;
                } else {
                    settle(None, force)?;
                    ask(&Request::DetachAll { force })?;
                }
                install::uninstall()?;
                pipe::say("TyreWarmer was removed");
                Ok(())
            }
            _ => {
                println!("{HELP}");
                Ok(())
            }
        }
    }

    fn attach(hdd: &str, ssd: &str, size: Option<u64>, force: bool) -> io::Result<()> {
        install::install()?;
        ask(&Request::Attach { letter: hdd.into(), cache: ssd.into(), size, force })
    }

    fn resize(letter: &str, size: u64, force: bool) -> io::Result<()> {
        // It is turned off to empty what waits.
        let fast = status()?.iter().any(|d| is(d, letter) && d.waiting.is_some_and(|w| !w.leaving));
        settle(Some(letter), force)?;
        ask(&Request::Resize { letter: letter.into(), size, force })?;
        if fast { ask(&Request::Fast { letter: letter.into(), on: true, size: None }) } else { Ok(()) }
    }

    fn bench(letter: &str, which: Option<&str>) -> io::Result<()> {
        println!("reading a game from {letter}, for some minutes: do not use that drive now");
        let r = measure::run(letter, which, &|n| if n % 10 == 0 { println!("{n}%") }, &|| false)?;
        println!("\n{}\nTo add these numbers to those of the others, paste them here:\n{NUMBERS}", r.markdown());
        Ok(())
    }

    fn size_of(text: &str) -> io::Result<u64> {
        parse(text).ok_or_else(|| error(format!("{text} is not a size: write for example 64G")))
    }

    fn status() -> io::Result<Vec<DiskStatus>> {
        match pipe::ask(&Request::Status, Duration::from_secs(5))? {
            Answer::Status(s) => Ok(s),
            _ => Err(error("the service gave a wrong answer")),
        }
    }

    fn is(d: &DiskStatus, letter: &str) -> bool {
        d.letters.split(' ').any(|l| l.trim_end_matches(':').eq_ignore_ascii_case(letter.trim_end_matches(['\\', ':'])))
    }

    /// Before a drive is detached what waits is transferred, while it can still be used.
    fn settle(letter: Option<&str>, force: bool) -> io::Result<()> {
        if !install::running() {
            return Ok(());
        }
        for d in status()?.iter().filter(|d| d.waiting.is_some_and(|w| w.bytes > 0) && letter.is_none_or(|l| is(d, l))) {
            let first = d.letters.split(' ').next().unwrap_or_default();
            let done = ask(&Request::Fast { letter: first.into(), on: false, size: None }).and_then(|()| follow(first));
            if !force {
                done?;
            }
        }
        Ok(())
    }

    /// Shows how the transfer goes, until its end. It goes on also if this is interrupted.
    fn follow(letter: &str) -> io::Result<()> {
        let mut told = String::new();
        loop {
            let Some(w) = status()?.iter().find(|d| is(d, letter)).and_then(|d| d.waiting) else {
                pipe::say(&format!("{letter} everything is on the hard drive"));
                return Ok(());
            };
            if w.stuck {
                return Err(error(format!("{letter} the hard drive refuses the writes that were waiting. It will be tried again, but the drive may be failing: copy what you need elsewhere")));
            }
            let now = human(w.bytes);
            if now != told {
                pipe::say(&format!("{letter} {now} to go"));
                told = now;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn ask(r: &Request) -> io::Result<()> {
        if !install::installed() {
            return Err(error("nothing is attached yet"));
        }
        if !install::running() {
            let why = install::check_folder().err().map_or_else(|| format!("see {}", service::data_folder().join("log.txt").display()), |e| e.to_string());
            return Err(error(format!("the service is not running: {why}\nTo have the drives back without it: tyrewarmer uninstall --force")));
        }
        match pipe::ask(r, Duration::from_secs(5))? {
            Answer::Done(m) => pipe::say(&m),
            Answer::Failed(m) => return Err(error(m)),
            Answer::Status(s) if s.is_empty() => println!("nothing is attached yet"),
            Answer::Status(s) => s.iter().for_each(show),
        }
        Ok(())
    }

    fn show(d: &DiskStatus) {
        println!("{}  {}", d.letters, d.model);
        if !d.problem.is_empty() {
            println!("  problem: {}", d.problem);
        }
        let Some(s) = &d.stats else { return };
        if s.broken {
            println!("  problem: the SSD failed, the hard drive is working alone");
        }
        let read = s.ssd_read + s.hdd_read;
        println!("  cache    {} of {} in {}", human(s.used), human(s.capacity), d.cache);
        println!("  read     {} from the SSD, {} from the hard drive ({}% from the SSD)", human(s.ssd_read), human(s.hdd_read), (s.ssd_read * 100).checked_div(read).unwrap_or(0));
        println!("  written  {}", human(s.written));
        if let Some(w) = d.waiting {
            let how = match (w.stuck, w.leaving) {
                (true, _) => ", but the hard drive refuses them",
                (_, true) => "; fast writes are being turned off",
                _ => "",
            };
            println!("  waiting  {} of {} at most, written to the SSD and not yet to the hard drive{how}", human(w.bytes), human(w.room));
        }
        println!("  copied   {} to the SSD, {} skipped", human(s.stored), human(s.skipped));
        if !d.forgotten.is_empty() {
            println!("  note     {} starts from empty at every restart: it is not NTFS, it is a logical partition, or it is encrypted and was never unlocked here", d.forgotten);
        }
        if s.damaged > 0 {
            println!("  {} copies were damaged on the SSD and were read again from the hard drive", s.damaged);
        }
    }

    fn drives() {
        let list = Drive::list();
        if list.is_empty() {
            println!("no drives can be read: run this command as administrator");
        }
        for d in list {
            let kind = match d.rotates {
                Some(true) => "hard drive",
                Some(false) => "SSD",
                None => "unknown",
            };
            print!("{:<10} {:<10} {:>9}  {}", letters(d.number), kind, human(d.size), d.model);
            println!("{}", if d.offline { "  (offline)" } else { "" });
            if d.rotates != Some(false) && !d.offline {
                let a = advice(d.size);
                println!("{:22}cache: {} GB is best, at least {} GB, more than {} GB is wasted", "", a.best, a.least, a.most);
            }
        }
    }
}
