#[cfg(not(windows))]
fn main() {
    eprintln!("TyreWarmer runs on Windows only.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = cli::run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod cli {
    use std::{io, time::Duration};
    use tyrewarmer::{
        config::{Answer, DiskStatus, Request},
        sizing::{advice, human, parse},
        win::{
            drive::{letters, Drive},
            error, install, pipe, service,
        },
    };

    const HELP: &str = "TyreWarmer keeps the most used parts of a hard drive on an SSD.

  tyrewarmer drives                          drives of this computer
  tyrewarmer attach <E:> <C:> [size]         speed up E: with an SSD that has a volume C:
                                             size like 64G; without it, the recommended one
  tyrewarmer status                          what is attached, and how it is going
  tyrewarmer check                           compare every copy with the hard drive (minutes)
  tyrewarmer detach <E:> [--force]           back to the drive alone; nothing is lost
  tyrewarmer uninstall [--force]             detach everything and remove TyreWarmer

Run it from a terminal opened as administrator.";

    pub fn run(args: &[&str]) -> io::Result<()> {
        let force = args.contains(&"--force");
        let plain: Vec<&str> = args.iter().copied().filter(|a| *a != "--force").collect();
        match plain[..] {
            ["service"] => install::dispatch(),
            ["drives"] => {
                drives();
                Ok(())
            }
            ["attach", hdd, ssd] => attach(hdd, ssd, None),
            ["attach", hdd, ssd, size] => attach(hdd, ssd, Some(parse(size).ok_or_else(|| error(format!("{size} is not a size: write for example 64G")))?)),
            ["detach", letter] => ask(&Request::Detach { letter: letter.into(), force }),
            ["status"] => ask(&Request::Status),
            ["check"] => ask(&Request::Check),
            ["uninstall"] => {
                if !install::installed() {
                    return Err(error("TyreWarmer is not installed"));
                }
                if force && !install::running() {
                    // Without its help: the drives must come back in any case.
                    service::give_all_back()?;
                } else {
                    ask(&Request::DetachAll { force })?;
                }
                install::uninstall()?;
                println!("TyreWarmer was removed");
                Ok(())
            }
            _ => {
                println!("{HELP}");
                Ok(())
            }
        }
    }

    fn attach(hdd: &str, ssd: &str, size: Option<u64>) -> io::Result<()> {
        install::install()?;
        ask(&Request::Attach { letter: hdd.into(), cache: ssd.into(), size })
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
            Answer::Done(m) => println!("{m}"),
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
