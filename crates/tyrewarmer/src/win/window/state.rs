//! What the page needs to know, gathered without special rights.

use crate::{
    config::{Answer, DiskStatus, Request},
    sizing::{self, advice, Room},
    win::{
        drive::{self, letters, Drive, Volume},
        install, pipe, reports,
        service::{system_drives, unfit},
    },
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};

/// Below this a cache is refused.
const LEAST: u64 = 1 << 30;

#[derive(Clone, Serialize)]
struct Hdd {
    number: u32,
    letters: String,
    label: String,
    model: String,
    size: u64,
    least: u64,
    most: u64,
}

#[derive(Clone, Serialize)]
struct Ssd {
    letter: String,
    label: String,
    model: String,
    size: u64,
    system: bool,
    /// For each hard drive, by number.
    rooms: BTreeMap<u32, Room>,
}

/// What can be used from now on.
#[derive(Clone, Default, Serialize)]
struct Drives {
    hdds: Vec<Hdd>,
    ssds: Vec<Ssd>,
}

/// The SSD of a drive that is already quicker.
#[derive(Clone, Serialize)]
struct Home {
    letter: String,
    size: u64,
    system: bool,
    room: Room,
}

#[derive(Clone, Serialize)]
pub struct Disk {
    #[serde(flatten)]
    pub status: DiskStatus,
    label: String,
    least: u64,
    most: u64,
    ssd: Option<Home>,
}

impl Disk {
    /// Something the user should know even with the window closed.
    pub fn wrong(&self) -> bool {
        let s = &self.status;
        !s.problem.is_empty() && s.problem != "starting" || s.stats.as_ref().is_some_and(|s| s.broken) || s.waiting.is_some_and(|w| w.stuck)
    }

    /// How much of what was read came from the SSD, in hundredths.
    pub fn share(&self) -> Option<u64> {
        let s = self.status.stats.as_ref()?;
        (s.ssd_read * 100).checked_div(s.ssd_read + s.hdd_read)
    }
}

#[derive(Clone, Serialize)]
pub struct State {
    r#type: &'static str,
    lang: &'static str,
    version: &'static str,
    pub installed: bool,
    pub running: bool,
    /// This program is not the installed one.
    update: bool,
    /// Whether the anonymous reports are on, if there is where to send them.
    reports: Option<bool>,
    /// Another drive could be made quicker.
    more: bool,
    pub disks: Vec<Disk>,
    /// Only when somebody looked.
    drives: Option<Drives>,
}

/// Whether this program would replace the one installed.
pub fn is_update() -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    let installed = install::program();
    me != installed && installed.exists() && fs::read(me).ok() != fs::read(installed).ok()
}

pub enum Wake {
    /// The window was opened or closed.
    Open(bool),
    /// The drives may have changed.
    Look,
    /// Something ended: this goes to the page after the new state.
    Done(String),
}

pub enum Event {
    State(Box<State>),
    /// For the page.
    Say(String),
    Done(String),
}

#[derive(Default)]
struct Watcher {
    known: Vec<DiskStatus>,
    drives: Drives,
    homes: Vec<(String, String, Option<Home>)>,
    /// Which drives were working.
    ready: Vec<String>,
    update: bool,
}

/// Follows the service forever, and tells `post`.
pub fn watch(wakes: &Receiver<Wake>, lang: &'static str, post: impl Fn(Event)) {
    let (mut w, mut open, mut look, mut again) = (Watcher::default(), false, true, 0);
    loop {
        let state = w.state(lang, look);
        let ready: Vec<String> = w.known.iter().filter(|d| d.stats.is_some()).map(|d| d.letters.clone()).collect();
        if ready != w.ready {
            // Volumes take a moment to be themselves again.
            (w.ready, again) = (ready, 3);
        }
        post(Event::State(Box::new(state)));
        look = false;
        match wakes.recv_timeout(Duration::from_secs(if open { 1 } else { 5 })) {
            Ok(Wake::Open(o)) => (open, look) = (o, o),
            Ok(Wake::Look) => look = true,
            Ok(Wake::Done(m)) => {
                post(Event::State(Box::new(w.state(lang, true))));
                post(Event::Done(m));
                again = 3;
            }
            // Someone may be connecting a drive just to choose it here.
            Err(RecvTimeoutError::Timeout) => {
                look = open && w.known.is_empty() || again == 1;
                again = again.max(1) - 1;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

impl Watcher {
    fn state(&mut self, lang: &'static str, mut look: bool) -> State {
        let installed = install::installed();
        let mut running = installed && install::running();
        if running {
            match pipe::ask_from_window(&Request::Status, Duration::from_secs(1)) {
                Ok(Answer::Status(s)) => self.known = s,
                // Busy, perhaps: what was known is still good.
                _ => running = !self.known.is_empty(),
            }
        } else {
            self.known.clear();
        }
        look |= !self.known.iter().map(|d| &d.letters).eq(self.homes.iter().map(|h| &h.0));
        if look {
            self.look();
            self.update = is_update();
        }
        let disks = self.known.iter().zip(&self.homes).map(|(d, (_, label, ssd))| {
            let a = advice(d.size);
            Disk { status: d.clone(), label: label.clone(), least: a.least, most: a.most, ssd: ssd.clone() }
        });
        State {
            r#type: "state",
            lang,
            version: env!("CARGO_PKG_VERSION"),
            installed,
            running,
            update: self.update,
            reports: reports::on(&super::folder()),
            more: !self.drives.hdds.is_empty() && !self.drives.ssds.is_empty(),
            disks: disks.collect(),
            drives: look.then(|| self.drives.clone()),
        }
    }

    fn look(&mut self) {
        let volumes = Volume::list();
        let Ok(system) = system_drives() else { return };
        let label = |letters: &str| drive::about(&format!(r"{}\", letters.split(' ').next().unwrap_or_default())).0;
        let all = Drive::list();
        let hdds: Vec<Hdd> = all
            .iter()
            .filter(|d| !d.offline && unfit(d, &system).is_none())
            .filter_map(|d| {
                let (letters, a) = (letters(d.number), advice(d.size));
                // Without its SSD, one of ours works on its own.
                let ours = self.known.iter().any(|k| k.letters == letters);
                (!letters.is_empty() && !ours).then(|| Hdd { number: d.number, label: label(&letters), letters, model: d.model.clone(), size: d.size, least: a.least, most: a.most })
            })
            .collect();
        // The SSD that has a volume, and what is free there.
        let on = |letter: &str| {
            let v = volumes.iter().find(|v| v.letter == letter)?;
            let d = all.iter().find(|d| v.drives == [d.number])?;
            let root = format!(r"{letter}\");
            (d.rotates == Some(false) && !d.iscsi && drive::about(&root).1 == "NTFS").then_some(())?;
            Some((d, drive::space(&root).ok()?.0))
        };
        let mut ssds: Vec<Ssd> = volumes
            .iter()
            .filter(|v| !v.letter.is_empty())
            .filter_map(|v| {
                let (d, free) = on(&v.letter)?;
                let system = system.contains(&d.number);
                let rooms: BTreeMap<u32, Room> = hdds.iter().map(|h| (h.number, sizing::room(h.size, d.size, free, system))).filter(|(_, r)| r.good >= LEAST).collect();
                (rooms.len() == hdds.len()).then(|| Ssd { label: label(&v.letter), letter: v.letter.clone(), model: d.model.clone(), size: d.size, system, rooms })
            })
            .collect();
        // One of its own is the best choice, then the one with more room.
        ssds.sort_by_key(|s| (s.system, std::cmp::Reverse(s.rooms.values().map(|r| r.most).max())));
        self.homes = self
            .known
            .iter()
            .map(|k| {
                let home = || {
                    let letter = k.cache.get(..2)?.to_uppercase();
                    let (d, free) = on(&letter)?;
                    let system = system.contains(&d.number);
                    Some(Home { room: sizing::room(k.size, d.size, free + k.cache_size, system), letter, size: d.size, system })
                };
                (k.letters.clone(), label(&k.letters), if k.cache_size > 0 { home() } else { None })
            })
            .collect();
        self.drives = Drives { hdds, ssds };
    }
}
